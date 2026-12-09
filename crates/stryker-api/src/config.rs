use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CoverageAnalysis {
    Off,
    All,
    PerTest,
}

impl Default for CoverageAnalysis {
    fn default() -> Self {
        Self::PerTest
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConcurrencySetting {
    Number(usize),
    Percent(String),
}

impl ConcurrencySetting {
    pub fn resolve(&self) -> usize {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        match self {
            Self::Number(n) => (*n).max(1),
            Self::Percent(s) => {
                let pct = s
                    .trim()
                    .trim_end_matches('%')
                    .parse::<f64>()
                    .unwrap_or(100.0)
                    .clamp(0.0, 100.0);
                ((cpus as f64) * (pct / 100.0)).floor().max(1.0) as usize
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CleanTempDir {
    Bool(bool),
    Mode(String), // "always"
}

impl Default for CleanTempDir {
    fn default() -> Self {
        Self::Bool(true)
    }
}

impl CleanTempDir {
    pub fn is_always(&self) -> bool {
        matches!(self, Self::Mode(s) if s == "always")
    }

    pub fn should_clean_on_success(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Mode(s) => s == "always",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DisableTypeChecks {
    Bool(bool),
    Glob(String),
}

impl Default for DisableTypeChecks {
    fn default() -> Self {
        Self::Bool(true)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    #[serde(default = "default_high")]
    pub high: f64,
    #[serde(default = "default_low")]
    pub low: f64,
    #[serde(default)]
    pub r#break: Option<f64>,
}

fn default_high() -> f64 {
    80.0
}
fn default_low() -> f64 {
    60.0
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            high: 80.0,
            low: 60.0,
            r#break: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutatorConfig {
    #[serde(default)]
    pub excluded_mutations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRunnerConfig {
    #[serde(default = "default_command")]
    pub command: String,
}

fn default_command() -> String {
    "npm test".to_string()
}

impl Default for CommandRunnerConfig {
    fn default() -> Self {
        Self {
            command: default_command(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearTextReporterConfig {
    #[serde(default = "default_true")]
    pub allow_color: bool,
    #[serde(default)]
    pub allow_emojis: bool,
    #[serde(default = "default_true")]
    pub log_tests: bool,
    #[serde(default = "default_max_tests_to_log")]
    pub max_tests_to_log: usize,
    #[serde(default = "default_true")]
    pub report_tests: bool,
    #[serde(default = "default_true")]
    pub report_mutants: bool,
    #[serde(default = "default_true")]
    pub report_score_table: bool,
    #[serde(default)]
    pub skip_full: bool,
}

fn default_true() -> bool {
    true
}
fn default_max_tests_to_log() -> usize {
    3
}

impl Default for ClearTextReporterConfig {
    fn default() -> Self {
        Self {
            allow_color: true,
            allow_emojis: false,
            log_tests: true,
            max_tests_to_log: 3,
            report_tests: true,
            report_mutants: true,
            report_score_table: true,
            skip_full: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlReporterConfig {
    #[serde(default = "default_html_file")]
    pub file_name: String,
}

fn default_html_file() -> String {
    "reports/mutation/mutation.html".to_string()
}

impl Default for HtmlReporterConfig {
    fn default() -> Self {
        Self {
            file_name: default_html_file(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonReporterConfig {
    #[serde(default = "default_json_file")]
    pub file_name: String,
}

fn default_json_file() -> String {
    "reports/mutation/mutation.json".to_string()
}

impl Default for JsonReporterConfig {
    fn default() -> Self {
        Self {
            file_name: default_json_file(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventReporterConfig {
    #[serde(default = "default_event_dir")]
    pub base_dir: String,
}

fn default_event_dir() -> String {
    "reports/mutation/events".to_string()
}

impl Default for EventReporterConfig {
    fn default() -> Self {
        Self {
            base_dir: default_event_dir(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardReporterConfig {
    #[serde(default = "default_dashboard_url")]
    pub base_url: String,
    #[serde(default = "default_report_type")]
    pub report_type: String, // "full" | "mutationScore"
    pub project: Option<String>,
    pub version: Option<String>,
    pub module: Option<String>,
}

fn default_dashboard_url() -> String {
    "https://dashboard.stryker-mutator.io/api/reports".to_string()
}
fn default_report_type() -> String {
    "full".to_string()
}

impl Default for DashboardReporterConfig {
    fn default() -> Self {
        Self {
            base_url: default_dashboard_url(),
            report_type: default_report_type(),
            project: None,
            version: None,
            module: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VitestConfig {
    pub config_file: Option<String>,
    pub dir: Option<String>,
    #[serde(default = "default_true")]
    pub related: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JestConfig {
    pub config_file: Option<String>,
    #[serde(default = "default_true")]
    pub enable_find_related_tests: bool,
    pub project_type: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MochaConfig {
    pub config: Option<String>,
    pub spec: Option<Vec<String>>,
    pub require: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypescriptCheckerConfig {
    #[serde(default = "default_true")]
    pub prioritize_performance_over_accuracy: bool,
    #[serde(default)]
    pub experimental_native_preview: bool,
}

impl Default for TypescriptCheckerConfig {
    fn default() -> Self {
        Self {
            prioritize_performance_over_accuracy: true,
            experimental_native_preview: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrykerConfig {
    #[serde(default = "default_test_runner")]
    pub test_runner: String,
    #[serde(default)]
    pub command_runner: CommandRunnerConfig,
    #[serde(default)]
    pub coverage_analysis: CoverageAnalysis,
    #[serde(default = "default_mutate")]
    pub mutate: Vec<String>,
    #[serde(default)]
    pub test_files: Vec<String>,
    #[serde(default)]
    pub mutator: MutatorConfig,
    #[serde(default)]
    pub checkers: Vec<String>,
    #[serde(default)]
    pub ignorers: Vec<String>,
    #[serde(default = "default_reporters")]
    pub reporters: Vec<String>,
    #[serde(default)]
    pub thresholds: Thresholds,
    #[serde(rename = "timeoutMS", default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_timeout_factor")]
    pub timeout_factor: f64,
    #[serde(default = "default_dry_run_timeout_minutes")]
    pub dry_run_timeout_minutes: f64,
    #[serde(default)]
    pub concurrency: Option<ConcurrencySetting>,
    #[serde(default)]
    pub max_test_runner_reuse: usize,
    #[serde(default)]
    pub disable_bail: bool,
    #[serde(default)]
    pub ignore_static: bool,
    #[serde(default)]
    pub dry_run_only: bool,
    #[serde(default)]
    pub allow_empty: bool,
    #[serde(default)]
    pub incremental: bool,
    #[serde(default = "default_incremental_file")]
    pub incremental_file: String,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub in_place: bool,
    #[serde(default = "default_temp_dir_name")]
    pub temp_dir_name: String,
    #[serde(default)]
    pub clean_temp_dir: CleanTempDir,
    #[serde(default = "default_true")]
    pub symlink_node_modules: bool,
    #[serde(default)]
    pub ignore_patterns: Vec<String>,
    #[serde(default)]
    pub build_command: Option<String>,
    #[serde(default)]
    pub disable_type_checks: DisableTypeChecks,
    #[serde(default = "default_tsconfig_file")]
    pub tsconfig_file: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default = "default_true")]
    pub allow_console_colors: bool,
    #[serde(default)]
    pub clear_text_reporter: ClearTextReporterConfig,
    #[serde(default)]
    pub html_reporter: HtmlReporterConfig,
    #[serde(default)]
    pub json_reporter: JsonReporterConfig,
    #[serde(default)]
    pub event_reporter: EventReporterConfig,
    #[serde(default)]
    pub dashboard: DashboardReporterConfig,
    #[serde(default)]
    pub vitest: VitestConfig,
    #[serde(default)]
    pub jest: JestConfig,
    #[serde(default)]
    pub mocha_options: MochaConfig,
    #[serde(default)]
    pub typescript_checker: TypescriptCheckerConfig,
    #[serde(default)]
    pub test_runner_node_args: Vec<String>,
}

fn default_test_runner() -> String {
    "command".to_string()
}

pub fn default_mutate() -> Vec<String> {
    vec![
        "{src,lib}/**/*.{js,ts,jsx,tsx,mjs,cjs,mts,cts,html,vue,svelte}".to_string(),
        "!{src,lib}/**/*.{spec,Spec,test,Test}.{js,ts,jsx,tsx,mjs,cjs,mts,cts}".to_string(),
        "!{src,lib}/**/__tests__/**/*".to_string(),
    ]
}

fn default_reporters() -> Vec<String> {
    vec![
        "clear-text".to_string(),
        "progress".to_string(),
        "html".to_string(),
    ]
}

fn default_timeout_ms() -> u64 {
    5000
}

fn default_timeout_factor() -> f64 {
    1.5
}

fn default_dry_run_timeout_minutes() -> f64 {
    5.0
}

fn default_incremental_file() -> String {
    "reports/stryker-incremental.json".to_string()
}

fn default_temp_dir_name() -> String {
    ".stryker-tmp".to_string()
}

fn default_tsconfig_file() -> String {
    "tsconfig.json".to_string()
}

fn default_log_level() -> String {
    "info".to_string()
}

impl Default for StrykerConfig {
    fn default() -> Self {
        Self {
            test_runner: default_test_runner(),
            command_runner: CommandRunnerConfig::default(),
            coverage_analysis: CoverageAnalysis::default(),
            mutate: default_mutate(),
            test_files: vec![],
            mutator: MutatorConfig::default(),
            checkers: vec![],
            ignorers: vec![],
            reporters: default_reporters(),
            thresholds: Thresholds::default(),
            timeout_ms: default_timeout_ms(),
            timeout_factor: default_timeout_factor(),
            dry_run_timeout_minutes: default_dry_run_timeout_minutes(),
            concurrency: None,
            max_test_runner_reuse: 0,
            disable_bail: false,
            ignore_static: false,
            dry_run_only: false,
            allow_empty: false,
            incremental: false,
            incremental_file: default_incremental_file(),
            force: false,
            in_place: false,
            temp_dir_name: default_temp_dir_name(),
            clean_temp_dir: CleanTempDir::default(),
            symlink_node_modules: true,
            ignore_patterns: vec![],
            build_command: None,
            disable_type_checks: DisableTypeChecks::default(),
            tsconfig_file: default_tsconfig_file(),
            log_level: default_log_level(),
            allow_console_colors: true,
            clear_text_reporter: ClearTextReporterConfig::default(),
            html_reporter: HtmlReporterConfig::default(),
            json_reporter: JsonReporterConfig::default(),
            event_reporter: EventReporterConfig::default(),
            dashboard: DashboardReporterConfig::default(),
            vitest: VitestConfig::default(),
            jest: JestConfig::default(),
            mocha_options: MochaConfig::default(),
            typescript_checker: TypescriptCheckerConfig::default(),
            test_runner_node_args: vec![],
        }
    }
}

impl StrykerConfig {
    /// Resolve effective worker concurrency matching StrykerJS:
    /// default is `n > 4 ? n - 1 : n`.
    pub fn resolved_concurrency(&self) -> usize {
        if let Some(ref c) = self.concurrency {
            return c.resolve();
        }
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        if cpus > 4 {
            cpus - 1
        } else {
            cpus.max(1)
        }
    }
}
