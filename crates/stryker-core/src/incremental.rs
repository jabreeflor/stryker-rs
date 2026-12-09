use crate::coverage::TestCoverage;
use similar::{ChangeTag, TextDiff};
use std::collections::{HashMap, HashSet};
use stryker_api::{
    Location, Mutant, MutantResult, MutantStatus, MutationTestReport, Position, SchemaMutantResult,
    TestResult, TestStatus,
};

#[derive(Debug, Default)]
pub struct IncrementalDiffOutcome {
    /// Current mutant ID -> reused `MutantResult` from previous run.
    pub reused_results: HashMap<String, MutantResult>,
    /// Previous mutants from files NOT in the current mutate scope (preserved for full report).
    pub preserved_out_of_scope: Vec<MutantResult>,
    /// Historical tests preserved for report completeness.
    pub preserved_tests: Vec<TestResult>,
}

/// Port of `IncrementalDiffer` (`packages/core/src/mutants/incremental-differ.ts`).
pub struct IncrementalDiffer;

impl IncrementalDiffer {
    pub fn diff(
        current_mutants: &[Mutant],
        current_sources: &HashMap<String, String>,
        mutated_files: &HashSet<String>,
        coverage: &TestCoverage,
        previous_report: &MutationTestReport,
        force: bool,
    ) -> IncrementalDiffOutcome {
        let mut outcome = IncrementalDiffOutcome::default();
        if force {
            return outcome;
        }

        // Build lookup of current mutants by file -> identifying key -> Mutant
        let mut current_by_key: HashMap<String, &Mutant> = HashMap::with_capacity(current_mutants.len());
        for m in current_mutants {
            current_by_key.insert(mutant_key(&m.file_name, &m.location, &m.mutator_name, &m.replacement), m);
        }

        // Map old test IDs -> identifying keys & determine unchanged tests
        let mut old_test_id_to_key: HashMap<String, String> = HashMap::new();
        let mut current_test_keys: HashSet<String> = HashSet::new();
        let mut test_key_to_current_id: HashMap<String, String> = HashMap::new();

        for t in coverage.tests_by_id.values() {
            let file = t.file_name.as_deref().unwrap_or("");
            let pos = t.start_position.unwrap_or(Position { line: 0, column: 0 });
            let k = test_key(file, pos, &t.name);
            current_test_keys.insert(k.clone());
            test_key_to_current_id.insert(k, t.id.clone());
        }

        if let Some(ref old_test_files) = previous_report.test_files {
            for (rel_file, tf) in old_test_files {
                for old_t in &tf.tests {
                    let pos = old_t
                        .location
                        .map(|l| l.from_schema_location().start)
                        .unwrap_or(Position { line: 0, column: 0 });
                    let k = test_key(rel_file, pos, &old_t.name);
                    old_test_id_to_key.insert(old_t.id.clone(), k.clone());
                    if !current_test_keys.contains(&k) {
                        outcome.preserved_tests.push(TestResult {
                            id: old_t.id.clone(),
                            name: old_t.name.clone(),
                            status: TestStatus::Success,
                            time_spent_ms: 0,
                            file_name: if rel_file.is_empty() {
                                None
                            } else {
                                Some(rel_file.clone())
                            },
                            start_position: old_t.location.map(|l| l.from_schema_location().start),
                            failure_message: None,
                        });
                    }
                }
            }
        }

        // Process each file in the previous report
        for (rel_file, old_file) in &previous_report.files {
            let old_code = normalize_lf(&old_file.source);
            let Some(new_code_raw) = current_sources.get(rel_file) else {
                // File not in current mutated sources: preserve if outside current mutate scope
                if !mutated_files.contains(rel_file) {
                    for old_m in &old_file.mutants {
                        outcome
                            .preserved_out_of_scope
                            .push(schema_to_mutant_result(rel_file, old_m));
                    }
                }
                continue;
            };
            let new_code = normalize_lf(new_code_raw);
            let line_map = compute_unchanged_line_map(&old_code, &new_code);

            for old_m in &old_file.mutants {
                let loc0 = old_m.location.from_schema_location();
                let Some(shifted_loc) = shift_location(&loc0, &line_map) else {
                    // Mutant overlaps an edited line -> cannot reuse
                    continue;
                };

                let replacement = old_m.replacement.as_deref().unwrap_or("");
                let key = mutant_key(rel_file, &shifted_loc, &old_m.mutator_name, replacement);
                let Some(curr_m) = current_by_key.get(&key) else {
                    if !mutated_files.contains(rel_file) {
                        let mut preserved = schema_to_mutant_result(rel_file, old_m);
                        preserved.location = shifted_loc;
                        outcome.preserved_out_of_scope.push(preserved);
                    }
                    continue;
                };

                if curr_m.status.is_some() {
                    continue;
                }

                if can_reuse_mutant(
                    old_m,
                    curr_m,
                    coverage,
                    &old_test_id_to_key,
                    &current_test_keys,
                ) {
                    let mut reused = MutantResult {
                        id: curr_m.id.clone(),
                        file_name: curr_m.file_name.clone(),
                        mutator_name: curr_m.mutator_name.clone(),
                        replacement: curr_m.replacement.clone(),
                        location: curr_m.location,
                        status: old_m.status,
                        status_reason: old_m.status_reason.clone(),
                        is_static: old_m.is_static,
                        covered_by: old_m.covered_by.as_ref().map(|ids| {
                            ids.iter()
                                .filter_map(|old_id| {
                                    old_test_id_to_key
                                        .get(old_id)
                                        .and_then(|k| test_key_to_current_id.get(k))
                                        .cloned()
                                })
                                .collect()
                        }),
                        killed_by: old_m.killed_by.as_ref().map(|ids| {
                            ids.iter()
                                .filter_map(|old_id| {
                                    old_test_id_to_key
                                        .get(old_id)
                                        .and_then(|k| test_key_to_current_id.get(k))
                                        .cloned()
                                })
                                .collect()
                        }),
                        tests_completed: old_m.tests_completed,
                        duration: old_m.duration,
                        description: old_m.description.clone(),
                    };
                    if reused.status_reason.is_none() {
                        reused.status_reason = Some("Reused from incremental report".to_string());
                    }
                    outcome.reused_results.insert(curr_m.id.clone(), reused);
                }
            }
        }

        outcome
    }
}

fn can_reuse_mutant(
    old_m: &SchemaMutantResult,
    curr_m: &Mutant,
    coverage: &TestCoverage,
    old_test_id_to_key: &HashMap<String, String>,
    current_test_keys: &HashSet<String>,
) -> bool {
    if !coverage.has_coverage {
        return true;
    }
    if old_m.status == MutantStatus::Ignored {
        return false;
    }

    let old_covering_keys: HashSet<&String> = old_m
        .covered_by
        .iter()
        .flatten()
        .filter_map(|id| old_test_id_to_key.get(id))
        .collect();

    let new_covering_tests = coverage.covering_tests(&curr_m.id);
    let new_covering_keys: HashSet<String> = new_covering_tests
        .iter()
        .map(|t| {
            let file = t.file_name.as_deref().unwrap_or("");
            let pos = t.start_position.unwrap_or(Position { line: 0, column: 0 });
            test_key(file, pos, &t.name)
        })
        .collect();

    if old_m.status == MutantStatus::Killed {
        let old_killed_keys: Vec<&String> = old_m
            .killed_by
            .iter()
            .flatten()
            .filter_map(|id| old_test_id_to_key.get(id))
            .collect();
        let is_static = old_m.is_static.unwrap_or(false) || coverage.has_static_coverage(&curr_m.id);
        old_killed_keys.into_iter().any(|k| {
            if is_static {
                current_test_keys.contains(k)
            } else {
                new_covering_keys.contains(k)
            }
        })
    } else {
        // Survived, NoCoverage, Timeout, CompileError, RuntimeError:
        // Reusable iff no newly added covering test covers this mutant
        new_covering_keys
            .iter()
            .all(|k| old_covering_keys.contains(k))
    }
}

fn mutant_key(file: &str, loc: &Location, mutator: &str, replacement: &str) -> String {
    format!(
        "{file}@{}:{}-{}:{}\n{mutator}: {replacement}",
        loc.start.line, loc.start.column, loc.end.line, loc.end.column
    )
}

fn test_key(file: &str, pos: Position, name: &str) -> String {
    format!("{file}@{}:{}\n{name}", pos.line, pos.column)
}

fn normalize_lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Maps old 0-based line indices -> new 0-based line indices for unchanged lines.
fn compute_unchanged_line_map(old_code: &str, new_code: &str) -> HashMap<usize, usize> {
    let diff = TextDiff::from_lines(old_code, new_code);
    let mut map = HashMap::new();
    for change in diff.iter_all_changes() {
        if change.tag() == ChangeTag::Equal {
            if let (Some(old_i), Some(new_i)) = (change.old_index(), change.new_index()) {
                map.insert(old_i, new_i);
            }
        }
    }
    map
}

fn shift_location(loc: &Location, line_map: &HashMap<usize, usize>) -> Option<Location> {
    // Every line in [start.line..=end.line] must be unchanged
    let mut new_start_line = None;
    let mut new_end_line = None;
    for l in loc.start.line..=loc.end.line {
        let mapped = *line_map.get(&l)?;
        if l == loc.start.line {
            new_start_line = Some(mapped);
        }
        if l == loc.end.line {
            new_end_line = Some(mapped);
        }
    }
    Some(Location {
        start: Position {
            line: new_start_line?,
            column: loc.start.column,
        },
        end: Position {
            line: new_end_line?,
            column: loc.end.column,
        },
    })
}

fn schema_to_mutant_result(rel_file: &str, m: &SchemaMutantResult) -> MutantResult {
    MutantResult {
        id: m.id.clone(),
        file_name: rel_file.to_string(),
        mutator_name: m.mutator_name.clone(),
        replacement: m.replacement.clone().unwrap_or_default(),
        location: m.location.from_schema_location(),
        status: m.status,
        status_reason: m.status_reason.clone(),
        is_static: m.is_static,
        covered_by: m.covered_by.clone(),
        killed_by: m.killed_by.clone(),
        tests_completed: m.tests_completed,
        duration: m.duration,
        description: m.description.clone(),
    }
}
