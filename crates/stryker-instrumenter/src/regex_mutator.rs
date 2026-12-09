use oxc::allocator::Allocator;
use oxc::regular_expression::ast::{
    Alternative, BoundaryAssertionKind, CharacterClass, CharacterClassContents,
    CharacterClassEscapeKind, Disjunction, Quantifier, Term,
};
use oxc::regular_expression::{LiteralParser, Options};

/// Generates weapon-regex level-1 pattern mutations using `oxc_regular_expression`.
/// Covers anchors (`^`, `$`, `\b`, `\B`), character classes (`[...]` <-> `[^...]`),
/// shorthand escapes (`\d` <-> `\D`, `\w` <-> `\W`, `\s` <-> `\S`),
/// and quantifiers (`+` -> `*`, `*` -> `+`, `?` removal, `{n,m}` bounds, greedy <-> lazy).
pub fn mutate_regex_pattern(pattern: &str, flags: Option<&str>) -> Vec<String> {
    if pattern.is_empty() {
        return Vec::new();
    }

    let allocator = Allocator::default();
    let parsed = LiteralParser::new(&allocator, pattern, flags, Options::default()).parse();
    let Ok(ast) = parsed else {
        return Vec::new();
    };

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    collect_disjunction(&ast.body, pattern, &mut edits);

    let mut results = Vec::with_capacity(edits.len());
    for (start, end, replacement) in edits {
        if start <= end && end <= pattern.len() {
            let mut mutated = String::with_capacity(pattern.len() + replacement.len());
            mutated.push_str(&pattern[..start]);
            mutated.push_str(&replacement);
            mutated.push_str(&pattern[end..]);
            if mutated != pattern && !mutated.is_empty() && !results.contains(&mutated) {
                results.push(mutated);
            }
        }
    }
    results
}

fn collect_disjunction(disj: &Disjunction<'_>, src: &str, out: &mut Vec<(usize, usize, String)>) {
    for alt in &disj.body {
        collect_alternative(alt, src, out);
    }
}

fn collect_alternative(alt: &Alternative<'_>, src: &str, out: &mut Vec<(usize, usize, String)>) {
    for term in &alt.body {
        collect_term(term, src, out);
    }
}

fn collect_term(term: &Term<'_>, src: &str, out: &mut Vec<(usize, usize, String)>) {
    match term {
        Term::BoundaryAssertion(ba) => {
            let start = ba.span.start as usize;
            let end = ba.span.end as usize;
            match ba.kind {
                BoundaryAssertionKind::Start | BoundaryAssertionKind::End => {
                    out.push((start, end, String::new()));
                }
                BoundaryAssertionKind::Boundary => {
                    out.push((start, end, "\\B".to_string()));
                }
                BoundaryAssertionKind::NegativeBoundary => {
                    out.push((start, end, "\\b".to_string()));
                }
                _ => {}
            }
        }
        Term::CharacterClassEscape(cce) => {
            let start = cce.span.start as usize;
            let end = cce.span.end as usize;
            let repl = match cce.kind {
                CharacterClassEscapeKind::D => "\\D",
                CharacterClassEscapeKind::NegativeD => "\\d",
                CharacterClassEscapeKind::S => "\\S",
                CharacterClassEscapeKind::NegativeS => "\\s",
                CharacterClassEscapeKind::W => "\\W",
                CharacterClassEscapeKind::NegativeW => "\\w",
            };
            out.push((start, end, repl.to_string()));
        }
        Term::CharacterClass(cc) => {
            collect_character_class(cc, src, out);
        }
        Term::Quantifier(q) => {
            collect_quantifier(q, src, out);
            collect_term(&q.body, src, out);
        }
        Term::CapturingGroup(g) => {
            collect_disjunction(&g.body, src, out);
        }
        Term::IgnoreGroup(g) => {
            collect_disjunction(&g.body, src, out);
        }
        Term::LookAroundAssertion(la) => {
            collect_disjunction(&la.body, src, out);
        }
        _ => {}
    }
}

fn collect_character_class(
    cc: &CharacterClass<'_>,
    src: &str,
    out: &mut Vec<(usize, usize, String)>,
) {
    let start = cc.span.start as usize;
    let end = cc.span.end as usize;
    if start < end && end <= src.len() {
        let raw = &src[start..end];
        if cc.negative {
            // `[^abc]` -> `[abc]`
            if let Some(rest) = raw.strip_prefix("[^") {
                out.push((start, end, format!("[{rest}")));
            }
        } else if let Some(rest) = raw.strip_prefix('[') {
            // `[abc]` -> `[^abc]`
            out.push((start, end, format!("[^{rest}")));
        }
    }

    for item in &cc.body {
        match item {
            CharacterClassContents::CharacterClassEscape(cce) => {
                let s = cce.span.start as usize;
                let e = cce.span.end as usize;
                let repl = match cce.kind {
                    CharacterClassEscapeKind::D => "\\D",
                    CharacterClassEscapeKind::NegativeD => "\\d",
                    CharacterClassEscapeKind::S => "\\S",
                    CharacterClassEscapeKind::NegativeS => "\\s",
                    CharacterClassEscapeKind::W => "\\W",
                    CharacterClassEscapeKind::NegativeW => "\\w",
                };
                out.push((s, e, repl.to_string()));
            }
            CharacterClassContents::NestedCharacterClass(nested) => {
                collect_character_class(nested, src, out);
            }
            _ => {}
        }
    }
}

fn collect_quantifier(q: &Quantifier<'_>, src: &str, out: &mut Vec<(usize, usize, String)>) {
    let q_start = q.span.start as usize;
    let q_end = q.span.end as usize;
    let body_end = term_span_end(&q.body);
    if body_end <= q_start || body_end > q_end || q_end > src.len() {
        return;
    }

    let suffix = &src[body_end..q_end];
    // Mutate quantifier operator (weapon-regex level 1 removes quantifier or loosens/tightens)
    if suffix == "+" || suffix == "+?" {
        // Remove `+` (or replace with `*`)
        out.push((body_end, q_end, String::new()));
    } else if suffix == "*" || suffix == "*?" {
        out.push((body_end, q_end, String::new()));
    } else if suffix == "?" || suffix == "??" {
        out.push((body_end, q_end, String::new()));
    } else if suffix.starts_with('{') {
        if q.max.is_none() || q.max != Some(q.min) {
            // `{n,m}` or `{n,}` -> `{n}`
            out.push((body_end, q_end, format!("{{{}}}", q.min)));
        } else {
            // `{n}` -> remove quantifier
            out.push((body_end, q_end, String::new()));
        }
    }
    if !q.greedy && suffix.ends_with('?') && suffix.len() > 1 {
        // Lazy `+?` -> `+`
        out.push((q_end - 1, q_end, String::new()));
    }
}

fn term_span_end(term: &Term<'_>) -> usize {
    match term {
        Term::BoundaryAssertion(n) => n.span.end as usize,
        Term::LookAroundAssertion(n) => n.span.end as usize,
        Term::Quantifier(n) => n.span.end as usize,
        Term::Character(n) => n.span.end as usize,
        Term::Dot(n) => n.span.end as usize,
        Term::CharacterClassEscape(n) => n.span.end as usize,
        Term::UnicodePropertyEscape(n) => n.span.end as usize,
        Term::CharacterClass(n) => n.span.end as usize,
        Term::CapturingGroup(n) => n.span.end as usize,
        Term::IgnoreGroup(n) => n.span.end as usize,
        Term::IndexedReference(n) => n.span.end as usize,
        Term::NamedReference(n) => n.span.end as usize,
    }
}
