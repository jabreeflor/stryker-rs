use std::collections::{BTreeMap, HashMap, HashSet};
use stryker_api::{
    FileResult, Location, Metrics, Mutant, MutantCoverage, MutantStatus, MutationTestReport,
    Position, RunTiming, SchemaMutantResult, StrykerConfig, TestResult, TestStatus, Thresholds,
};
use stryker_core::coverage::TestCoverage;
use stryker_core::incremental::IncrementalDiffer;
use stryker_core::planner::{MutantPlan, MutantTestPlanner};

fn dummy_mutant(id: &str, line: usize, replacement: &str) -> Mutant {
    Mutant {
        id: id.to_string(),
        file_name: "src/math.js".to_string(),
        mutator_name: "ArithmeticOperator".to_string(),
        replacement: replacement.to_string(),
        location: Location {
            start: Position { line, column: 9 },
            end: Position { line, column: 14 },
        },
        status: None,
        status_reason: None,
        byte_range: (0, 5),
    }
}

#[test]
fn tests_metrics_calculation() {
    let statuses = [
        MutantStatus::Killed,
        MutantStatus::Killed,
        MutantStatus::Timeout,
        MutantStatus::Survived,
        MutantStatus::NoCoverage,
        MutantStatus::CompileError,
        MutantStatus::Ignored,
    ];
    let m = Metrics::from_statuses(&statuses);
    assert_eq!(m.total_detected, 3);
    assert_eq!(m.total_undetected, 2);
    assert_eq!(m.total_covered, 4);
    assert_eq!(m.total_valid, 5);
    assert_eq!(m.total_invalid, 1);
    assert_eq!(m.total_mutants, 7);
    assert!((m.mutation_score - 60.0).abs() < 1e-6);
    assert!((m.mutation_score_based_on_covered_code - 75.0).abs() < 1e-6);
}

#[test]
fn tests_planner_per_test_static_and_nocov() {
    let mut cfg = StrykerConfig::default();
    cfg.ignore_static = true;
    cfg.timeout_ms = 5000;
    cfg.timeout_factor = 1.5;

    let tests = vec![TestResult {
        id: "t1".into(),
        name: "adds numbers".into(),
        status: TestStatus::Success,
        time_spent_ms: 100,
        file_name: Some("test/math.test.js".into()),
        start_position: None,
        failure_message: None,
    }];
    let mut cov = MutantCoverage::default();
    cov.per_test
        .entry("t1".into())
        .or_default()
        .insert("0".into(), 3);
    cov.static_coverage.insert("1".into(), 1);
    // mutant "2" has no coverage at all

    let tc = TestCoverage::from_dry_run(&tests, Some(&cov));
    let planner = MutantTestPlanner::new(&cfg, &tc, RunTiming { net: 100, overhead: 50 }, None);

    let mutants = vec![
        dummy_mutant("0", 1, "a - b"),
        dummy_mutant("1", 2, "a + b"),
        dummy_mutant("2", 3, "a * b"),
    ];
    let plans = planner.make_plans(&mutants, |f| format!("/sb/{f}"), &HashMap::new());
    assert_eq!(plans.len(), 3);

    // Mutant 1 is static + ignoreStatic -> EarlyResult(Ignored)
    let early = plans
        .iter()
        .find(|p| matches!(p, MutantPlan::EarlyResult(r) if r.id == "1"))
        .expect("static mutant ignored");
    assert!(matches!(
        early,
        MutantPlan::EarlyResult(r) if r.status == MutantStatus::Ignored
    ));

    // Mutant 0 is runtime covered by t1 with timeout = 1.5*100 + 5000 + 50 = 5200 and hitLimit = 300
    let run0 = plans
        .iter()
        .find(|p| matches!(p, MutantPlan::Run { mutant, .. } if mutant.id == "0"))
        .expect("mutant 0 run plan");
    if let MutantPlan::Run { run_options, .. } = run0 {
        assert_eq!(run_options.timeout_ms, 5200);
        assert_eq!(run_options.hit_limit, Some(300));
        assert!(!run_options.reload_environment);
        assert_eq!(run_options.test_filter, Some(vec!["t1".to_string()]));
    }
}

#[test]
fn tests_incremental_differ_shifts_lines_and_reuses() {
    let old_src = "export function add(a, b) {\n  return a + b;\n}\n";
    let new_src = "// new header comment\nexport function add(a, b) {\n  return a + b;\n}\n";

    let mut files = BTreeMap::new();
    files.insert(
        "src/math.js".to_string(),
        FileResult {
            language: "javascript".to_string(),
            source: old_src.to_string(),
            mutants: vec![SchemaMutantResult {
                id: "0".to_string(),
                mutator_name: "ArithmeticOperator".to_string(),
                replacement: Some("a - b".to_string()),
                location: Location {
                    start: Position { line: 2, column: 10 }, // 1-based!
                    end: Position { line: 2, column: 15 },
                },
                status: MutantStatus::Killed,
                status_reason: None,
                is_static: Some(false),
                covered_by: None,
                killed_by: None,
                tests_completed: Some(1),
                duration: Some(5),
                description: None,
            }],
        },
    );

    let prev = MutationTestReport {
        schema_version: "1.0".to_string(),
        thresholds: Thresholds::default(),
        files,
        test_files: None,
        project_root: None,
        config: None,
        framework: None,
    };

    // Shifted down by 1 line (0-based line 2 -> schema line 3)
    let curr_mutants = vec![dummy_mutant("0", 2, "a - b")];
    let mut curr_sources = HashMap::new();
    curr_sources.insert("src/math.js".to_string(), new_src.to_string());
    let mut mutated = HashSet::new();
    mutated.insert("src/math.js".to_string());
    let tc = TestCoverage::from_dry_run(&[], None);

    let outcome = IncrementalDiffer::diff(&curr_mutants, &curr_sources, &mutated, &tc, &prev, false);
    assert!(outcome.reused_results.contains_key("0"));
    assert_eq!(outcome.reused_results["0"].status, MutantStatus::Killed);
}
