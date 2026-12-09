use std::collections::{HashMap, HashSet};
use stryker_api::{MutantCoverage, TestResult};

/// Indexed coverage map built from dry-run results (exact port of `TestCoverage` in StrykerJS).
#[derive(Debug, Clone)]
pub struct TestCoverage {
    pub has_coverage: bool,
    pub tests_by_id: HashMap<String, TestResult>,
    pub tests_by_mutant_id: HashMap<String, Vec<String>>,
    pub static_mutants: HashSet<String>,
    pub hits_by_mutant_id: HashMap<String, u64>,
    pub time_spent_all_tests: u64,
}

impl TestCoverage {
    pub fn from_dry_run(tests: &[TestResult], mutant_coverage: Option<&MutantCoverage>) -> Self {
        let mut tests_by_id = HashMap::with_capacity(tests.len());
        let mut time_spent_all_tests = 0u64;
        for t in tests {
            time_spent_all_tests += t.time_spent_ms;
            tests_by_id.insert(t.id.clone(), t.clone());
        }

        let mut tests_by_mutant_id: HashMap<String, Vec<String>> = HashMap::new();
        let mut static_mutants: HashSet<String> = HashSet::new();
        let mut hits_by_mutant_id: HashMap<String, u64> = HashMap::new();

        let has_coverage = mutant_coverage.is_some();

        if let Some(cov) = mutant_coverage {
            for (mutant_id, &count) in &cov.static_coverage {
                if count > 0 {
                    static_mutants.insert(mutant_id.clone());
                    *hits_by_mutant_id.entry(mutant_id.clone()).or_insert(0) += count;
                }
            }
            for (test_id, cov_map) in &cov.per_test {
                for (mutant_id, &count) in cov_map {
                    if count > 0 {
                        tests_by_mutant_id
                            .entry(mutant_id.clone())
                            .or_default()
                            .push(test_id.clone());
                        *hits_by_mutant_id.entry(mutant_id.clone()).or_insert(0) += count;
                    }
                }
            }
        }

        Self {
            has_coverage,
            tests_by_id,
            tests_by_mutant_id,
            static_mutants,
            hits_by_mutant_id,
            time_spent_all_tests,
        }
    }

    pub fn has_static_coverage(&self, mutant_id: &str) -> bool {
        self.static_mutants.contains(mutant_id)
    }

    pub fn covering_tests(&self, mutant_id: &str) -> Vec<&TestResult> {
        let Some(ids) = self.tests_by_mutant_id.get(mutant_id) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| self.tests_by_id.get(id))
            .collect()
    }

    pub fn covering_test_ids(&self, mutant_id: &str) -> Vec<String> {
        self.tests_by_mutant_id
            .get(mutant_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn hit_count(&self, mutant_id: &str) -> Option<u64> {
        self.hits_by_mutant_id.get(mutant_id).copied()
    }

    pub fn add_historical_test(&mut self, test: TestResult) {
        self.tests_by_id.entry(test.id.clone()).or_insert(test);
    }
}
