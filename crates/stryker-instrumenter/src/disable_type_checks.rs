use crate::embedded::{extract_html_scripts, extract_svelte_scripts, splice_embedded_scripts};
use regex::Regex;
use std::sync::OnceLock;

fn ts_directive_fast_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"@(ts-[a-z-]+)").unwrap())
}

fn ts_comment_directive_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Matches `// ... @ts-expect-error` or `/* ... @ts-ignore ... */`
    RE.get_or_init(|| Regex::new(r"(?m)(//|/\*)([ \t]*)@(ts-[a-z-]+)").unwrap())
}

/// Exact port of `prefixWithNoCheck` from `disable-type-checks.ts`:
/// inserts `// @ts-nocheck\n` after shebang or leading block comment.
pub fn prefix_with_nocheck(code: &str) -> String {
    if code.starts_with('#') {
        if let Some(nl) = code.find('\n') {
            return format!("{}\n// @ts-nocheck\n{}", &code[..nl], &code[nl + 1..]);
        }
        return code.to_string();
    }

    // Preserve leading block comment (e.g. `/** @jest-environment jsdom */`)
    let trimmed = code.trim_start();
    if trimmed.starts_with("/*") {
        let leading_ws = code.len() - trimmed.len();
        if let Some(end_rel) = trimmed.find("*/") {
            let split_at = leading_ws + end_rel + 2;
            return format!(
                "{}\n// @ts-nocheck\n{}",
                &code[..split_at],
                &code[split_at..]
            );
        }
    }

    format!("// @ts-nocheck\n{code}")
}

/// Removes `@ts-[a-z-]+` directives inside JS/TS comments while preserving the rest of the comment.
pub fn remove_ts_directives(code: &str) -> String {
    if !ts_directive_fast_re().is_match(code) {
        return code.to_string();
    }
    ts_comment_directive_re()
        .replace_all(code, "$1$2")
        .into_owned()
}

/// Disable TypeScript type checking in JS/TS/JSX/TSX/HTML/Vue/Svelte files.
pub fn disable_type_checks(file_name: &str, content: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
        || lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
    {
        let cleaned = remove_ts_directives(content);
        return prefix_with_nocheck(&cleaned);
    }

    if lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".vue") {
        let scripts = extract_html_scripts(content);
        if scripts.is_empty() {
            return content.to_string();
        }
        let replacements: Vec<(usize, usize, String)> = scripts
            .into_iter()
            .map(|s| {
                let body = &content[s.start..s.end];
                let patched = format!("\n{}\n", prefix_with_nocheck(&remove_ts_directives(body)));
                (s.start, s.end, patched)
            })
            .collect();
        return splice_embedded_scripts(content, &replacements);
    }

    if lower.ends_with(".svelte") {
        let scripts = extract_svelte_scripts(content);
        let replacements: Vec<(usize, usize, String)> = scripts
            .into_iter()
            .filter(|s| !s.is_expression)
            .map(|s| {
                let body = &content[s.start..s.end];
                let patched = format!("\n{}\n", prefix_with_nocheck(&remove_ts_directives(body)));
                (s.start, s.end, patched)
            })
            .collect();
        if replacements.is_empty() {
            return content.to_string();
        }
        return splice_embedded_scripts(content, &replacements);
    }

    content.to_string()
}
