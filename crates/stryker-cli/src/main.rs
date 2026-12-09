use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;
use stryker_core::{StrykerEngine, StrykerServer};
use stryker_instrumenter::{FileInput, Instrumenter, InstrumenterOptions};

#[derive(Parser)]
#[command(
    name = "stryker-rs",
    version,
    about = "StrykerJS ported to Rust — high-speed mutation testing for JavaScript & TypeScript"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run mutation testing on the current project
    Run(RunArgs),
    /// Initialize a stryker.config.json file for the current project
    Init,
    /// Start the Mutation Server Protocol JSON-RPC 2.0 server
    Serve(ServeArgs),
    /// Directly instrument JS/TS/HTML/Vue/Svelte files and print mutant summary/timing
    Instrument(InstrumentArgs),
}

#[derive(Args, Debug, Clone)]
struct RunArgs {
    /// Optional path to a stryker config file
    config_file: Option<PathBuf>,

    /// Comma-separated glob patterns of files to mutate
    #[arg(short = 'm', long = "mutate", value_delimiter = ',')]
    mutate: Option<Vec<String>>,

    /// Comma-separated glob patterns of test files
    #[arg(short = 't', long = "testFiles", value_delimiter = ',')]
    test_files: Option<Vec<String>>,

    /// Comma-separated patterns to ignore
    #[arg(long = "ignorePatterns", value_delimiter = ',')]
    ignore_patterns: Option<Vec<String>>,

    /// Test runner to use (command, vitest, jest, mocha)
    #[arg(long = "testRunner")]
    test_runner: Option<String>,

    /// Command to execute when using the command test runner
    #[arg(long = "commandRunner.command")]
    command_runner_command: Option<String>,

    /// Build command to run in the sandbox before tests
    #[arg(short = 'b', long = "buildCommand")]
    build_command: Option<String>,

    /// Coverage analysis mode (perTest, all, off)
    #[arg(long = "coverageAnalysis")]
    coverage_analysis: Option<String>,

    /// Comma-separated checkers (e.g. typescript)
    #[arg(long = "checkers", value_delimiter = ',')]
    checkers: Option<Vec<String>>,

    /// Comma-separated reporters (clear-text, progress, progress-append-only, dots, json, html, dashboard, event-recorder)
    #[arg(long = "reporters", value_delimiter = ',')]
    reporters: Option<Vec<String>>,

    /// Number of concurrent workers or percentage (e.g. 4 or 50%)
    #[arg(short = 'c', long = "concurrency")]
    concurrency: Option<String>,

    /// Timeout in milliseconds added to each mutant run
    #[arg(long = "timeoutMS")]
    timeout_ms: Option<u64>,

    /// Timeout factor multiplied by net test time
    #[arg(long = "timeoutFactor")]
    timeout_factor: Option<f64>,

    /// Dry run timeout in minutes
    #[arg(long = "dryRunTimeoutMinutes")]
    dry_run_timeout_minutes: Option<f64>,

    /// Only execute the initial dry run
    #[arg(long = "dryRunOnly")]
    dry_run_only: bool,

    /// Ignore static mutants
    #[arg(long = "ignoreStatic")]
    ignore_static: bool,

    /// Do not bail on the first failing test
    #[arg(long = "disableBail")]
    disable_bail: bool,

    /// Allow running with zero tests
    #[arg(long = "allowEmpty")]
    allow_empty: bool,

    /// Enable incremental mode
    #[arg(long = "incremental")]
    incremental: bool,

    /// Incremental report file path
    #[arg(long = "incrementalFile")]
    incremental_file: Option<String>,

    /// Force re-testing all mutants in incremental mode
    #[arg(long = "force")]
    force: bool,

    /// Mutate files in place (with backup/restore) instead of a sandbox
    #[arg(long = "inPlace")]
    in_place: bool,

    /// Temporary directory name
    #[arg(long = "tempDirName")]
    temp_dir_name: Option<String>,

    /// Print JSON phase timings summary to stderr
    #[arg(long = "timings")]
    timings: bool,
}

#[derive(Args, Debug)]
struct ServeArgs {
    /// Transport: `stdio` or `socket`
    transport: String,

    /// TCP port (0 = ephemeral)
    #[arg(long, default_value_t = 0)]
    port: u16,

    /// TCP host address
    #[arg(long, default_value = "127.0.0.1")]
    address: String,
}

#[derive(Args, Debug)]
struct InstrumentArgs {
    /// Files to instrument
    files: Vec<PathBuf>,

    /// Emit instrumented code to stdout (single file)
    #[arg(long)]
    print_code: bool,

    /// Print JSON stats
    #[arg(long)]
    json: bool,
}

impl RunArgs {
    fn to_override_value(&self) -> Value {
        let mut map = Map::new();
        if let Some(ref v) = self.mutate {
            map.insert("mutate".into(), json!(v));
        }
        if let Some(ref v) = self.test_files {
            map.insert("testFiles".into(), json!(v));
        }
        if let Some(ref v) = self.ignore_patterns {
            map.insert("ignorePatterns".into(), json!(v));
        }
        if let Some(ref v) = self.test_runner {
            map.insert("testRunner".into(), json!(v));
        }
        if let Some(ref v) = self.command_runner_command {
            map.insert("commandRunner".into(), json!({ "command": v }));
        }
        if let Some(ref v) = self.build_command {
            map.insert("buildCommand".into(), json!(v));
        }
        if let Some(ref v) = self.coverage_analysis {
            map.insert("coverageAnalysis".into(), json!(v));
        }
        if let Some(ref v) = self.checkers {
            map.insert("checkers".into(), json!(v));
        }
        if let Some(ref v) = self.reporters {
            map.insert("reporters".into(), json!(v));
        }
        if let Some(ref v) = self.concurrency {
            if let Ok(n) = v.parse::<usize>() {
                map.insert("concurrency".into(), json!(n));
            } else {
                map.insert("concurrency".into(), json!(v));
            }
        }
        if let Some(v) = self.timeout_ms {
            map.insert("timeoutMS".into(), json!(v));
        }
        if let Some(v) = self.timeout_factor {
            map.insert("timeoutFactor".into(), json!(v));
        }
        if let Some(v) = self.dry_run_timeout_minutes {
            map.insert("dryRunTimeoutMinutes".into(), json!(v));
        }
        if self.dry_run_only {
            map.insert("dryRunOnly".into(), json!(true));
        }
        if self.ignore_static {
            map.insert("ignoreStatic".into(), json!(true));
        }
        if self.disable_bail {
            map.insert("disableBail".into(), json!(true));
        }
        if self.allow_empty {
            map.insert("allowEmpty".into(), json!(true));
        }
        if self.incremental {
            map.insert("incremental".into(), json!(true));
        }
        if let Some(ref v) = self.incremental_file {
            map.insert("incrementalFile".into(), json!(v));
        }
        if self.force {
            map.insert("force".into(), json!(true));
        }
        if self.in_place {
            map.insert("inPlace".into(), json!(true));
        }
        if let Some(ref v) = self.temp_dir_name {
            map.insert("tempDirName".into(), json!(v));
        }
        Value::Object(map)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let cwd = std::env::current_dir()?;

    match cli.command {
        Commands::Run(args) => {
            let overrides = args.to_override_value();
            let engine = StrykerEngine::from_dir(
                cwd,
                args.config_file.as_deref(),
                Some(overrides),
            )?;
            let out = engine.run().await?;
            if args.timings {
                eprintln!(
                    "{}",
                    json!({
                        "prepareMs": out.timings.prepare_ms,
                        "instrumentMs": out.timings.instrument_ms,
                        "sandboxMs": out.timings.sandbox_ms,
                        "dryRunMs": out.timings.dry_run_ms,
                        "mutationTestMs": out.timings.mutation_test_ms,
                        "totalMs": out.timings.total_ms,
                        "mutants": out.metrics.total_mutants,
                        "killed": out.metrics.killed,
                        "survived": out.metrics.survived,
                        "timeout": out.metrics.timeout,
                        "noCoverage": out.metrics.no_coverage,
                        "mutationScore": if out.metrics.mutation_score.is_nan() { Value::Null } else { json!(out.metrics.mutation_score) }
                    })
                );
            }
            if out.exit_code != 0 {
                std::process::exit(out.exit_code);
            }
        }
        Commands::Init => {
            run_init(&cwd)?;
        }
        Commands::Serve(args) => {
            let engine = StrykerEngine::from_dir(cwd.clone(), None, None)?;
            let server = StrykerServer::new(cwd, engine.config().clone());
            match args.transport.as_str() {
                "stdio" => server.serve_stdio().await?,
                "socket" => server.serve_socket(&args.address, args.port).await?,
                other => anyhow::bail!("Unsupported transport `{other}` (use `stdio` or `socket`)"),
            }
        }
        Commands::Instrument(args) => {
            let start = Instant::now();
            let mut inputs = Vec::with_capacity(args.files.len());
            for path in &args.files {
                let content = std::fs::read_to_string(path)
                    .with_context(|| format!("Failed to read {}", path.display()))?;
                inputs.push(FileInput {
                    name: path.to_string_lossy().into_owned(),
                    content,
                    mutate_ranges: None,
                });
            }
            let read_ms = start.elapsed().as_secs_f64() * 1000.0;

            let inst_start = Instant::now();
            let inst = Instrumenter::new(InstrumenterOptions {
                excluded_mutations: HashSet::new(),
                ignorers: vec![],
                global_namespace: None,
                no_header: false,
            });
            let res = inst.instrument(&inputs)?;
            let inst_ms = inst_start.elapsed().as_secs_f64() * 1000.0;

            if args.print_code {
                for f in &res.files {
                    println!("{}", f.content);
                }
            } else if args.json {
                println!(
                    "{}",
                    json!({
                        "files": res.files.len(),
                        "mutants": res.mutants.len(),
                        "readMs": read_ms,
                        "instrumentMs": inst_ms,
                        "totalMs": start.elapsed().as_secs_f64() * 1000.0
                    })
                );
            } else {
                println!(
                    "Instrumented {} file(s) -> {} mutants in {:.2}ms (read: {:.2}ms)",
                    res.files.len(),
                    res.mutants.len(),
                    inst_ms,
                    read_ms
                );
            }
        }
    }

    Ok(())
}

fn run_init(cwd: &PathBuf) -> Result<()> {
    let pkg_path = cwd.join("package.json");
    let mut runner = "command";
    if let Ok(raw) = std::fs::read_to_string(&pkg_path) {
        if raw.contains("\"vitest\"") {
            runner = "vitest";
        } else if raw.contains("\"jest\"") {
            runner = "jest";
        } else if raw.contains("\"mocha\"") {
            runner = "mocha";
        }
    }

    let cfg = json!({
        "$schema": "./node_modules/@stryker-mutator/core/schema/stryker-schema.json",
        "testRunner": runner,
        "coverageAnalysis": if runner == "command" { "off" } else { "perTest" },
        "reporters": ["clear-text", "progress", "html"]
    });
    let dest = cwd.join("stryker.config.json");
    std::fs::write(&dest, serde_json::to_string_pretty(&cfg)? + "\n")?;
    println!("Created {} (detected testRunner: {runner})", dest.display());
    Ok(())
}
