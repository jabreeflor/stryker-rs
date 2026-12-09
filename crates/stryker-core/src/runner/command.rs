use crate::runner::{BoxFuture, TestRunner};
use anyhow::Result;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use stryker_api::{
    DryRunOptions, DryRunResult, DryRunStatus, MutantRunOptions, MutantRunResult, MutantRunStatus,
    TestResult, TestRunnerCapabilities, TestStatus, ACTIVE_MUTANT_ENV_VARIABLE,
};
use tokio::process::Command;

/// Pure-Rust async `CommandTestRunner` (port of `packages/core/src/test-runner/command-test-runner.ts`).
/// Runs the configured shell command with `__STRYKER_ACTIVE_MUTANT__`, killing the entire process
/// group cleanly on timeout.
pub struct CommandTestRunner {
    command: String,
    cwd: PathBuf,
}

impl CommandTestRunner {
    pub fn new(command: String, cwd: PathBuf) -> Self {
        Self { command, cwd }
    }

    async fn exec_once(&self, active_mutant: Option<&str>, timeout_ms: u64) -> Result<DryRunResult> {
        let start = Instant::now();

        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(&self.command);
            // Put child in its own process group so timeout kills the whole tree cleanly
            unsafe {
                c.pre_exec(|| {
                    libc::setpgid(0, 0);
                    Ok(())
                });
            }
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(&self.command);
            c
        };

        cmd.current_dir(&self.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(id) = active_mutant {
            cmd.env(ACTIVE_MUTANT_ENV_VARIABLE, id);
        } else {
            cmd.env_remove(ACTIVE_MUTANT_ENV_VARIABLE);
        }

        // Prepend `node_modules/.bin` to PATH (matching `npmRunPathEnv()` in StrykerJS)
        if let Ok(path_env) = std::env::var("PATH") {
            let bin_dir = self.cwd.join("node_modules/.bin");
            let sep = if cfg!(windows) { ";" } else { ":" };
            cmd.env("PATH", format!("{}{sep}{path_env}", bin_dir.display()));
        }

        let child = cmd.spawn()?;
        let pid = child.id();

        let wait_res = tokio::time::timeout(
            Duration::from_millis(timeout_ms.max(1)),
            child.wait_with_output(),
        )
        .await;

        let elapsed = start.elapsed().as_millis() as u64;

        match wait_res {
            Err(_) => {
                // Timed out — kill entire process group
                #[cfg(unix)]
                if let Some(p) = pid {
                    unsafe {
                        libc::kill(-(p as i32), libc::SIGKILL);
                    }
                }
                Ok(DryRunResult {
                    status: DryRunStatus::Timeout,
                    tests: vec![],
                    mutant_coverage: None,
                    error_message: Some("Command timed out".to_string()),
                })
            }
            Ok(Err(e)) => Ok(DryRunResult {
                status: DryRunStatus::Error,
                tests: vec![],
                mutant_coverage: None,
                error_message: Some(e.to_string()),
            }),
            Ok(Ok(output)) => {
                let passed = output.status.success();
                let failure_message = if passed {
                    None
                } else {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    Some(format!("{stdout}\n{stderr}").trim().to_string())
                };
                Ok(DryRunResult {
                    status: DryRunStatus::Complete,
                    tests: vec![TestResult {
                        id: "all".to_string(),
                        name: "All tests".to_string(),
                        status: if passed {
                            TestStatus::Success
                        } else {
                            TestStatus::Failed
                        },
                        time_spent_ms: elapsed,
                        file_name: None,
                        start_position: None,
                        failure_message,
                    }],
                    mutant_coverage: None,
                    error_message: None,
                })
            }
        }
    }
}

impl TestRunner for CommandTestRunner {
    fn capabilities(&self) -> TestRunnerCapabilities {
        TestRunnerCapabilities {
            reload_environment: true,
        }
    }

    fn dry_run<'a>(&'a mut self, options: DryRunOptions) -> BoxFuture<'a, Result<DryRunResult>> {
        Box::pin(async move { self.exec_once(None, options.timeout_ms).await })
    }

    fn mutant_run<'a>(
        &'a mut self,
        options: MutantRunOptions,
    ) -> BoxFuture<'a, Result<MutantRunResult>> {
        Box::pin(async move {
            let dry = self
                .exec_once(Some(&options.active_mutant.id), options.timeout_ms)
                .await?;
            match dry.status {
                DryRunStatus::Timeout => Ok(MutantRunResult {
                    status: MutantRunStatus::Timeout,
                    killed_by: vec![],
                    failure_message: None,
                    error_message: None,
                    nr_of_tests: 1,
                    reason: Some("Timeout".to_string()),
                }),
                DryRunStatus::Error => Ok(MutantRunResult {
                    status: MutantRunStatus::Error,
                    killed_by: vec![],
                    failure_message: None,
                    error_message: dry.error_message,
                    nr_of_tests: 0,
                    reason: None,
                }),
                DryRunStatus::Complete => {
                    let failed = dry.tests.iter().find(|t| t.status == TestStatus::Failed);
                    if let Some(f) = failed {
                        Ok(MutantRunResult {
                            status: MutantRunStatus::Killed,
                            killed_by: vec![f.id.clone()],
                            failure_message: f.failure_message.clone(),
                            error_message: None,
                            nr_of_tests: 1,
                            reason: None,
                        })
                    } else {
                        Ok(MutantRunResult {
                            status: MutantRunStatus::Survived,
                            killed_by: vec![],
                            failure_message: None,
                            error_message: None,
                            nr_of_tests: 1,
                            reason: None,
                        })
                    }
                }
            }
        })
    }

    fn dispose<'a>(&'a mut self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}
