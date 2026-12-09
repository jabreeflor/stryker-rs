use crate::config_loader::load_config;
use crate::coverage::TestCoverage;
use crate::incremental::IncrementalDiffer;
use crate::planner::{MutantPlan, MutantTestPlanner};
use crate::project::{original_sources_map, read_project};
use crate::reporters::{build_mutation_test_report, BroadcastReporter};
use crate::runner::{create_checker, create_test_runner};
use crate::sandbox::Sandbox;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use stryker_api::{
    CheckStatus, DryRunOptions, DryRunStatus, Metrics, Mutant, MutantResult, MutantRunStatus,
    MutantStatus, MutationTestReport, RunTiming, StrykerConfig, TestStatus,
};
use stryker_instrumenter::{FileInput, Instrumenter, InstrumenterOptions};
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct PhaseTimings {
    pub prepare_ms: u64,
    pub instrument_ms: u64,
    pub sandbox_ms: u64,
    pub dry_run_ms: u64,
    pub mutation_test_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RunOutput {
    pub results: Vec<MutantResult>,
    pub report: MutationTestReport,
    pub metrics: Metrics,
    pub timings: PhaseTimings,
    pub exit_code: i32,
}

pub struct StrykerEngine {
    cwd: PathBuf,
    config: StrykerConfig,
}

impl StrykerEngine {
    pub fn from_dir(
        cwd: PathBuf,
        explicit_config: Option<&Path>,
        cli_overrides: Option<Value>,
    ) -> Result<Self> {
        let (config, _path) = load_config(&cwd, explicit_config, cli_overrides)?;
        Ok(Self { cwd, config })
    }

    pub fn with_config(cwd: PathBuf, config: StrykerConfig) -> Self {
        Self { cwd, config }
    }

    pub fn config(&self) -> &StrykerConfig {
        &self.config
    }

    /// Execute the full 4-stage Stryker mutation testing pipeline:
    /// 1. Prepare (project reading + incremental report loading)
    /// 2. Instrument (parallel OXC AST mutation) + Sandbox creation
    /// 3. Dry run (initial test run + coverage collection)
    /// 4. Mutation test (checkers + concurrent test runner worker pool + reporting)
    pub async fn run(&self) -> Result<RunOutput> {
        let total_start = Instant::now();

        // ---------------- Stage 1: Prepare ----------------
        let s1 = Instant::now();
        let mut project = read_project(&self.cwd, &self.config)?;
        if project.is_empty() {
            bail!("No input files found in {}", self.cwd.display());
        }
        let original_sources = original_sources_map(&project);
        let mutated_files_set: HashSet<String> = project.files_to_mutate.iter().cloned().collect();
        let reporter = Arc::new(BroadcastReporter::new(
            self.config.clone(),
            self.cwd.clone(),
        ));
        let prepare_ms = s1.elapsed().as_millis() as u64;

        // ---------------- Stage 2: Instrument + Sandbox ----------------
        let s2 = Instant::now();
        let inputs: Vec<FileInput> = project
            .files_to_mutate
            .iter()
            .filter_map(|rel| {
                let f = project.files.get(rel)?;
                Some(FileInput {
                    name: rel.clone(),
                    content: f.original_content.clone()?,
                    mutate_ranges: f.mutate_ranges.clone(),
                })
            })
            .collect();

        let excluded: HashSet<String> = self
            .config
            .mutator
            .excluded_mutations
            .iter()
            .cloned()
            .collect();
        let instrumenter = Instrumenter::new(InstrumenterOptions {
            excluded_mutations: excluded,
            ignorers: self.config.ignorers.clone(),
            global_namespace: None,
            no_header: false,
        });
        let instrument_res = instrumenter
            .instrument(&inputs)
            .context("Instrumentation failed")?;

        for out_file in instrument_res.files {
            if let Some(pf) = project.files.get_mut(&out_file.name) {
                pf.current_content = Some(out_file.content);
            }
        }
        let mutants = instrument_res.mutants;
        let instrument_ms = s2.elapsed().as_millis() as u64;

        let s2b = Instant::now();
        let mut sandbox = Sandbox::init(&mut project, &self.config)?;
        let sandbox_ms = s2b.elapsed().as_millis() as u64;

        // Resolve concurrency split between checkers and test runners
        let total_concurrency = self.config.resolved_concurrency();
        let (checker_workers, runner_workers) = if !self.config.checkers.is_empty() {
            let c = ((total_concurrency as f64) / 2.0).ceil().max(1.0) as usize;
            let r = ((total_concurrency as f64) / 2.0).floor().max(1.0) as usize;
            (c, r)
        } else {
            (0, total_concurrency)
        };

        // ---------------- Stage 3: Dry Run ----------------
        let s3 = Instant::now();
        let mut dry_runner = create_test_runner(
            &self.config,
            sandbox.working_directory.clone(),
            sandbox.temp_dir.clone(),
            0,
        );
        let capabilities = dry_runner.capabilities();

        let sandbox_mutated_files: Vec<String> = project
            .files_to_mutate
            .iter()
            .map(|f| sandbox.sandbox_file_for(f))
            .collect();
        let sandbox_test_files: Option<Vec<String>> = project
            .test_files
            .as_ref()
            .map(|tf| tf.iter().map(|f| sandbox.sandbox_file_for(f)).collect());

        let dry_timeout_ms = (self.config.dry_run_timeout_minutes * 60_000.0) as u64;
        let mut dry_result = dry_runner
            .dry_run(DryRunOptions {
                timeout_ms: dry_timeout_ms,
                coverage_analysis: self.config.coverage_analysis,
                disable_bail: self.config.disable_bail,
                files: sandbox_mutated_files,
                test_files: sandbox_test_files.clone(),
            })
            .await?;

        let dry_run_ms = s3.elapsed().as_millis() as u64;

        match dry_result.status {
            DryRunStatus::Complete => {}
            DryRunStatus::Timeout => {
                dry_runner.dispose().await.ok();
                sandbox.dispose(false);
                bail!("Initial test run timed out");
            }
            DryRunStatus::Error => {
                dry_runner.dispose().await.ok();
                sandbox.dispose(false);
                bail!(
                    "Initial test run errored: {}",
                    dry_result.error_message.unwrap_or_default()
                );
            }
        }

        let failed_tests: Vec<&str> = dry_result
            .tests
            .iter()
            .filter(|t| t.status == TestStatus::Failed)
            .map(|t| t.name.as_str())
            .collect();
        if !failed_tests.is_empty() {
            dry_runner.dispose().await.ok();
            sandbox.dispose(false);
            bail!(
                "One or more tests failed in the initial test run:\n  - {}",
                failed_tests.join("\n  - ")
            );
        }

        // Remap test file names from sandbox -> original and adjust line for `// @ts-nocheck`
        for test in &mut dry_result.tests {
            if let Some(ref fname) = test.file_name {
                let orig = sandbox.original_file_for(fname);
                if sandbox.was_type_check_disabled(&orig) {
                    if let Some(ref mut pos) = test.start_position {
                        pos.line = pos.line.saturating_sub(1);
                    }
                }
                test.file_name = Some(orig);
            }
        }

        if dry_result.tests.is_empty() && !self.config.allow_empty {
            dry_runner.dispose().await.ok();
            sandbox.dispose(false);
            bail!("No tests were executed in the initial test run (use --allowEmpty to allow).");
        }

        let net_time: u64 = dry_result.tests.iter().map(|t| t.time_spent_ms).sum();
        let timing = RunTiming {
            net: net_time,
            overhead: dry_run_ms.saturating_sub(net_time),
        };

        let mut test_coverage =
            TestCoverage::from_dry_run(&dry_result.tests, dry_result.mutant_coverage.as_ref());

        // Short-circuit for dryRunOnly or allowEmpty with 0 tests
        if self.config.dry_run_only || (dry_result.tests.is_empty() && self.config.allow_empty) {
            dry_runner.dispose().await.ok();
            sandbox.dispose(true);
            let report = build_mutation_test_report(
                &self.config,
                &self.cwd,
                &original_sources,
                &[],
                &dry_result.tests,
            );
            reporter.on_report_ready(&report).await?;
            let metrics = Metrics::default();
            return Ok(RunOutput {
                results: vec![],
                report,
                metrics,
                timings: PhaseTimings {
                    prepare_ms,
                    instrument_ms,
                    sandbox_ms,
                    dry_run_ms,
                    mutation_test_ms: 0,
                    total_ms: total_start.elapsed().as_millis() as u64,
                },
                exit_code: 0,
            });
        }

        // ---------------- Stage 4: Mutation Testing ----------------
        let s4 = Instant::now();

        // Incremental diffing
        let mut reused_results = HashMap::new();
        let mut preserved_out_of_scope = Vec::new();
        if let Some(ref prev_report) = project.incremental_report {
            let diff = IncrementalDiffer::diff(
                &mutants,
                &original_sources,
                &mutated_files_set,
                &test_coverage,
                prev_report,
                self.config.force,
            );
            reused_results = diff.reused_results;
            preserved_out_of_scope = diff.preserved_out_of_scope;
            for old_t in diff.preserved_tests {
                test_coverage.add_historical_test(old_t);
            }
        }

        let planner = MutantTestPlanner::new(
            &self.config,
            &test_coverage,
            timing,
            sandbox_test_files,
        );
        let plans = planner.make_plans(
            &mutants,
            |rel| sandbox.sandbox_file_for(rel),
            &reused_results,
        );

        let mut final_results: Vec<MutantResult> = Vec::with_capacity(plans.len());
        let mut to_check_and_run: Vec<MutantPlan> = Vec::new();

        // Partition early results
        for p in plans {
            match p {
                MutantPlan::EarlyResult(r) => {
                    final_results.push(r);
                }
                run_plan => to_check_and_run.push(run_plan),
            }
        }

        // Optional checkers stage (e.g. `typescript`)
        let mut to_run_in_tests: Vec<MutantPlan> = Vec::new();
        if !self.config.checkers.is_empty() && !to_check_and_run.is_empty() {
            let mut remaining = to_check_and_run;
            for checker_name in &self.config.checkers {
                if let Some(mut checker) = create_checker(
                    checker_name,
                    &self.config,
                    self.cwd.clone(),
                    sandbox.temp_dir.clone(),
                    0,
                ) {
                    checker.init().await?;
                    let batch: Vec<Mutant> = remaining
                        .iter()
                        .filter_map(|p| match p {
                            MutantPlan::Run { mutant, .. } => Some(mutant.clone()),
                            _ => None,
                        })
                        .collect();
                    let check_results = checker.check(batch).await?;
                    checker.dispose().await.ok();

                    let mut next_remaining = Vec::new();
                    for p in remaining {
                        if let MutantPlan::Run {
                            mutant,
                            is_static,
                            covered_by,
                            ..
                        } = &p
                        {
                            if let Some(cr) = check_results.get(&mutant.id) {
                                if cr.status == CheckStatus::CompileError {
                                    final_results.push(MutantResult {
                                        id: mutant.id.clone(),
                                        file_name: mutant.file_name.clone(),
                                        mutator_name: mutant.mutator_name.clone(),
                                        replacement: mutant.replacement.clone(),
                                        location: mutant.location,
                                        status: MutantStatus::CompileError,
                                        status_reason: cr.reason.clone(),
                                        is_static: *is_static,
                                        covered_by: covered_by.clone(),
                                        killed_by: None,
                                        tests_completed: Some(0),
                                        duration: None,
                                        description: None,
                                    });
                                    continue;
                                }
                            }
                        }
                        next_remaining.push(p);
                    }
                    remaining = next_remaining;
                }
            }
            to_check_and_run = remaining;
        }
        let _ = checker_workers;

        // Partition NoCoverage plans (`test_filter == Some(vec![])`)
        for p in to_check_and_run {
            match p {
                MutantPlan::Run {
                    mutant,
                    run_options,
                    is_static,
                    covered_by,
                    ..
                } if run_options
                    .test_filter
                    .as_ref()
                    .map(|f| f.is_empty())
                    .unwrap_or(false) =>
                {
                    final_results.push(MutantResult {
                        id: mutant.id,
                        file_name: mutant.file_name,
                        mutator_name: mutant.mutator_name,
                        replacement: mutant.replacement,
                        location: mutant.location,
                        status: MutantStatus::NoCoverage,
                        status_reason: None,
                        is_static,
                        covered_by,
                        killed_by: None,
                        tests_completed: Some(0),
                        duration: Some(0),
                        description: None,
                    });
                }
                other => to_run_in_tests.push(other),
            }
        }

        reporter.on_mutation_testing_plan_ready(to_run_in_tests.len());

        // Reuse the already-warmed `dry_runner` as worker 0 and spawn up to `effective_workers - 1` more!
        let effective_workers = runner_workers.max(1).min(to_run_in_tests.len().max(1));
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(to_run_in_tests)));
        let tested_results = Arc::new(Mutex::new(Vec::<MutantResult>::new()));

        let mut workers = Vec::with_capacity(effective_workers);
        workers.push(dry_runner);
        for wid in 1..effective_workers {
            workers.push(create_test_runner(
                &self.config,
                sandbox.working_directory.clone(),
                sandbox.temp_dir.clone(),
                wid,
            ));
        }

        let mut handles = Vec::with_capacity(workers.len());
        for mut worker in workers {
            let q = Arc::clone(&queue);
            let out = Arc::clone(&tested_results);
            let rep = Arc::clone(&reporter);
            handles.push(tokio::spawn(async move {
                loop {
                    let next_plan = {
                        let mut guard = q.lock().await;
                        guard.pop_front()
                    };
                    let Some(MutantPlan::Run {
                        mutant,
                        run_options,
                        is_static,
                        covered_by,
                        ..
                    }) = next_plan
                    else {
                        break;
                    };

                    let m_start = Instant::now();
                    // Retry up to 2 times on unexpected transport/process error (RetryRejectedDecorator)
                    let mut last_res = None;
                    for _attempt in 0..3 {
                        match worker.mutant_run(run_options.clone()).await {
                            Ok(r) => {
                                last_res = Some(r);
                                break;
                            }
                            Err(e) => {
                                tracing::warn!("Mutant {} attempt failed: {e}", mutant.id);
                            }
                        }
                    }
                    let duration = m_start.elapsed().as_millis() as u64;

                    let m_res = match last_res {
                        Some(r) => {
                            let (status, status_reason, killed_by) = match r.status {
                                MutantRunStatus::Killed => {
                                    (MutantStatus::Killed, r.failure_message, Some(r.killed_by))
                                }
                                MutantRunStatus::Survived => (MutantStatus::Survived, None, None),
                                MutantRunStatus::Timeout => (MutantStatus::Timeout, r.reason, None),
                                MutantRunStatus::Error => {
                                    (MutantStatus::RuntimeError, r.error_message, None)
                                }
                            };
                            MutantResult {
                                id: mutant.id,
                                file_name: mutant.file_name,
                                mutator_name: mutant.mutator_name,
                                replacement: mutant.replacement,
                                location: mutant.location,
                                status,
                                status_reason,
                                is_static,
                                covered_by,
                                killed_by,
                                tests_completed: Some(r.nr_of_tests),
                                duration: Some(duration),
                                description: None,
                            }
                        }
                        None => MutantResult {
                            id: mutant.id,
                            file_name: mutant.file_name,
                            mutator_name: mutant.mutator_name,
                            replacement: mutant.replacement,
                            location: mutant.location,
                            status: MutantStatus::RuntimeError,
                            status_reason: Some("Test runner crashed after retries".to_string()),
                            is_static,
                            covered_by,
                            killed_by: None,
                            tests_completed: Some(0),
                            duration: Some(duration),
                            description: None,
                        },
                    };

                    rep.on_mutant_tested(&m_res);
                    out.lock().await.push(m_res);
                }
                let _ = worker.dispose().await;
            }));
        }

        for h in handles {
            let _ = h.await;
        }
        let _ = capabilities;

        let mut tested = Arc::try_unwrap(tested_results)
            .unwrap()
            .into_inner();
        final_results.append(&mut tested);
        final_results.extend(preserved_out_of_scope);

        // Sort deterministically by numeric mutant ID
        final_results.sort_by_key(|m| m.id.parse::<usize>().unwrap_or(usize::MAX));

        let mutation_test_ms = s4.elapsed().as_millis() as u64;

        let all_tests: Vec<_> = test_coverage.tests_by_id.values().cloned().collect();
        let report = build_mutation_test_report(
            &self.config,
            &self.cwd,
            &original_sources,
            &final_results,
            &all_tests,
        );

        // Save incremental report if enabled
        if self.config.incremental {
            let inc_path = self.cwd.join(&self.config.incremental_file);
            if let Some(parent) = inc_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string(&report) {
                let _ = std::fs::write(inc_path, json);
            }
        }

        reporter.on_report_ready(&report).await?;
        sandbox.dispose(true);

        let metrics = Metrics::from_statuses(final_results.iter().map(|m| &m.status));
        let exit_code = match self.config.thresholds.r#break {
            Some(brk) if !metrics.mutation_score.is_nan() && metrics.mutation_score < brk => 1,
            _ => 0,
        };

        Ok(RunOutput {
            results: final_results,
            report,
            metrics,
            timings: PhaseTimings {
                prepare_ms,
                instrument_ms,
                sandbox_ms,
                dry_run_ms,
                mutation_test_ms,
                total_ms: total_start.elapsed().as_millis() as u64,
            },
            exit_code,
        })
    }
}
