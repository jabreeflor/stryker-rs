use oxc::allocator::Allocator;
use oxc::parser::Parser;
use oxc::span::SourceType;
use std::collections::HashSet;
use stryker_api::MutantStatus;
use stryker_instrumenter::disable_type_checks::disable_type_checks;
use stryker_instrumenter::{FileInput, Instrumenter, InstrumenterOptions};

fn instrument_one(name: &str, code: &str) -> (String, Vec<stryker_api::Mutant>) {
    let inst = Instrumenter::new(InstrumenterOptions::default());
    let res = inst
        .instrument(&[FileInput {
            name: name.to_string(),
            content: code.to_string(),
            mutate_ranges: None,
        }])
        .expect("instrument should succeed");
    let out_code = res.files[0].content.clone();

    // Verify the instrumented output parses cleanly as valid JS/TS!
    if name.ends_with(".js") || name.ends_with(".ts") || name.ends_with(".tsx") {
        let alloc = Allocator::default();
        let st = if name.ends_with(".tsx") {
            SourceType::tsx()
        } else if name.ends_with(".ts") {
            SourceType::ts()
        } else {
            SourceType::mjs()
        };
        let parsed = Parser::new(&alloc, &out_code, st).parse();
        assert!(
            parsed.diagnostics.is_empty(),
            "Instrumented code failed to parse for {name}:\n{out_code}\nErrors: {:?}",
            parsed.diagnostics
        );
    }

    (out_code, res.mutants)
}

#[test]
fn tests_all_18_mutators_and_valid_output() {
    let code = r#"
export function kitchenSink(a, b, arr, obj, str) {
  const sum = a + b;
  const prod = a * b;
  const bits = a & b;
  const emptyArr = [];
  const fullArr = [1, 2];
  const fn1 = (x) => x + 1;
  const flag = !true;
  if (a < b && b !== 0) {
    let c = a;
    c += 1;
    c++;
    const neg = -c;
    const inv = ~c;
    const trimmed = str.trim();
    const starts = str.startsWith("hi");
    const opt = obj?.nested?.value;
    const re = /^\d+[a-z]+$/i;
    const d = { x: 1 };
    const t = `hello ${a}`;
    doSideEffect(sum, prod, bits, emptyArr, fullArr, fn1, flag, neg, inv, trimmed, starts, opt, re, d, t);
  }
  while (a > 0) {
    a--;
  }
  switch (a) {
    case 1:
      return 10;
    default:
      return 0;
  }
}
"#;
    let (out, mutants) = instrument_one("kitchen.js", code);
    assert!(out.contains("function stryNS_9fa48()"));
    assert!(out.contains("stryMutAct_9fa48("));
    assert!(out.contains("stryCov_9fa48("));

    let names: HashSet<&str> = mutants.iter().map(|m| m.mutator_name.as_str()).collect();
    for expected in [
        "ArithmeticOperator",
        "ArrayDeclaration",
        "ArrowFunction",
        "BitwiseOperator",
        "BlockStatement",
        "BooleanLiteral",
        "ConditionalExpression",
        "EqualityOperator",
        "LogicalOperator",
        "MethodExpression",
        "ObjectLiteral",
        "StringLiteral",
        "UnaryOperator",
        "UpdateOperator",
        "Regex",
        "OptionalChaining",
        "AssignmentOperator",
    ] {
        assert!(
            names.contains(expected),
            "Missing mutator {expected}; found: {names:?}"
        );
    }
}

#[test]
fn tests_call_expression_filter_only_keeps_isolated_calls() {
    // Isolated call with no inner mutants -> CallExpression mutant kept
    let (_, m1) = instrument_one("a.js", "foo();\n");
    assert!(m1.iter().any(|m| m.mutator_name == "CallExpression"));

    // Call with inner mutant (`foo(1 + 2);`) -> CallExpression mutant filtered out!
    let (_, m2) = instrument_one("b.js", "foo(1 + 2);\n");
    assert!(!m2.iter().any(|m| m.mutator_name == "CallExpression"));
}

#[test]
fn tests_stryker_disable_and_restore_directives() {
    let code = r#"
// Stryker disable next-line ArithmeticOperator: intentional
const x = 1 + 2;
const y = 3 + 4;
// Stryker disable all: skip block
const z = true;
// Stryker restore all
const w = false;
"#;
    let (_, mutants) = instrument_one("dir.js", code);
    let x_m = mutants
        .iter()
        .find(|m| m.location.start.line == 2 && m.mutator_name == "ArithmeticOperator")
        .expect("x mutant");
    assert_eq!(x_m.status, Some(MutantStatus::Ignored));
    assert_eq!(x_m.status_reason.as_deref(), Some("intentional"));

    let y_m = mutants
        .iter()
        .find(|m| m.location.start.line == 3 && m.mutator_name == "ArithmeticOperator")
        .expect("y mutant");
    assert_eq!(y_m.status, None);

    let z_m = mutants
        .iter()
        .find(|m| m.location.start.line == 5 && m.mutator_name == "BooleanLiteral")
        .expect("z mutant");
    assert_eq!(z_m.status, Some(MutantStatus::Ignored));

    let w_m = mutants
        .iter()
        .find(|m| m.location.start.line == 7 && m.mutator_name == "BooleanLiteral")
        .expect("w mutant");
    assert_eq!(w_m.status, None);
}

#[test]
fn tests_typescript_types_skipped_and_disable_type_checks() {
    let ts_code = r#"
/** @jest-environment node */
// @ts-expect-error testing
interface Foo { x: number; }
type Bar = "hello" | "world";
export function add(a: number, b: number): number {
  return (a + b) as number;
}
"#;
    let (out, mutants) = instrument_one("math.ts", ts_code);
    // `TSAsExpression` and `interface`/`type` should not produce StringLiteral mutants for "hello"/"world"
    assert!(!mutants.iter().any(|m| m.mutator_name == "StringLiteral"));
    assert!(out.contains("stryNS_9fa48"));

    let dtc = disable_type_checks("math.ts", ts_code);
    assert!(dtc.contains("// @ts-nocheck"));
    assert!(!dtc.contains("@ts-expect-error"));
    assert!(dtc.starts_with("\n/** @jest-environment node */\n// @ts-nocheck\n"));
}

#[test]
fn tests_html_vue_and_svelte_embedded_scripts() {
    let vue = r#"<template><div>hi</div></template>
<script lang="ts">
export const add = (a: number, b: number) => a + b;
</script>"#;
    let (out, mutants) = instrument_one("App.vue", vue);
    assert!(out.contains("<template><div>hi</div></template>"));
    assert!(out.contains("stryNS_9fa48"));
    assert!(mutants.iter().any(|m| m.mutator_name == "ArithmeticOperator"));

    let svelte = r#"<script>
let count = 1 + 2;
</script>
<p>{count > 0}</p>"#;
    let (s_out, s_mutants) = instrument_one("Counter.svelte", svelte);
    assert!(s_out.contains("<script context=\"module\">"));
    assert!(s_mutants.iter().any(|m| m.mutator_name == "ArithmeticOperator"));
    assert!(s_mutants.iter().any(|m| m.mutator_name == "EqualityOperator"));
}
