use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Exact instrumentation runtime constants matching `@stryker-mutator/api`.
pub const NAMESPACE: &str = "__stryker__";
pub const MUTATION_COVERAGE_OBJECT: &str = "mutantCoverage";
pub const ACTIVE_MUTANT: &str = "activeMutant";
pub const CURRENT_TEST_ID: &str = "currentTestId";
pub const HIT_COUNT: &str = "hitCount";
pub const HIT_LIMIT: &str = "hitLimit";
pub const ACTIVE_MUTANT_ENV_VARIABLE: &str = "__STRYKER_ACTIVE_MUTANT__";
pub const HIT_LIMIT_FACTOR: u64 = 100;

/// 0-based position internally (matching StrykerJS `Position`).
/// Converted to 1-based when serializing `mutation-testing-report-schema`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Location {
    pub start: Position,
    pub end: Position,
}

impl Location {
    /// Convert 0-based internal location to 1-based report schema location.
    pub fn to_schema_location(&self) -> Location {
        Location {
            start: Position {
                line: self.start.line + 1,
                column: self.start.column + 1,
            },
            end: Position {
                line: self.end.line + 1,
                column: self.end.column + 1,
            },
        }
    }

    /// Convert 1-based report schema location to 0-based internal location.
    pub fn from_schema_location(&self) -> Location {
        Location {
            start: Position {
                line: self.start.line.saturating_sub(1),
                column: self.start.column.saturating_sub(1),
            },
            end: Position {
                line: self.end.line.saturating_sub(1),
                column: self.end.column.saturating_sub(1),
            },
        }
    }

    /// True if `self` overlaps `other` (inclusive endpoints).
    pub fn overlaps(&self, other: &Location) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    /// True if `self` is completely included within `container`.
    pub fn is_included_in(&self, container: &Location) -> bool {
        self.start >= container.start && self.end <= container.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MutantStatus {
    Killed,
    Survived,
    NoCoverage,
    Timeout,
    CompileError,
    RuntimeError,
    Ignored,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutantActivation {
    Static,
    Runtime,
}

/// Mutant produced by the instrumenter (matches `@stryker-mutator/api` `Mutant`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mutant {
    pub id: String,
    pub file_name: String,
    pub mutator_name: String,
    pub replacement: String,
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<MutantStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    /// Byte span in the original file (used by TS checker / incremental tooling).
    #[serde(skip)]
    pub byte_range: (usize, usize),
}

/// Final tested mutant result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutantResult {
    pub id: String,
    pub file_name: String,
    pub mutator_name: String,
    pub replacement: String,
    pub location: Location,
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

/// Coverage data map: mutant_id -> hit_count.
pub type CoverageData = HashMap<String, u64>;
/// Coverage data map per test ID: test_id -> (mutant_id -> hit_count).
pub type CoveragePerTestId = HashMap<String, CoverageData>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutantCoverage {
    #[serde(rename = "static", default)]
    pub static_coverage: CoverageData,
    #[serde(default)]
    pub per_test: CoveragePerTestId,
}

impl MutantCoverage {
    pub fn merge(&mut self, other: MutantCoverage) {
        for (id, count) in other.static_coverage {
            *self.static_coverage.entry(id).or_insert(0) += count;
        }
        for (test_id, cov) in other.per_test {
            let entry = self.per_test.entry(test_id).or_default();
            for (id, count) in cov {
                *entry.entry(id).or_insert(0) += count;
            }
        }
    }
}
