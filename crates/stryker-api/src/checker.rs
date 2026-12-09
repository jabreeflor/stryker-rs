use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckStatus {
    Passed,
    CompileError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub status: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CheckResult {
    pub fn passed() -> Self {
        Self {
            status: CheckStatus::Passed,
            reason: None,
        }
    }

    pub fn compile_error(reason: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::CompileError,
            reason: Some(reason.into()),
        }
    }
}
