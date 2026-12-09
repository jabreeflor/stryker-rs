use crate::line_index::LineIndex;
use regex::Regex;
use std::sync::OnceLock;
use stryker_api::Position;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptFormat {
    Js,
    Ts,
    Tsx,
}

#[derive(Debug, Clone)]
pub struct EmbeddedScript {
    /// Byte span `[start, end)` of the script content inside the host document.
    pub start: usize,
    pub end: usize,
    pub format: ScriptFormat,
    /// 0-based position of `start` inside the host document.
    pub offset: Position,
    /// True for Svelte template `{expr}` slices.
    pub is_expression: bool,
    /// True for Svelte `<script context="module">` or `<script module>`.
    pub is_module_script: bool,
}

fn script_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<script(\s[^>]*)?>(.*?)</script>").expect("valid script tag regex")
    })
}

fn attr_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\b([a-zA-Z_-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#)
            .expect("valid attr regex")
    })
}

fn detect_script_format_from_attrs(attrs: &str) -> Option<(ScriptFormat, bool, bool)> {
    let mut has_src = false;
    let mut type_val: Option<String> = None;
    let mut lang_val: Option<String> = None;
    let mut is_module = false;

    for cap in attr_regex().captures_iter(attrs) {
        let name = cap.get(1).map(|m| m.as_str()).unwrap_or("").to_ascii_lowercase();
        let val = cap
            .get(2)
            .or_else(|| cap.get(3))
            .or_else(|| cap.get(4))
            .map(|m| m.as_str().to_ascii_lowercase());
        match name.as_str() {
            "src" => has_src = true,
            "type" => type_val = val,
            "lang" => lang_val = val,
            "context" => {
                if val.as_deref() == Some("module") {
                    is_module = true;
                }
            }
            "module" => is_module = true,
            _ => {}
        }
    }

    if has_src {
        return None;
    }

    let raw = type_val.or(lang_val);
    let format = match raw.as_deref() {
        None => ScriptFormat::Js,
        Some("tsx") | Some("text/tsx") => ScriptFormat::Tsx,
        Some("ts") | Some("text/typescript") | Some("typescript") => ScriptFormat::Ts,
        Some("js") | Some("text/javascript") | Some("javascript") | Some("module") => {
            ScriptFormat::Js
        }
        _ => return None,
    };

    Some((format, is_module, true))
}

/// Extract `<script>` blocks from `.html`, `.htm`, and `.vue` files.
pub fn extract_html_scripts(source: &str) -> Vec<EmbeddedScript> {
    let line_index = LineIndex::new(source);
    let mut scripts = Vec::new();

    for cap in script_tag_regex().captures_iter(source) {
        let attrs = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let Some((format, is_module, _)) = detect_script_format_from_attrs(attrs) else {
            continue;
        };
        let Some(body) = cap.get(2) else {
            continue;
        };
        let start = body.start();
        let end = body.end();
        let offset = line_index.position(source, start);
        scripts.push(EmbeddedScript {
            start,
            end,
            format,
            offset,
            is_expression: false,
            is_module_script: is_module,
        });
    }

    scripts
}

/// Extract `<script>` blocks and basic template `{expression}` blocks from `.svelte` files.
pub fn extract_svelte_scripts(source: &str) -> Vec<EmbeddedScript> {
    let mut scripts = extract_html_scripts(source);
    // Also detect whether any script uses TypeScript for template expressions
    let has_ts = scripts.iter().any(|s| s.format != ScriptFormat::Js);
    let expr_format = if has_ts {
        ScriptFormat::Ts
    } else {
        ScriptFormat::Js
    };

    // Collect excluded ranges (<script>...</script> and <style>...</style>)
    let style_re = Regex::new(r"(?is)<style(?:\s[^>]*)?>.*?</style>").unwrap();
    let mut excluded: Vec<(usize, usize)> = Vec::new();
    for m in script_tag_regex().find_iter(source) {
        excluded.push((m.start(), m.end()));
    }
    for m in style_re.find_iter(source) {
        excluded.push((m.start(), m.end()));
    }

    let line_index = LineIndex::new(source);
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if excluded.iter().any(|&(s, e)| i >= s && i < e) {
            i += 1;
            continue;
        }
        if bytes[i] == b'{' {
            // Find matching closing brace (respecting nested braces and strings)
            let mut depth = 1usize;
            let mut j = i + 1;
            let mut in_str: Option<u8> = None;
            while j < bytes.len() && depth > 0 {
                let b = bytes[j];
                if let Some(q) = in_str {
                    if b == b'\\' {
                        j += 2;
                        continue;
                    }
                    if b == q {
                        in_str = None;
                    }
                } else {
                    match b {
                        b'\'' | b'"' | b'`' => in_str = Some(b),
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                }
                j += 1;
            }
            if depth == 0 {
                let inner_start = i + 1;
                let inner_end = j - 1;
                let inner = source[inner_start..inner_end].trim();
                // Extract expression for simple mustache `{expr}` or `{#if expr}`
                if !inner.is_empty()
                    && !inner.starts_with('/')
                    && !inner.starts_with(":else")
                    && !inner.starts_with("@html")
                    && !inner.starts_with("#each")
                    && !inner.starts_with("#await")
                {
                    let (expr_start, expr_end) = if let Some(rest) = inner.strip_prefix("#if ") {
                        let delta = source[inner_start..inner_end]
                            .find(rest)
                            .unwrap_or(0);
                        (inner_start + delta, inner_start + delta + rest.len())
                    } else if let Some(rest) = inner.strip_prefix(":else if ") {
                        let delta = source[inner_start..inner_end]
                            .find(rest)
                            .unwrap_or(0);
                        (inner_start + delta, inner_start + delta + rest.len())
                    } else if !inner.starts_with('#')
                        && !inner.starts_with(':')
                        && !inner.starts_with('@')
                    {
                        (inner_start, inner_end)
                    } else {
                        i = j;
                        continue;
                    };
                    if expr_end > expr_start {
                        scripts.push(EmbeddedScript {
                            start: expr_start,
                            end: expr_end,
                            format: expr_format,
                            offset: line_index.position(source, expr_start),
                            is_expression: true,
                            is_module_script: false,
                        });
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }

    scripts.sort_by_key(|s| s.start);
    scripts
}

/// Splice rewritten script bodies back into an HTML/Vue/Svelte document.
pub fn splice_embedded_scripts(source: &str, replacements: &[(usize, usize, String)]) -> String {
    let mut sorted = replacements.to_vec();
    sorted.sort_by_key(|r| r.0);

    let mut out = String::with_capacity(source.len() + 256);
    let mut cursor = 0usize;
    for (start, end, repl) in sorted {
        if start >= cursor && end <= source.len() {
            out.push_str(&source[cursor..start]);
            out.push_str(&repl);
            cursor = end;
        }
    }
    out.push_str(&source[cursor..]);
    out
}
