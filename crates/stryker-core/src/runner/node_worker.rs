use crate::runner::{BoxFuture, Checker, TestRunner};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use stryker_api::{
    to_mutant_run_result, CheckResult, CheckStatus, DryRunOptions, DryRunResult, DryRunStatus,
    Mutant, MutantRunOptions, MutantRunResult, MutantRunStatus, StrykerConfig,
    TestRunnerCapabilities,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const VITEST_WORKER_JS: &str = include_str!("workers/vitest-worker.mjs");
const MOCHA_WORKER_JS: &str = include_str!("workers/mocha-worker.mjs");
const JEST_WORKER_JS: &str = include_str!("workers/jest-worker.mjs");
const TS_CHECKER_WORKER_JS: &str = include_str!("workers/ts-checker-worker.mjs");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRunnerKind {
    Vitest,
    Jest,
    Mocha,
}

struct NodeProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl NodeProcess {
    fn spawn(
        script_path: &PathBuf,
        cwd: &PathBuf,
        worker_id: usize,
        node_args: &[String],
    ) -> Result<Self> {
        let mut cmd = Command::new("node");
        for arg in node_args {
            cmd.arg(arg);
        }
        cmd.arg(script_path)
            .current_dir(cwd)
            .env("STRYKER_MUTATOR_WORKER", worker_id.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn Node worker {}", script_path.display()))?;
        let stdin = child.stdin.take().context("missing worker stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing worker stdout")?);

        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    async fn request(&mut self, mut payload: Value, timeout_ms: u64) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        payload["id"] = json!(id);
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;

        let deadline = Duration::from_millis(timeout_ms.max(1));
        let resp_line = tokio::time::timeout(deadline, async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = self.stdout.read_line(&mut buf).await?;
                if n == 0 {
                    anyhow::bail!("Node worker exited unexpectedly");
                }
                let trimmed = buf.trim();
                // Ignore any stray non-JSON stdout lines printed by user code
                if trimmed.starts_with('{') && trimmed.ends_with('}') {
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                        if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                            return Ok(val);
                        }
                    }
                }
            }
        })
        .await;

        match resp_line {
            Err(_) => anyhow::bail!("TIMEOUT"),
            Ok(Err(e)) => Err(e),
            Ok(Ok(val)) => {
                if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                    anyhow::bail!("Worker error: {err}");
                }
                Ok(val.get("result").cloned().unwrap_or(Value::Null))
            }
        }
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

/// Persistent Node IPC test runner with automatic `ReloadEnvironmentDecorator`,
/// `MaxTestRunnerReuseDecorator`, and `TimeoutDecorator` semantics.
pub struct NodeIpcTestRunner {
    kind: NodeRunnerKind,
    cwd: PathBuf,
    temp_dir: PathBuf,
    worker_id: usize,
    config: StrykerConfig,
    script_path: PathBuf,
    process: Option<NodeProcess>,
    runs_since_spawn: usize,
    ran_static_mutant: bool,
}

impl NodeIpcTestRunner {
    pub fn new(
        kind: NodeRunnerKind,
        cwd: PathBuf,
        temp_dir: PathBuf,
        worker_id: usize,
        config: StrykerConfig,
    ) -> Self {
        let (file_name, src) = match kind {
            NodeRunnerKind::Vitest => ("stryker-vitest-worker.mjs", VITEST_WORKER_JS),
            NodeRunnerKind::Jest => ("stryker-jest-worker.mjs", JEST_WORKER_JS),
            NodeRunnerKind::Mocha => ("stryker-mocha-worker.mjs", MOCHA_WORKER_JS),
        };
        let script_path = temp_dir.join(file_name);
        let _ = std::fs::create_dir_all(&temp_dir);
        if !script_path.exists() {
            let _ = std::fs::write(&script_path, src);
        }

        Self {
            kind,
            cwd,
            temp_dir,
            worker_id,
            config,
            script_path,
            process: None,
            runs_since_spawn: 0,
            ran_static_mutant: false,
        }
    }

    async fn ensure_process(&mut self, force_restart: bool) -> Result<&mut NodeProcess> {
        let needs_reuse_restart = self.config.max_test_runner_reuse > 0
            && self.runs_since_spawn >= self.config.max_test_runner_reuse;
        if force_restart || needs_reuse_restart {
            if let Some(mut p) = self.process.take() {
                p.kill().await;
            }
            self.runs_since_spawn = 0;
            self.ran_static_mutant = false;
        }
        if self.process.is_none() {
            let proc = NodeProcess::spawn(
                &self.script_path,
                &self.cwd,
                self.worker_id,
                &self.config.test_runner_node_args,
            )?;
            self.process = Some(proc);
        }
        Ok(self.process.as_mut().unwrap())
    }
}

impl TestRunner for NodeIpcTestRunner {
    fn capabilities(&self) -> TestRunnerCapabilities {
        TestRunnerCapabilities {
            reload_environment: match self.kind {
                NodeRunnerKind::Vitest | NodeRunnerKind::Jest => true,
                NodeRunnerKind::Mocha => false,
            },
        }
    }

    fn dry_run<'a>(&'a mut self, options: DryRunOptions) -> BoxFuture<'a, Result<DryRunResult>> {
        Box::pin(async move {
            let payload = json!({
                "cmd": "dryRun",
                "coverageAnalysis": options.coverage_analysis,
                "disableBail": options.disable_bail,
                "testFiles": options.test_files,
                "vitestConfig": self.config.vitest,
                "mochaConfig": self.config.mocha_options,
            });
            let proc = self.ensure_process(false).await?;
            match proc.request(payload, options.timeout_ms).await {
                Ok(res) => {
                    let dry: DryRunResult = serde_json::from_value(res)?;
                    Ok(dry)
                }
                Err(e) if e.to_string() == "TIMEOUT" => {
                    if let Some(mut p) = self.process.take() {
                        p.kill().await;
                    }
                    Ok(DryRunResult {
                        status: DryRunStatus::Timeout,
                        tests: vec![],
                        mutant_coverage: None,
                        error_message: Some("Dry run timed out".to_string()),
                    })
                }
                Err(e) => {
                    if let Some(mut p) = self.process.take() {
                        p.kill().await;
                    }
                    Ok(DryRunResult {
                        status: DryRunStatus::Error,
                        tests: vec![],
                        mutant_coverage: None,
                        error_message: Some(e.to_string()),
                    })
                }
            }
        })
    }

    fn mutant_run<'a>(
        &'a mut self,
        options: MutantRunOptions,
    ) -> BoxFuture<'a, Result<MutantRunResult>> {
        Box::pin(async move {
            let caps = self.capabilities();
            let needs_restart =
                !caps.reload_environment && (options.reload_environment || self.ran_static_mutant);
            let payload = json!({
                "cmd": "mutantRun",
                "activeMutantId": options.active_mutant.id,
                "mutantActivation": options.mutant_activation,
                "hitLimit": options.hit_limit,
                "testFilter": options.test_filter,
                "disableBail": options.disable_bail,
                "vitestConfig": self.config.vitest,
                "mochaConfig": self.config.mocha_options,
            });
            self.runs_since_spawn += 1;
            if options.reload_environment {
                self.ran_static_mutant = true;
            }
            let proc = self.ensure_process(needs_restart).await?;

            match proc.request(payload, options.timeout_ms).await {
                Ok(res) => {
                    let dry_val = res.get("dryRun").cloned().unwrap_or(Value::Null);
                    let dry: DryRunResult = serde_json::from_value(dry_val)?;
                    let hit_count = res.get("hitCount").and_then(|v| v.as_u64());
                    Ok(to_mutant_run_result(
                        dry,
                        options.disable_bail,
                        hit_count,
                        options.hit_limit,
                    ))
                }
                Err(e) if e.to_string() == "TIMEOUT" => {
                    if let Some(mut p) = self.process.take() {
                        p.kill().await;
                    }
                    Ok(MutantRunResult {
                        status: MutantRunStatus::Timeout,
                        killed_by: vec![],
                        failure_message: None,
                        error_message: None,
                        nr_of_tests: 0,
                        reason: Some("Timeout".to_string()),
                    })
                }
                Err(e) => {
                    if let Some(mut p) = self.process.take() {
                        p.kill().await;
                    }
                    Ok(MutantRunResult {
                        status: MutantRunStatus::Error,
                        killed_by: vec![],
                        failure_message: None,
                        error_message: Some(e.to_string()),
                        nr_of_tests: 0,
                        reason: None,
                    })
                }
            }
        })
    }

    fn dispose<'a>(&'a mut self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Some(mut p) = self.process.take() {
                let _ = p.request(json!({ "cmd": "dispose" }), 3000).await;
                p.kill().await;
            }
            let _ = &self.temp_dir;
            Ok(())
        })
    }
}

/// Persistent Node TypeScript checker worker using `ts.createProgram` incremental reuse.
pub struct TypescriptNodeChecker {
    project_root: PathBuf,
    worker_id: usize,
    tsconfig_file: String,
    script_path: PathBuf,
    process: Option<NodeProcess>,
}

impl TypescriptNodeChecker {
    pub fn new(
        project_root: PathBuf,
        temp_dir: PathBuf,
        worker_id: usize,
        tsconfig_file: String,
    ) -> Self {
        let script_path = temp_dir.join("stryker-ts-checker-worker.mjs");
        let _ = std::fs::create_dir_all(&temp_dir);
        if !script_path.exists() {
            let _ = std::fs::write(&script_path, TS_CHECKER_WORKER_JS);
        }
        Self {
            project_root,
            worker_id,
            tsconfig_file,
            script_path,
            process: None,
        }
    }
}

impl Checker for TypescriptNodeChecker {
    fn init<'a>(&'a mut self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut proc =
                NodeProcess::spawn(&self.script_path, &self.project_root, self.worker_id, &[])?;
            proc.request(
                json!({ "cmd": "init", "tsconfigFile": self.tsconfig_file }),
                120_000,
            )
            .await?;
            self.process = Some(proc);
            Ok(())
        })
    }

    fn check<'a>(
        &'a mut self,
        mutants: Vec<Mutant>,
    ) -> BoxFuture<'a, Result<HashMap<String, CheckResult>>> {
        Box::pin(async move {
            let proc = self
                .process
                .as_mut()
                .context("TypeScript checker not initialized")?;
            let items: Vec<Value> = mutants
                .iter()
                .map(|m| {
                    json!({
                        "id": m.id,
                        "fileName": m.file_name,
                        "replacement": m.replacement,
                        "byteRange": [m.byte_range.0, m.byte_range.1],
                    })
                })
                .collect();
            let res = proc
                .request(json!({ "cmd": "check", "mutants": items }), 120_000)
                .await?;
            let mut out = HashMap::new();
            if let Some(obj) = res.as_object() {
                for (id, val) in obj {
                    let status = match val.get("status").and_then(|v| v.as_str()) {
                        Some("CompileError") => CheckStatus::CompileError,
                        _ => CheckStatus::Passed,
                    };
                    let reason = val
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    out.insert(id.clone(), CheckResult { status, reason });
                }
            }
            Ok(out)
        })
    }

    fn dispose<'a>(&'a mut self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Some(mut p) = self.process.take() {
                let _ = p.request(json!({ "cmd": "dispose" }), 3000).await;
                p.kill().await;
            }
            Ok(())
        })
    }
}
