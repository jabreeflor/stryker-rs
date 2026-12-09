use anyhow::Result;
use console::style;
use indicatif::{ProgressBar, ProgressStyle};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use stryker_api::{
    language_for_file, BrandingInfo, FileResult, FrameworkInfo, Metrics, MutantResult,
    MutantStatus, MutationTestReport, SchemaMutantResult, StrykerConfig, TestDefinition, TestFile,
    TestResult,
};

/// Build an exact `mutation-testing-report-schema` v1.0 report document.
pub fn build_mutation_test_report(
    config: &StrykerConfig,
    project_root: &Path,
    sources: &HashMap<String, String>,
    results: &[MutantResult],
    tests: &[TestResult],
) -> MutationTestReport {
    // Remap test IDs to sequential `"0"`, `"1"`, ...
    let mut test_id_map: HashMap<String, String> = HashMap::new();
    let mut test_files: BTreeMap<String, TestFile> = BTreeMap::new();

    for (idx, t) in tests.iter().enumerate() {
        let new_id = idx.to_string();
        test_id_map.insert(t.id.clone(), new_id.clone());
        let key = t.file_name.clone().unwrap_or_default();
        let entry = test_files.entry(key).or_insert_with(|| TestFile {
            source: None,
            tests: Vec::new(),
        });
        entry.tests.push(TestDefinition {
            id: new_id,
            name: t.name.clone(),
            location: t.start_position.map(|p| stryker_api::Location {
                start: stryker_api::Position {
                    line: p.line + 1,
                    column: p.column + 1,
                },
                end: stryker_api::Position {
                    line: p.line + 1,
                    column: p.column + 1,
                },
            }),
        });
    }

    let mut files: BTreeMap<String, FileResult> = BTreeMap::new();
    for m in results {
        let file_entry = files.entry(m.file_name.clone()).or_insert_with(|| FileResult {
            language: language_for_file(&m.file_name).to_string(),
            source: sources.get(&m.file_name).cloned().unwrap_or_default(),
            mutants: Vec::new(),
        });
        file_entry.mutants.push(SchemaMutantResult {
            id: m.id.clone(),
            mutator_name: m.mutator_name.clone(),
            replacement: Some(m.replacement.clone()),
            location: m.location.to_schema_location(),
            status: m.status,
            status_reason: m.status_reason.clone(),
            is_static: m.is_static,
            covered_by: m.covered_by.as_ref().map(|ids| {
                ids.iter()
                    .map(|id| test_id_map.get(id).cloned().unwrap_or_else(|| id.clone()))
                    .collect()
            }),
            killed_by: m.killed_by.as_ref().map(|ids| {
                ids.iter()
                    .map(|id| test_id_map.get(id).cloned().unwrap_or_else(|| id.clone()))
                    .collect()
            }),
            tests_completed: m.tests_completed,
            duration: m.duration,
            description: m.description.clone(),
        });
    }

    MutationTestReport {
        schema_version: "1.0".to_string(),
        thresholds: config.thresholds.clone(),
        files,
        test_files: if test_files.is_empty() {
            None
        } else {
            Some(test_files)
        },
        project_root: Some(project_root.to_string_lossy().into_owned()),
        config: serde_json::to_value(config).ok(),
        framework: Some(FrameworkInfo {
            name: "StrykerRS".to_string(),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            branding: Some(BrandingInfo {
                homepage_url: "https://stryker-mutator.io".to_string(),
                image_url: None,
            }),
        }),
    }
}

pub struct BroadcastReporter {
    config: StrykerConfig,
    root: PathBuf,
    progress_bar: Option<ProgressBar>,
    append_only: bool,
    dots: bool,
    event_recorder: bool,
    event_counter: AtomicUsize,
    started_at: Instant,
    last_append_log: std::sync::Mutex<Instant>,
    total_to_test: AtomicUsize,
    tested_count: AtomicUsize,
    survived_count: AtomicUsize,
    timeout_count: AtomicUsize,
}

impl BroadcastReporter {
    pub fn new(config: StrykerConfig, root: PathBuf) -> Self {
        let has = |name: &str| config.reporters.iter().any(|r| r == name);
        let progress_bar = if has("progress") {
            let pb = ProgressBar::new(0);
            pb.set_style(
                ProgressStyle::with_template(
                    "Mutation testing [{bar:40.cyan/blue}] {percent}% ({pos}/{len}) {msg}",
                )
                .unwrap()
                .progress_chars("=> "),
            );
            Some(pb)
        } else {
            None
        };

        Self {
            append_only: has("progress-append-only"),
            dots: has("dots"),
            event_recorder: has("event-recorder"),
            config,
            root,
            progress_bar,
            event_counter: AtomicUsize::new(0),
            started_at: Instant::now(),
            last_append_log: std::sync::Mutex::new(Instant::now()),
            total_to_test: AtomicUsize::new(0),
            tested_count: AtomicUsize::new(0),
            survived_count: AtomicUsize::new(0),
            timeout_count: AtomicUsize::new(0),
        }
    }

    pub fn on_mutation_testing_plan_ready(&self, total_mutants: usize) {
        self.total_to_test.store(total_mutants, Ordering::Relaxed);
        if let Some(ref pb) = self.progress_bar {
            pb.set_length(total_mutants as u64);
        }
        if self.event_recorder {
            self.write_event(
                "onMutationTestingPlanReady",
                &serde_json::json!({ "totalMutants": total_mutants }),
            );
        }
    }

    pub fn on_mutant_tested(&self, result: &MutantResult) {
        let tested = self.tested_count.fetch_add(1, Ordering::Relaxed) + 1;
        if result.status == MutantStatus::Survived {
            self.survived_count.fetch_add(1, Ordering::Relaxed);
        } else if result.status == MutantStatus::Timeout {
            self.timeout_count.fetch_add(1, Ordering::Relaxed);
        }

        if self.dots {
            let sym = match result.status {
                MutantStatus::Killed => ".".to_string(),
                MutantStatus::Timeout => format!("{}", style("T").yellow()),
                MutantStatus::Survived => format!("{}", style("S").red().bold()),
                MutantStatus::RuntimeError => format!("{}", style("E").yellow()),
                _ => String::new(),
            };
            if !sym.is_empty() {
                print!("{sym}");
                let _ = std::io::stdout().flush();
            }
        }

        if let Some(ref pb) = self.progress_bar {
            pb.inc(1);
            let surv = self.survived_count.load(Ordering::Relaxed);
            let to = self.timeout_count.load(Ordering::Relaxed);
            pb.set_message(format!("{surv} survived, {to} timed out"));
        }

        if self.append_only {
            if let Ok(mut last) = self.last_append_log.lock() {
                if last.elapsed().as_secs() >= 10 {
                    *last = Instant::now();
                    let total = self.total_to_test.load(Ordering::Relaxed).max(1);
                    let pct = (tested as f64 / total as f64) * 100.0;
                    let surv = self.survived_count.load(Ordering::Relaxed);
                    let to = self.timeout_count.load(Ordering::Relaxed);
                    println!(
                        "Mutation testing {pct:.0}% (elapsed: {}s) {tested}/{total} tested ({surv} survived, {to} timed out)",
                        self.started_at.elapsed().as_secs()
                    );
                }
            }
        }

        if self.event_recorder {
            self.write_event("onMutantTested", result);
        }
    }

    pub async fn on_report_ready(&self, report: &MutationTestReport) -> Result<()> {
        if let Some(ref pb) = self.progress_bar {
            pb.finish_and_clear();
        }
        if self.dots {
            println!();
        }

        let has = |name: &str| self.config.reporters.iter().any(|r| r == name);

        if has("json") {
            let path = self.root.join(&self.config.json_reporter.file_name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let json = serde_json::to_string(report)?;
            std::fs::write(&path, json)?;
        }

        if has("html") {
            let path = self.root.join(&self.config.html_reporter.file_name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let html = render_html_report(report)?;
            std::fs::write(&path, html)?;
        }

        if has("clear-text") {
            print_clear_text_report(report, &self.config);
        }

        if has("dashboard") {
            let _ = upload_dashboard_report(report, &self.config).await;
        }

        if self.event_recorder {
            self.write_event("onMutationTestReportReady", report);
        }

        Ok(())
    }

    fn write_event<T: serde::Serialize>(&self, event_name: &str, payload: &T) {
        let idx = self.event_counter.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join(&self.config.event_reporter.base_dir);
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("{idx:05}-{event_name}.json"));
        if let Ok(json) = serde_json::to_string_pretty(payload) {
            let _ = std::fs::write(file, json);
        }
    }
}

fn print_clear_text_report(report: &MutationTestReport, config: &StrykerConfig) {
    let ct = &config.clear_text_reporter;
    let use_color = ct.allow_color && config.allow_console_colors;

    if ct.report_mutants {
        for (file, fr) in &report.files {
            let lines: Vec<&str> = fr.source.lines().collect();
            for m in &fr.mutants {
                if !matches!(m.status, MutantStatus::Survived | MutantStatus::NoCoverage) {
                    continue;
                }
                let tag = match m.status {
                    MutantStatus::Survived => "[Survived]",
                    MutantStatus::NoCoverage => "[NoCoverage]",
                    _ => continue,
                };
                if use_color {
                    println!("{} {}", style(tag).red().bold(), m.mutator_name);
                } else {
                    println!("{tag} {}", m.mutator_name);
                }
                println!(
                    "{}:{}:{}",
                    file, m.location.start.line, m.location.start.column
                );
                let line_idx = m.location.start.line.saturating_sub(1);
                if let Some(orig_line) = lines.get(line_idx) {
                    if use_color {
                        println!("{}", style(format!("-   {orig_line}")).red());
                    } else {
                        println!("-   {orig_line}");
                    }
                }
                if let Some(ref repl) = m.replacement {
                    let first_repl = repl.lines().next().unwrap_or("");
                    if use_color {
                        println!("{}", style(format!("+   {first_repl}")).green());
                    } else {
                        println!("+   {first_repl}");
                    }
                }
                println!();
            }
        }
    }

    if ct.report_score_table {
        let mut all_statuses: Vec<&MutantStatus> = Vec::new();
        for fr in report.files.values() {
            for m in &fr.mutants {
                all_statuses.push(&m.status);
            }
        }
        let total_metrics = Metrics::from_statuses(all_statuses);

        println!(
            "{:<38} | {:>10} | {:>10} | {:>8} | {:>9} | {:>10} | {:>8} | {:>8}",
            "File", "% score", "% covered", "# killed", "# timeout", "# survived", "# no cov", "# errors"
        );
        println!("{}", "-".repeat(120));

        let print_row = |label: &str, m: &Metrics| {
            let score_str = if m.mutation_score.is_nan() {
                "n/a".to_string()
            } else {
                format!("{:.2}", m.mutation_score)
            };
            let cov_str = if m.mutation_score_based_on_covered_code.is_nan() {
                "n/a".to_string()
            } else {
                format!("{:.2}", m.mutation_score_based_on_covered_code)
            };
            let truncated = if label.len() > 38 {
                format!("...{}", &label[label.len() - 35..])
            } else {
                label.to_string()
            };
            println!(
                "{:<38} | {:>10} | {:>10} | {:>8} | {:>9} | {:>10} | {:>8} | {:>8}",
                truncated,
                score_str,
                cov_str,
                m.killed,
                m.timeout,
                m.survived,
                m.no_coverage,
                m.total_invalid
            );
        };

        print_row("All files", &total_metrics);
        for (file, fr) in &report.files {
            let fm = Metrics::from_statuses(fr.mutants.iter().map(|m| &m.status));
            if ct.skip_full && fm.mutation_score >= 100.0 {
                continue;
            }
            print_row(file, &fm);
        }
        println!("{}", "-".repeat(120));
    }
}

fn render_html_report(report: &MutationTestReport) -> Result<String> {
    let json = serde_json::to_string(report)?.replace('<', "\\u003c");
    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>StrykerRS Mutation Testing Report</title>
<style>
  :root {{ --bg:#0f172a; --panel:#1e293b; --border:#334155; --text:#e2e8f0; --muted:#94a3b8; --green:#22c55e; --red:#ef4444; --amber:#f59e0b; --blue:#38bdf8; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; font-family:ui-sans-serif,system-ui,-apple-system,sans-serif; background:var(--bg); color:var(--text); padding:24px; }}
  h1 {{ margin:0 0 16px; font-size:22px; }}
  .summary {{ display:grid; grid-template-columns:repeat(auto-fit,minmax(140px,1fr)); gap:12px; margin-bottom:20px; }}
  .card {{ background:var(--panel); border:1px solid var(--border); border-radius:10px; padding:14px; }}
  .card .k {{ font-size:12px; color:var(--muted); text-transform:uppercase; }}
  .card .v {{ font-size:24px; font-weight:700; margin-top:4px; }}
  table {{ width:100%; border-collapse:collapse; background:var(--panel); border-radius:10px; overflow:hidden; margin-bottom:20px; }}
  th,td {{ padding:10px 12px; border-bottom:1px solid var(--border); text-align:left; font-size:13px; }}
  th {{ color:var(--muted); font-weight:600; }}
  .badge {{ display:inline-block; padding:2px 8px; border-radius:999px; font-size:11px; font-weight:600; }}
  .Killed {{ background:rgba(34,197,94,.2); color:var(--green); }}
  .Survived,.NoCoverage {{ background:rgba(239,68,68,.2); color:var(--red); }}
  .Timeout,.CompileError,.RuntimeError {{ background:rgba(245,158,11,.2); color:var(--amber); }}
  .Ignored {{ background:rgba(148,163,184,.2); color:var(--muted); }}
  pre {{ background:#020617; padding:12px; border-radius:8px; overflow:auto; font-size:12px; }}
</style>
</head>
<body>
<h1>StrykerRS Mutation Testing Report</h1>
<div id="summary" class="summary"></div>
<table id="files"><thead><tr><th>File</th><th>Score</th><th>Killed</th><th>Timeout</th><th>Survived</th><th>NoCov</th><th>Errors</th></tr></thead><tbody></tbody></table>
<div id="mutants"></div>
<script>
const report = {json};
const allMutants = Object.entries(report.files).flatMap(([f, fr]) => fr.mutants.map(m => ({{...m, file: f}})));
const count = s => allMutants.filter(m => m.status === s).length;
const killed = count('Killed'), timeout = count('Timeout'), survived = count('Survived'), nocov = count('NoCoverage');
const valid = killed + timeout + survived + nocov;
const score = valid ? ((killed + timeout) / valid * 100).toFixed(2) + '%' : 'n/a';
document.getElementById('summary').innerHTML = [
  ['Mutation Score', score], ['Total Mutants', allMutants.length], ['Killed', killed],
  ['Timeout', timeout], ['Survived', survived], ['No Coverage', nocov]
].map(([k,v]) => `<div class="card"><div class="k">${{k}}</div><div class="v">${{v}}</div></div>`).join('');
const tbody = document.querySelector('#files tbody');
for (const [f, fr] of Object.entries(report.files)) {{
  const c = s => fr.mutants.filter(m => m.status === s).length;
  const k = c('Killed'), t = c('Timeout'), s = c('Survived'), nc = c('NoCoverage'), er = c('CompileError') + c('RuntimeError');
  const v = k + t + s + nc;
  const sc = v ? ((k + t) / v * 100).toFixed(2) + '%' : 'n/a';
  tbody.innerHTML += `<tr><td>${{f}}</td><td>${{sc}}</td><td>${{k}}</td><td>${{t}}</td><td>${{s}}</td><td>${{nc}}</td><td>${{er}}</td></tr>`;
}}
const mutDiv = document.getElementById('mutants');
for (const m of allMutants.filter(x => x.status === 'Survived' || x.status === 'NoCoverage')) {{
  mutDiv.innerHTML += `<div class="card" style="margin-bottom:10px"><span class="badge ${{m.status}}">${{m.status}}</span> <strong>${{m.mutatorName}}</strong> — ${{m.file}}:${{m.location.start.line}}:${{m.location.start.column}}<pre>${{(m.replacement || '').replace(/</g,'&lt;')}}</pre></div>`;
}}
</script>
</body>
</html>"#
    ))
}

async fn upload_dashboard_report(
    report: &MutationTestReport,
    config: &StrykerConfig,
) -> Result<()> {
    let Ok(api_key) = std::env::var("STRYKER_DASHBOARD_API_KEY") else {
        tracing::warn!("Dashboard reporter skipped: STRYKER_DASHBOARD_API_KEY not set");
        return Ok(());
    };
    let project = config
        .dashboard
        .project
        .clone()
        .or_else(|| {
            std::env::var("GITHUB_REPOSITORY")
                .ok()
                .map(|r| format!("github.com/{r}"))
        });
    let version = config
        .dashboard
        .version
        .clone()
        .or_else(|| std::env::var("GITHUB_REF_NAME").ok());

    let (Some(project), Some(version)) = (project, version) else {
        tracing::warn!("Dashboard reporter skipped: missing project or version");
        return Ok(());
    };

    let mut url = format!(
        "{}/{}/{}",
        config.dashboard.base_url.trim_end_matches('/'),
        project,
        version
    );
    if let Some(ref module) = config.dashboard.module {
        url.push_str(&format!("?module={module}"));
    }

    let client = reqwest::Client::new();
    let body = if config.dashboard.report_type == "mutationScore" {
        let all_statuses: Vec<&MutantStatus> = report
            .files
            .values()
            .flat_map(|f| f.mutants.iter().map(|m| &m.status))
            .collect();
        let metrics = Metrics::from_statuses(all_statuses);
        serde_json::json!({ "mutationScore": metrics.mutation_score })
    } else {
        serde_json::to_value(report)?
    };

    let resp = client
        .put(&url)
        .header("X-Api-Key", api_key)
        .json(&body)
        .send()
        .await?;
    if !resp.status().is_success() {
        tracing::warn!("Dashboard upload failed with status {}", resp.status());
    }
    Ok(())
}
