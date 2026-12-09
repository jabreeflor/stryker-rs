use stryker_api::{
    ACTIVE_MUTANT, ACTIVE_MUTANT_ENV_VARIABLE, CURRENT_TEST_ID, HIT_COUNT, HIT_LIMIT,
    MUTATION_COVERAGE_OBJECT, NAMESPACE,
};

pub const STRY_NS: &str = "stryNS_9fa48";
pub const STRY_COV: &str = "stryCov_9fa48";
pub const STRY_MUT_ACT: &str = "stryMutAct_9fa48";

/// Generates the exact StrykerJS instrumentation runtime header.
pub fn build_header(global_namespace: Option<&str>) -> String {
    let ns = global_namespace.unwrap_or(NAMESPACE);
    format!(
        r#"function {STRY_NS}() {{
  var g = typeof globalThis === 'object' && globalThis && globalThis.Math === Math && globalThis || new Function("return this")();
  var ns = g.{ns} || (g.{ns} = {{}});
  if (ns.{ACTIVE_MUTANT} === undefined && g.process && g.process.env && g.process.env.{ACTIVE_MUTANT_ENV_VARIABLE}) {{
    ns.{ACTIVE_MUTANT} = g.process.env.{ACTIVE_MUTANT_ENV_VARIABLE};
  }}
  function retrieveNS() {{
    return ns;
  }}
  {STRY_NS} = retrieveNS;
  return retrieveNS();
}}
{STRY_NS}();
function {STRY_COV}() {{
  var ns = {STRY_NS}();
  var cov = ns.{MUTATION_COVERAGE_OBJECT} || (ns.{MUTATION_COVERAGE_OBJECT} = {{
    static: {{}},
    perTest: {{}}
  }});
  function cover() {{
    var c = cov.static;
    if (ns.{CURRENT_TEST_ID}) {{
      c = cov.perTest[ns.{CURRENT_TEST_ID}] = cov.perTest[ns.{CURRENT_TEST_ID}] || {{}};
    }}
    var a = arguments;
    for (var i = 0; i < a.length; i++) {{
      c[a[i]] = (c[a[i]] || 0) + 1;
    }}
  }}
  {STRY_COV} = cover;
  cover.apply(null, arguments);
}}
function {STRY_MUT_ACT}(id) {{
  var ns = {STRY_NS}();
  function isActive(id) {{
    if (ns.{ACTIVE_MUTANT} === id) {{
      if (ns.{HIT_COUNT} !== void 0 && ++ns.{HIT_COUNT} > ns.{HIT_LIMIT}) {{
        throw new Error('Stryker: Hit count limit reached (' + ns.{HIT_COUNT} + ')');
      }}
      return true;
    }}
    return false;
  }}
  {STRY_MUT_ACT} = isActive;
  return isActive(id);
}}
"#
    )
}

/// Inserts the runtime header at the top of a JS/TS file, preserving shebangs,
/// `"use strict"` directives, and leading doc comments (like `// @flow` or `/** @jest-env ... */`).
pub fn prepend_header(code: &str, global_namespace: Option<&str>) -> String {
    let header = build_header(global_namespace);
    let mut insert_at = 0usize;

    // Preserve shebang
    if code.starts_with("#!") {
        if let Some(nl) = code.find('\n') {
            insert_at = nl + 1;
        }
    }

    // Preserve leading `'use strict';` / `"use strict";` directive right after shebang/whitespace/comments
    let rest = &code[insert_at..];
    let trimmed = rest.trim_start();
    if trimmed.starts_with("'use strict'") || trimmed.starts_with("\"use strict\"") {
        let offset_in_rest = rest.len() - trimmed.len();
        if let Some(nl) = trimmed.find('\n') {
            insert_at += offset_in_rest + nl + 1;
        } else if let Some(semi) = trimmed.find(';') {
            insert_at += offset_in_rest + semi + 1;
        }
    }

    let mut out = String::with_capacity(code.len() + header.len() + 2);
    out.push_str(&code[..insert_at]);
    if insert_at > 0 && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&header);
    out.push_str(&code[insert_at..]);
    out
}
