use crate::core::{Location, Mutant, MutantActivation, MutantCoverage, Position};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub id: String,
    pub name: String,
    pub status: TestStatus,
    pub time_spent_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_position: Option<Position>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DryRunStatus {
    Complete,
    Error,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunResult {
    pub status: DryRunStatus,
    #[serde(default)]
    pub tests: Vec<TestResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutant_coverage: Option<MutantCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MutantRunStatus {
    Killed,
    Survived,
    Timeout,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutantRunResult {
    pub status: MutantRunStatus,
    #[serde(default)]
    pub killed_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub nr_of_tests: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRunnerCapabilities {
    pub reload_environment: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTiming {
    pub net: u64,
    pub overhead: u64,
}

#[derive(Debug, Clone)]
pub struct DryRunOptions {
    pub timeout_ms: u64,
    pub coverage_analysis: crate::config::CoverageAnalysis,
    pub disable_bail: bool,
    pub files: Vec<String>,
    pub test_files: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct MutantRunOptions {
    pub active_mutant: Mutant,
    pub timeout_ms: u64,
    pub test_filter: Option<Vec<String>>,
    pub sandbox_file_name: String,
    pub hit_limit: Option<u64>,
    pub disable_bail: bool,
    pub reload_environment: bool,
    pub mutant_activation: MutantActivation,
}

/// Utility for converting a dry-run-like test execution result into a `MutantRunResult`.
pub fn to_mutant_run_result(
    result: DryRunResult,
    disable_bail: bool,
    hit_count: Option<u64>,
    hit_limit: Option<u64>,
) -> MutantRunResult {
    if let (Some(count), Some(limit)) = (hit_count, hit_limit) {
        if count > limit {
            return MutantRunResult {
                status: MutantRunStatus::Timeout,
                killed_by: vec![],
                failure_message: None,
                error_message: None,
                nr_of_tests: result.tests.len(),
                reason: Some(format!("Hit limit reached ({count}/{limit})")),
            };
        }
    }

    match result.status {
        DryRunStatus::Timeout => MutantRunResult {
            status: MutantRunStatus::Timeout,
            killed_by: vec![],
            failure_message: None,
            error_message: None,
            nr_of_tests: result.tests.len(),
            reason: Some("Timeout".to_string()),
        },
        DryRunStatus::Error => MutantRunResult {
            status: MutantRunStatus::Error,
            killed_by: vec![],
            failure_message: None,
            error_message: result.error_message,
            nr_of_tests: result.tests.len(),
            reason: None,
        },
        DryRunStatus::Complete => {
            let failed: Vec<&TestResult> = result
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Failed)
                .collect();
            if failed.is_empty() {
                MutantRunResult {
                    status: MutantRunStatus::Survived,
                    killed_by: vec![],
                    failure_message: None,
                    error_message: None,
                    nr_of_tests: result.tests.len(),
                    reason: None,
                }
            } else {
                let killed_by: Vec<String> = if disable_bail {
                    failed.iter().map(|t| t.id.clone()).collect()
                } else {
                    vec![failed[0].id.clone()]
                };
                let failure_message = failed
                    .first()
                    .and_then(|t| t.failure_message.clone())
                    .or_else(|| Some("Test failed".to_string()));
                MutantRunResult {
                    status: MutantRunStatus::Killed,
                    killed_by,
                    failure_message,
                    error_message: None,
                    nr_of_tests: result.tests.len(),
                    reason: None,
                }
            }
        }
    }
}

/// Optional range parsed from `file:startLine[:startCol]-endLine[:endCol]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutateRange {
    pub file_pattern: String,
    pub range: Option<Location>,
}
