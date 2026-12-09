use regex::Regex;
use std::sync::OnceLock;

/// All 18 official StrykerJS mutator names (exact casing).
pub const ALL_MUTATOR_NAMES: &[&str] = &[
    "ArithmeticOperator",
    "ArrayDeclaration",
    "ArrowFunction",
    "BitwiseOperator",
    "BlockStatement",
    "BooleanLiteral",
    "ConditionalExpression",
    "CallExpression",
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
];

fn directive_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s?Stryker (disable|restore)(?: (next-line))? ([a-zA-Z, ]+)(?::(.+)?)?")
            .expect("valid directive regex")
    })
}

#[derive(Debug, Clone)]
struct DirectiveRule {
    /// If `Some(line)`, applies only to that 0-based line; if `None`, applies globally from here down.
    line: Option<usize>,
    /// Lowercased mutator names or `"all"`.
    mutator_names: Vec<String>,
    /// `Some(reason)` for `disable`, `None` for `restore`.
    ignore_reason: Option<String>,
}

/// Exact port of `DirectiveBookkeeper` from `stryker-js/packages/instrumenter/src/transformers/directive-bookkeeper.ts`.
#[derive(Debug, Default)]
pub struct DirectiveBookkeeper {
    rules: Vec<DirectiveRule>,
}

impl DirectiveBookkeeper {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Process a single comment text (without `//` or `/* */`) whose associated target node
    /// starts at `target_line` (0-based).
    pub fn process_comment(&mut self, comment_value: &str, target_line: usize) {
        let Some(caps) = directive_regex().captures(comment_value) else {
            return;
        };
        let action = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let is_next_line = caps.get(2).is_some();
        let raw_mutators = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        let mutator_names: Vec<String> = raw_mutators
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        if mutator_names.is_empty() {
            return;
        }

        let line = if is_next_line {
            Some(target_line)
        } else {
            None
        };

        let ignore_reason = if action == "disable" {
            let reason = caps
                .get(4)
                .map(|m| m.as_str().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("Ignored using a comment");
            Some(reason.to_string())
        } else {
            None
        };

        self.rules.push(DirectiveRule {
            line,
            mutator_names,
            ignore_reason,
        });
    }

    /// Walk rules from newest to oldest, returning the first matching rule's ignore reason.
    pub fn find_ignore_reason(&self, line: usize, mutator_name: &str) -> Option<&str> {
        let lower = mutator_name.to_ascii_lowercase();
        for rule in self.rules.iter().rev() {
            let line_matches = rule.line.is_none() || rule.line == Some(line);
            if line_matches
                && (rule.mutator_names.iter().any(|m| m == "all" || m == &lower))
            {
                return rule.ignore_reason.as_deref();
            }
        }
        None
    }
}

/// Exact port of `IgnorerBookkeeper` (tracks an active AST subtree ignore span).
#[derive(Debug, Default)]
pub struct IgnorerBookkeeper {
    active_end: Option<usize>,
    active_message: Option<String>,
    pub angular_enabled: bool,
}

impl IgnorerBookkeeper {
    pub fn new(ignorers: &[String]) -> Self {
        let angular_enabled = ignorers.iter().any(|i| i.eq_ignore_ascii_case("angular"));
        Self {
            active_end: None,
            active_message: None,
            angular_enabled,
        }
    }

    pub fn enter_span(&mut self, span_end: usize, message: Option<String>) {
        if self.active_message.is_none() {
            if let Some(msg) = message {
                self.active_end = Some(span_end);
                self.active_message = Some(msg);
            }
        }
    }

    pub fn leave_span(&mut self, span_end: usize) {
        if self.active_end == Some(span_end) {
            self.active_end = None;
            self.active_message = None;
        }
    }

    pub fn current_ignore_message(&self) -> Option<&str> {
        self.active_message.as_deref()
    }
}
