use crate::coverage::TestCoverage;
use stryker_api::{
    Mutant, MutantActivation, MutantResult, MutantRunOptions, MutantStatus, RunTiming,
    StrykerConfig, HIT_LIMIT_FACTOR,
};

#[derive(Debug, Clone)]
pub enum MutantPlan {
    EarlyResult(MutantResult),
    Run {
        mutant: Mutant,
        run_options: MutantRunOptions,
        is_static: Option<bool>,
        covered_by: Option<Vec<String>>,
        net_time: u64,
    },
}

/// Exact port of `MutantTestPlanner` (`packages/core/src/mutants/mutant-test-planner.ts`).
pub struct MutantTestPlanner<'a> {
    config: &'a StrykerConfig,
    coverage: &'a TestCoverage,
    timing: RunTiming,
    sandbox_test_files: Option<Vec<String>>,
}

impl<'a> MutantTestPlanner<'a> {
    pub fn new(
        config: &'a StrykerConfig,
        coverage: &'a TestCoverage,
        timing: RunTiming,
        sandbox_test_files: Option<Vec<String>>,
    ) -> Self {
        Self {
            config,
            coverage,
            timing,
            sandbox_test_files,
        }
    }

    pub fn make_plans(
        &self,
        mutants: &[Mutant],
        sandbox_file_for: impl Fn(&str) -> String,
        reused_results: &std::collections::HashMap<String, MutantResult>,
    ) -> Vec<MutantPlan> {
        let mut plans = Vec::with_capacity(mutants.len());

        for mutant in mutants {
            // 1. Reused by incremental differ
            if let Some(reused) = reused_results.get(&mutant.id) {
                plans.push(MutantPlan::EarlyResult(reused.clone()));
                continue;
            }

            // 2. Already has status (Ignored via directive/ignorer/excludedMutations)
            if let Some(status) = mutant.status {
                plans.push(MutantPlan::EarlyResult(MutantResult {
                    id: mutant.id.clone(),
                    file_name: mutant.file_name.clone(),
                    mutator_name: mutant.mutator_name.clone(),
                    replacement: mutant.replacement.clone(),
                    location: mutant.location,
                    status,
                    status_reason: mutant.status_reason.clone(),
                    is_static: None,
                    covered_by: None,
                    killed_by: None,
                    tests_completed: None,
                    duration: None,
                    description: None,
                }));
                continue;
            }

            let sandbox_file = sandbox_file_for(&mutant.file_name);

            if self.coverage.has_coverage {
                let is_static = self.coverage.has_static_coverage(&mutant.id);
                let covering_tests = self.coverage.covering_tests(&mutant.id);
                let covered_by: Vec<String> =
                    covering_tests.iter().map(|t| t.id.clone()).collect();

                if !is_static || (self.config.ignore_static && !covered_by.is_empty()) {
                    let net_time: u64 = covering_tests.iter().map(|t| t.time_spent_ms).sum();
                    if covered_by.is_empty() {
                        // No coverage! Still pass with `test_filter: Some(vec![])` so checkers can run first
                        plans.push(self.build_run_plan(
                            mutant,
                            sandbox_file,
                            Some(vec![]),
                            net_time,
                            Some(false),
                            Some(vec![]),
                        ));
                    } else {
                        plans.push(self.build_run_plan(
                            mutant,
                            sandbox_file,
                            Some(covered_by.clone()),
                            net_time,
                            Some(is_static),
                            Some(covered_by),
                        ));
                    }
                } else if is_static && covered_by.is_empty() && self.config.ignore_static {
                    plans.push(MutantPlan::EarlyResult(MutantResult {
                        id: mutant.id.clone(),
                        file_name: mutant.file_name.clone(),
                        mutator_name: mutant.mutator_name.clone(),
                        replacement: mutant.replacement.clone(),
                        location: mutant.location,
                        status: MutantStatus::Ignored,
                        status_reason: Some(
                            "Static mutant (and \"ignoreStatic\" was enabled)".to_string(),
                        ),
                        is_static: Some(true),
                        covered_by: Some(vec![]),
                        killed_by: None,
                        tests_completed: None,
                        duration: None,
                        description: None,
                    }));
                } else {
                    // Static (or hybrid) with ignoreStatic == false: run all tests
                    plans.push(self.build_run_plan(
                        mutant,
                        sandbox_file,
                        self.sandbox_test_files.clone(),
                        self.coverage.time_spent_all_tests,
                        Some(true),
                        if covered_by.is_empty() {
                            None
                        } else {
                            Some(covered_by)
                        },
                    ));
                }
            } else {
                // Coverage analysis off
                plans.push(self.build_run_plan(
                    mutant,
                    sandbox_file,
                    self.sandbox_test_files.clone(),
                    self.coverage.time_spent_all_tests,
                    None,
                    None,
                ));
            }
        }

        // Sort so non-reloading mutants run before reload-requiring static mutants (minimizing worker restarts)
        plans.sort_by_key(|p| match p {
            MutantPlan::EarlyResult(_) => 0u8,
            MutantPlan::Run { run_options, .. } => {
                if run_options.reload_environment {
                    2u8
                } else {
                    1u8
                }
            }
        });

        plans
    }

    fn build_run_plan(
        &self,
        mutant: &Mutant,
        sandbox_file_name: String,
        test_filter: Option<Vec<String>>,
        net_time: u64,
        is_static: Option<bool>,
        covered_by: Option<Vec<String>>,
    ) -> MutantPlan {
        let timeout_ms = ((self.config.timeout_factor * net_time as f64).ceil() as u64)
            .saturating_add(self.config.timeout_ms)
            .saturating_add(self.timing.overhead);

        let hit_limit = self
            .coverage
            .hit_count(&mutant.id)
            .map(|c| c.saturating_mul(HIT_LIMIT_FACTOR));

        let has_filter = test_filter.is_some();
        let mutant_activation = if has_filter {
            MutantActivation::Runtime
        } else {
            MutantActivation::Static
        };
        let can_hot_swap = has_filter && is_static == Some(false);
        let reload_environment = !can_hot_swap;

        MutantPlan::Run {
            mutant: mutant.clone(),
            run_options: MutantRunOptions {
                active_mutant: mutant.clone(),
                timeout_ms,
                test_filter,
                sandbox_file_name,
                hit_limit,
                disable_bail: self.config.disable_bail,
                reload_environment,
                mutant_activation,
            },
            is_static,
            covered_by,
            net_time,
        }
    }
}
