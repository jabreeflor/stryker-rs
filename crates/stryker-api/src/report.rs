use crate::config::Thresholds;
use crate::core::{Location, MutantStatus};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Exact `mutation-testing-report-schema` v1.0 root document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationTestReport {
    pub schema_version: String,
    pub thresholds: Thresholds,
    pub files: BTreeMap<String, FileResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_files: Option<BTreeMap<String, TestFile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<FrameworkInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileResult {
    pub language: String,
    pub source: String,
    pub mutants: Vec<SchemaMutantResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaMutantResult {
    pub id: String,
    pub mutator_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    pub location: Location, // 1-based!
    pub status: MutantStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    #[serde(rename = "static", skip_serializing_if = "Option::is_none")]
    pub is_static: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub killed_by: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests_completed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub tests: Vec<TestDefinition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestDefinition {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>, // 1-based!
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameworkInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branding: Option<BrandingInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandingInfo {
    pub homepage_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub killed: usize,
    pub timeout: usize,
    pub survived: usize,
    pub no_coverage: usize,
    pub compile_errors: usize,
    pub runtime_errors: usize,
    pub ignored: usize,
    pub pending: usize,
    pub total_detected: usize,
    pub total_undetected: usize,
    pub total_covered: usize,
    pub total_valid: usize,
    pub total_invalid: usize,
    pub total_mutants: usize,
    pub mutation_score: f64,
    pub mutation_score_based_on_covered_code: f64,
}

impl Metrics {
    pub fn from_statuses<'a>(statuses: impl IntoIterator<Item = &'a MutantStatus>) -> Self {
        let mut m = Self::default();
        for s in statuses {
            match s {
                MutantStatus::Killed => m.killed += 1,
                MutantStatus::Timeout => m.timeout += 1,
                MutantStatus::Survived => m.survived += 1,
                MutantStatus::NoCoverage => m.no_coverage += 1,
                MutantStatus::CompileError => m.compile_errors += 1,
                MutantStatus::RuntimeError => m.runtime_errors += 1,
                MutantStatus::Ignored => m.ignored += 1,
                MutantStatus::Pending => m.pending += 1,
            }
        }
        m.total_detected = m.killed + m.timeout;
        m.total_undetected = m.survived + m.no_coverage;
        m.total_covered = m.total_detected + m.survived;
        m.total_valid = m.total_detected + m.total_undetected;
        m.total_invalid = m.runtime_errors + m.compile_errors;
        m.total_mutants = m.total_valid + m.total_invalid + m.ignored + m.pending;
        m.mutation_score = if m.total_valid > 0 {
            (m.total_detected as f64 / m.total_valid as f64) * 100.0
        } else {
            f64::NAN
        };
        m.mutation_score_based_on_covered_code = if m.total_covered > 0 {
            (m.total_detected as f64 / m.total_covered as f64) * 100.0
        } else {
            f64::NAN
        };
        m
    }
}

pub fn language_for_file(file_name: &str) -> &'static str {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
    {
        "typescript"
    } else if lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".vue")
        || lower.ends_with(".svelte")
    {
        "html"
    } else {
        "javascript"
    }
}
