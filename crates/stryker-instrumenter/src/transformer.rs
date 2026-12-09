use crate::directives::{DirectiveBookkeeper, IgnorerBookkeeper};
use crate::header::{STRY_COV, STRY_MUT_ACT};
use crate::line_index::LineIndex;
use crate::regex_mutator::mutate_regex_pattern;
use oxc::allocator::Allocator;
use oxc::ast::ast::*;
use oxc::ast_visit::walk;
use oxc::ast_visit::Visit;
use oxc::parser::{ParseOptions, Parser};
use oxc::span::{GetSpan, SourceType, Span};
use std::collections::{HashMap, HashSet};
use stryker_api::{Location, Mutant, MutantStatus, Position};

#[derive(Debug, Clone)]
pub struct SpanEdit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacerKind {
    Expression {
        /// Omit outer parens when directly inside an `ExpressionStatement` to preserve ASI.
        is_expr_stmt_root: bool,
        /// If anonymous function/class/arrow in a `VariableDeclarator` or `ObjectProperty`, preserve `.name`.
        anonymous_name: Option<AnonymousKind>,
    },
    Statement {
        is_block: bool,
    },
    SwitchCase {
        /// Byte offset right after `case <test>:` or `default:`.
        colon_end: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnonymousKind {
    FunctionExpr,
    ClassExpr,
    ArrowExpr,
}

#[derive(Debug, Clone)]
pub struct DiscoveredMutant {
    pub local_index: usize,
    pub mutator_name: &'static str,
    /// The replacement string shown in reports (code for the mutated node).
    pub replacement: String,
    pub location: Location,
    pub byte_range: (usize, usize),
    pub ignore_reason: Option<String>,
    /// The edit to apply to the original source slice of its owning placer.
    pub edit: SpanEdit,
    /// Index into `ScriptPlan.placers` if placed (None if ignored or unplaceable).
    pub placer_idx: Option<usize>,
    /// Start/end span of the mutated AST node (for `CallExpression` filter matching).
    pub origin_span: (usize, usize),
    /// Assigned global ID in Phase 2.
    pub global_id: String,
}

#[derive(Debug, Clone)]
pub struct PlacerNode {
    pub span: (usize, usize),
    pub kind: PlacerKind,
    /// Optional identifier name for `nameIfAnonymous`.
    pub anon_id: Option<String>,
    /// Indices of `DiscoveredMutant`s attached directly to this placer.
    pub mutant_indices: Vec<usize>,
    /// Indices of direct child `PlacerNode`s (for bottom-up composition).
    pub children: Vec<usize>,
    pub parent: Option<usize>,
}

/// Phase-1 analysis output for a single JS/TS script slice.
#[derive(Debug, Clone)]
pub struct ScriptPlan {
    pub file_name: String,
    pub source: String,
    pub mutants: Vec<DiscoveredMutant>,
    pub placers: Vec<PlacerNode>,
    pub root_placers: Vec<usize>,
    pub is_expression_context: bool,
}

impl ScriptPlan {
    pub fn has_placed_mutants(&self) -> bool {
        self.mutants
            .iter()
            .any(|m| m.ignore_reason.is_none() && m.placer_idx.is_some())
    }

    /// Assign sequential global mutant IDs starting at `*next_id`.
    pub fn assign_global_ids(&mut self, next_id: &mut usize) {
        for m in &mut self.mutants {
            m.global_id = next_id.to_string();
            *next_id += 1;
        }
    }

    /// Convert discovered mutants into `stryker_api::Mutant`.
    pub fn to_api_mutants(&self) -> Vec<Mutant> {
        self.mutants
            .iter()
            .map(|m| Mutant {
                id: m.global_id.clone(),
                file_name: self.file_name.clone(),
                mutator_name: m.mutator_name.to_string(),
                replacement: m.replacement.clone(),
                location: m.location,
                status: m.ignore_reason.as_ref().map(|_| MutantStatus::Ignored),
                status_reason: m.ignore_reason.clone(),
                byte_range: m.byte_range,
            })
            .collect()
    }

    /// Phase 3: Render the instrumented JS/TS code via bottom-up span splicing.
    pub fn render(&self) -> String {
        if !self.has_placed_mutants() {
            return self.source.clone();
        }
        let mut rendered: Vec<Option<String>> = vec![None; self.placers.len()];
        let mut top_edits: Vec<(usize, usize, String)> = Vec::new();
        for &root_idx in &self.root_placers {
            if let Some(code) = self.render_placer(root_idx, &mut rendered) {
                let span = self.placers[root_idx].span;
                top_edits.push((span.0, span.1, code));
            }
        }
        apply_disjoint_edits(&self.source, 0, &top_edits)
    }

    fn render_placer(&self, idx: usize, cache: &mut [Option<String>]) -> Option<String> {
        let placer = &self.placers[idx];
        let mut child_edits: Vec<(usize, usize, String)> = Vec::new();
        for &child_idx in &placer.children {
            if let Some(child_code) = self.render_placer(child_idx, cache) {
                let cspan = self.placers[child_idx].span;
                child_edits.push((cspan.0, cspan.1, child_code));
            }
        }

        let active_mutants: Vec<&DiscoveredMutant> = placer
            .mutant_indices
            .iter()
            .map(|&mi| &self.mutants[mi])
            .filter(|m| m.ignore_reason.is_none())
            .collect();

        if active_mutants.is_empty() {
            if child_edits.is_empty() {
                return None;
            }
            let base = &self.source[placer.span.0..placer.span.1];
            let spliced = apply_disjoint_edits(base, placer.span.0, &child_edits);
            cache[idx] = Some(spliced.clone());
            return Some(spliced);
        }

        let (p_start, p_end) = placer.span;
        let orig_slice = &self.source[p_start..p_end];
        let instrumented_orig = apply_disjoint_edits(orig_slice, p_start, &child_edits);

        let cov_args: String = active_mutants
            .iter()
            .map(|m| format!("\"{}\"", m.global_id))
            .collect::<Vec<_>>()
            .join(", ");

        let out = match placer.kind {
            PlacerKind::Expression {
                is_expr_stmt_root,
                anonymous_name,
            } => {
                let orig_expr = match (anonymous_name, &placer.anon_id) {
                    (Some(AnonymousKind::ArrowExpr), Some(name)) => {
                        format!("(() => {{ const {name} = {instrumented_orig}; return {name}; }})()")
                    }
                    (Some(AnonymousKind::FunctionExpr), Some(name)) => {
                        inject_anonymous_name(&instrumented_orig, "function", name)
                    }
                    (Some(AnonymousKind::ClassExpr), Some(name)) => {
                        inject_anonymous_name(&instrumented_orig, "class", name)
                    }
                    _ => instrumented_orig,
                };

                let mut expr = format!("({STRY_COV}({cov_args}), {orig_expr})");
                for m in &active_mutants {
                    let mut_code = apply_single_edit(orig_slice, p_start, &m.edit);
                    // Wrap mutant code in parens if it could contain comma/ternary ambiguity
                    let mut_wrapped = if needs_ternary_parens(&mut_code) {
                        format!("({mut_code})")
                    } else {
                        mut_code
                    };
                    expr = format!(
                        "{STRY_MUT_ACT}(\"{}\") ? {mut_wrapped} : {expr}",
                        m.global_id
                    );
                }
                if is_expr_stmt_root {
                    expr
                } else {
                    format!("({expr})")
                }
            }
            PlacerKind::Statement { is_block } => {
                let inner_orig = if is_block {
                    strip_outer_braces(&instrumented_orig)
                } else {
                    instrumented_orig.as_str()
                };
                let mut stmt = format!("{{\n{STRY_COV}({cov_args});\n{inner_orig}\n}}");
                for m in &active_mutants {
                    let mut_code = apply_single_edit(orig_slice, p_start, &m.edit);
                    let branch = if is_block && mut_code.trim().starts_with('{') {
                        mut_code
                    } else {
                        format!("{{\n{mut_code}\n}}")
                    };
                    stmt = format!(
                        "if ({STRY_MUT_ACT}(\"{}\")) {branch} else {stmt}",
                        m.global_id
                    );
                }
                if is_block {
                    format!("{{\n{stmt}\n}}")
                } else {
                    stmt
                }
            }
            PlacerKind::SwitchCase { colon_end } => {
                let prefix_len = colon_end.saturating_sub(p_start).min(orig_slice.len());
                let raw_case_prefix = &orig_slice[..prefix_len];
                let cons_orig_slice = &orig_slice[prefix_len..];
                let (test_child_edits, cons_child_edits): (Vec<_>, Vec<_>) = child_edits
                    .into_iter()
                    .partition(|(s, _, _)| *s < colon_end);
                let case_prefix = apply_disjoint_edits(raw_case_prefix, p_start, &test_child_edits);
                let instrumented_cons =
                    apply_disjoint_edits(cons_orig_slice, colon_end, &cons_child_edits);

                let mut stmt = format!("{{\n{STRY_COV}({cov_args});\n{instrumented_cons}\n}}");
                for m in &active_mutants {
                    let mut_cons = if m.edit.start >= colon_end {
                        apply_single_edit(cons_orig_slice, colon_end, &m.edit)
                    } else {
                        // Whole-case mutant replacement
                        let full = apply_single_edit(orig_slice, p_start, &m.edit);
                        full.get(prefix_len..).unwrap_or("").to_string()
                    };
                    stmt = format!(
                        "if ({STRY_MUT_ACT}(\"{}\")) {{\n{mut_cons}\n}} else {stmt}",
                        m.global_id
                    );
                }
                format!("{case_prefix}\n{stmt}")
            }
        };

        cache[idx] = Some(out.clone());
        Some(out)
    }
}

fn inject_anonymous_name(code: &str, keyword: &str, name: &str) -> String {
    if let Some(pos) = code.find(keyword) {
        let after = pos + keyword.len();
        let rest = &code[after..];
        // Handle `function*(` generator functions
        if keyword == "function" {
            let trimmed = rest.trim_start();
            if let Some(star_rest) = trimmed.strip_prefix('*') {
                let star_idx = after + (rest.len() - trimmed.len()) + 1;
                return format!("{} {name}{star_rest}", &code[..star_idx]);
            }
        }
        format!("{} {name}{rest}", &code[..after])
    } else {
        code.to_string()
    }
}

fn strip_outer_braces(block: &str) -> &str {
    let trimmed = block.trim();
    if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        inner
    } else {
        block
    }
}

fn needs_ternary_parens(code: &str) -> bool {
    let t = code.trim();
    // Wrap arrow functions, assignment/sequence expressions, or object literals to be 100% safe inside `? _ : _`
    t.starts_with('{') || t.contains("=>") || t.contains(',')
}

fn apply_single_edit(slice: &str, base_offset: usize, edit: &SpanEdit) -> String {
    let rel_start = edit.start.saturating_sub(base_offset).min(slice.len());
    let rel_end = edit.end.saturating_sub(base_offset).min(slice.len());
    let mut out = String::with_capacity(slice.len() + edit.replacement.len());
    out.push_str(&slice[..rel_start]);
    out.push_str(&edit.replacement);
    out.push_str(&slice[rel_end..]);
    out
}

fn apply_disjoint_edits(
    base: &str,
    base_offset: usize,
    edits: &[(usize, usize, String)],
) -> String {
    if edits.is_empty() {
        return base.to_string();
    }
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(base.len() + 128);
    let mut cursor = 0usize;
    for (start, end, repl) in sorted {
        let rel_start = start.saturating_sub(base_offset).min(base.len());
        let rel_end = end.saturating_sub(base_offset).min(base.len());
        if rel_start >= cursor {
            out.push_str(&base[cursor..rel_start]);
            out.push_str(&repl);
            cursor = rel_end;
        }
    }
    out.push_str(&base[cursor..]);
    out
}

pub struct AnalyzeOptions<'a> {
    pub file_name: &'a str,
    pub source_type: SourceType,
    pub offset: Position,
    pub mutate_ranges: Option<&'a [Location]>,
    pub excluded_mutations: &'a HashSet<String>,
    pub ignorers: &'a [String],
    pub is_expression_context: bool,
}

/// Parse a JS/TS script slice with `oxc_parser` and discover all mutants & placements.
pub fn analyze_script(source: &str, opts: &AnalyzeOptions<'_>) -> Result<ScriptPlan, String> {
    let allocator = Allocator::default();
    let parse_source = if opts.is_expression_context {
        format!("({source});")
    } else {
        source.to_string()
    };

    let ret = Parser::new(&allocator, &parse_source, opts.source_type)
        .with_options(ParseOptions {
            preserve_parens: false,
            ..ParseOptions::default()
        })
        .parse();

    if !ret.diagnostics.is_empty() && ret.program.body.is_empty() {
        let msg = ret
            .diagnostics
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "Parse error".to_string());
        return Err(msg);
    }

    let line_index = LineIndex::new(&parse_source);

    // Index leading comments by their `attached_to` byte offset AND collect all comments sorted by start
    let mut comments_by_attached: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
    for c in &ret.program.comments {
        let raw_span = c.content_span();
        let s = raw_span.start as usize;
        let e = raw_span.end as usize;
        if s <= e && e <= parse_source.len() {
            let text = parse_source[s..e].to_string();
            comments_by_attached
                .entry(c.attached_to as usize)
                .or_default()
                .push((c.span.start as usize, text));
        }
    }

    // Track all comments with line numbers so standalone/unattached directives also work
    let mut all_comments: Vec<(usize, usize, String)> = ret
        .program
        .comments
        .iter()
        .filter_map(|c| {
            let raw_span = c.content_span();
            let s = raw_span.start as usize;
            let e = raw_span.end as usize;
            if s <= e && e <= parse_source.len() {
                let target_line = line_index.position(&parse_source, c.attached_to as usize).line;
                Some((c.span.start as usize, target_line, parse_source[s..e].to_string()))
            } else {
                None
            }
        })
        .collect();
    all_comments.sort_by_key(|c| c.0);

    let mut walker = MutatorWalker {
        source: &parse_source,
        line_index: &line_index,
        offset: opts.offset,
        mutate_ranges: opts.mutate_ranges,
        excluded_mutations: opts.excluded_mutations,
        is_expression_context: opts.is_expression_context,
        directives: DirectiveBookkeeper::new(),
        ignorers: IgnorerBookkeeper::new(opts.ignorers),
        comments_by_attached,
        processed_comment_starts: HashSet::new(),
        all_comments,
        next_comment_cursor: 0,
        mutants: Vec::new(),
        placers: Vec::new(),
        root_placers: Vec::new(),
        placer_stack: Vec::new(),
        parent_stack: Vec::new(),
    };

    walker.visit_program(&ret.program);

    let mutants = walker.mutants;
    let placers = walker.placers;
    let root_placers = walker.root_placers;
    drop(ret);

    let final_source = if opts.is_expression_context {
        parse_source
    } else {
        source.to_string()
    };

    Ok(ScriptPlan {
        file_name: opts.file_name.to_string(),
        source: final_source,
        mutants,
        placers,
        root_placers,
        is_expression_context: opts.is_expression_context,
    })
}

#[derive(Debug, Clone)]
enum ParentCtx {
    ExpressionStatement,
    LoopTest,
    IfTest,
    LogicalExpr(LogicalOperator),
    ObjectPropertyKey,
    ClassPropertyKey,
    ImportOrExport,
    TaggedTemplate,
    DeleteArg,
    AssignmentLhs,
    UpdateArg,
    ChainParent { is_computed_prop: bool },
    NewRegExpFirstArg { flags: Option<String> },
    RequireOrSymbolCall,
    VariableDeclaratorInit(Option<String>),
    ObjectPropertyValue {
        key_name: Option<String>,
        in_var_decl: bool,
    },
    ClassBodyWithInitializedProp,
    ConstructorMethod {
        has_ts_param_prop: bool,
        class_has_init_prop: bool,
    },
    AngularPropertyCall,
    Other,
}

struct MutatorWalker<'s> {
    source: &'s str,
    line_index: &'s LineIndex,
    offset: Position,
    mutate_ranges: Option<&'s [Location]>,
    excluded_mutations: &'s HashSet<String>,
    is_expression_context: bool,
    directives: DirectiveBookkeeper,
    ignorers: IgnorerBookkeeper,
    comments_by_attached: HashMap<usize, Vec<(usize, String)>>,
    processed_comment_starts: HashSet<usize>,
    all_comments: Vec<(usize, usize, String)>,
    next_comment_cursor: usize,
    mutants: Vec<DiscoveredMutant>,
    placers: Vec<PlacerNode>,
    root_placers: Vec<usize>,
    placer_stack: Vec<usize>,
    parent_stack: Vec<ParentCtx>,
}

impl<'s> MutatorWalker<'s> {
    fn loc(&self, span: Span) -> Location {
        self.line_index.location_with_offset(
            self.source,
            span.start as usize,
            span.end as usize,
            self.offset,
        )
    }

    fn process_directives_up_to(&mut self, node_start: usize, node_line: usize) {
        // First process any comments preceding `node_start` in source order
        while self.next_comment_cursor < self.all_comments.len()
            && self.all_comments[self.next_comment_cursor].0 <= node_start
        {
            let (c_start, target_line, ref text) = self.all_comments[self.next_comment_cursor];
            if self.processed_comment_starts.insert(c_start) {
                self.directives.process_comment(text, target_line);
            }
            self.next_comment_cursor += 1;
        }
        if let Some(attached) = self.comments_by_attached.get(&node_start).cloned() {
            for (c_start, text) in attached {
                if self.processed_comment_starts.insert(c_start) {
                    self.directives.process_comment(&text, node_line);
                }
            }
        }
    }

    fn overlaps_mutate_ranges(&self, span: Span) -> bool {
        let Some(ranges) = self.mutate_ranges else {
            return true;
        };
        let loc = self.loc(span);
        ranges.iter().any(|r| loc.overlaps(r))
    }

    fn included_in_mutate_ranges(&self, span: Span) -> bool {
        let Some(ranges) = self.mutate_ranges else {
            return true;
        };
        let loc = self.loc(span);
        ranges.iter().any(|r| loc.is_included_in(r))
    }

    fn push_placer(&mut self, span: Span, kind: PlacerKind, anon_id: Option<String>) -> usize {
        let parent = self.placer_stack.last().copied();
        let idx = self.placers.len();
        self.placers.push(PlacerNode {
            span: (span.start as usize, span.end as usize),
            kind,
            anon_id,
            mutant_indices: Vec::new(),
            children: Vec::new(),
            parent,
        });
        if let Some(p) = parent {
            self.placers[p].children.push(idx);
        } else {
            self.root_placers.push(idx);
        }
        self.placer_stack.push(idx);
        idx
    }

    fn pop_placer(&mut self) {
        self.placer_stack.pop();
    }

    fn add_mutant(
        &mut self,
        mutator_name: &'static str,
        node_span: Span,
        edit: SpanEdit,
        replacement: String,
    ) {
        if !self.included_in_mutate_ranges(node_span) {
            return;
        }
        let loc = self.loc(node_span);
        let ignore_reason = self
            .directives
            .find_ignore_reason(loc.start.line, mutator_name)
            .map(|s| s.to_string())
            .or_else(|| {
                if self.excluded_mutations.contains(mutator_name) {
                    Some(format!(
                        "Ignored because of excluded mutation \"{mutator_name}\""
                    ))
                } else {
                    None
                }
            })
            .or_else(|| self.ignorers.current_ignore_message().map(|s| s.to_string()));

        let placer_idx = if ignore_reason.is_none() {
            self.placer_stack.last().copied()
        } else {
            None
        };

        let local_index = self.mutants.len();
        if let Some(p_idx) = placer_idx {
            self.placers[p_idx].mutant_indices.push(local_index);
        }

        self.mutants.push(DiscoveredMutant {
            local_index,
            mutator_name,
            replacement,
            location: loc,
            byte_range: (node_span.start as usize, node_span.end as usize),
            ignore_reason,
            edit,
            placer_idx,
            origin_span: (node_span.start as usize, node_span.end as usize),
            global_id: String::new(),
        });
    }

    fn apply_call_expr_filter(&mut self, subtree_start: usize, node_span: (usize, usize)) {
        // Count non-ignored mutants in this subtree
        let non_ignored_count = self.mutants[subtree_start..]
            .iter()
            .filter(|m| m.ignore_reason.is_none())
            .count();

        if non_ignored_count <= 1 {
            return;
        }

        // Remove non-ignored `CallExpression` mutants whose origin_span == node_span
        let to_remove: Vec<usize> = self.mutants[subtree_start..]
            .iter()
            .filter(|m| {
                m.mutator_name == "CallExpression"
                    && m.origin_span == node_span
                    && m.ignore_reason.is_none()
            })
            .map(|m| m.local_index)
            .collect();

        if to_remove.is_empty() {
            return;
        }

        let remove_set: HashSet<usize> = to_remove.into_iter().collect();
        for p in &mut self.placers {
            p.mutant_indices.retain(|idx| !remove_set.contains(idx));
        }
        // Mark as removed by pruning from `mutants` and fixing indices
        let mut new_mutants = Vec::with_capacity(self.mutants.len() - remove_set.len());
        let mut old_to_new: HashMap<usize, usize> = HashMap::new();
        for m in self.mutants.drain(..) {
            if !remove_set.contains(&m.local_index) {
                let new_idx = new_mutants.len();
                old_to_new.insert(m.local_index, new_idx);
                let mut m2 = m;
                m2.local_index = new_idx;
                new_mutants.push(m2);
            }
        }
        self.mutants = new_mutants;
        for p in &mut self.placers {
            for idx in &mut p.mutant_indices {
                if let Some(&mapped) = old_to_new.get(idx) {
                    *idx = mapped;
                }
            }
        }
    }

    fn can_place_expression(&self, expr: &Expression<'_>) -> bool {
        let parent = self.parent_stack.last();
        match parent {
            Some(ParentCtx::ObjectPropertyKey)
            | Some(ParentCtx::TaggedTemplate)
            | Some(ParentCtx::DeleteArg)
            | Some(ParentCtx::AssignmentLhs)
            | Some(ParentCtx::UpdateArg) => return false,
            Some(ParentCtx::ChainParent { is_computed_prop }) => {
                let is_chain_node = matches!(
                    expr,
                    Expression::StaticMemberExpression(_)
                        | Expression::ComputedMemberExpression(_)
                        | Expression::PrivateFieldExpression(_)
                        | Expression::CallExpression(_)
                        | Expression::ChainExpression(_)
                        | Expression::TSNonNullExpression(_)
                );
                if is_chain_node && !*is_computed_prop {
                    return false;
                }
            }
            _ => {}
        }
        // Don't place directly on `Super`
        !matches!(expr, Expression::Super(_))
    }

    fn anonymous_info(&self, expr: &Expression<'_>) -> (Option<AnonymousKind>, Option<String>) {
        let parent = self.parent_stack.last();
        match expr {
            Expression::FunctionExpression(f) if f.id.is_none() => match parent {
                Some(ParentCtx::VariableDeclaratorInit(Some(name))) => {
                    (Some(AnonymousKind::FunctionExpr), Some(name.clone()))
                }
                Some(ParentCtx::ObjectPropertyValue {
                    key_name: Some(name),
                    in_var_decl: true,
                }) => (Some(AnonymousKind::FunctionExpr), Some(name.clone())),
                _ => (None, None),
            },
            Expression::ClassExpression(c) if c.id.is_none() => match parent {
                Some(ParentCtx::VariableDeclaratorInit(Some(name))) => {
                    (Some(AnonymousKind::ClassExpr), Some(name.clone()))
                }
                Some(ParentCtx::ObjectPropertyValue {
                    key_name: Some(name),
                    in_var_decl: true,
                }) => (Some(AnonymousKind::ClassExpr), Some(name.clone())),
                _ => (None, None),
            },
            Expression::ArrowFunctionExpression(_) => match parent {
                Some(ParentCtx::VariableDeclaratorInit(Some(name))) => {
                    (Some(AnonymousKind::ArrowExpr), Some(name.clone()))
                }
                _ => (None, None),
            },
            _ => (None, None),
        }
    }

    fn is_in_var_decl(&self) -> bool {
        self.parent_stack
            .iter()
            .rev()
            .any(|p| matches!(p, ParentCtx::VariableDeclaratorInit(_)))
    }

    fn is_valid_string_parent(&self) -> bool {
        !matches!(
            self.parent_stack.last(),
            Some(ParentCtx::ImportOrExport)
                | Some(ParentCtx::ExpressionStatement)
                | Some(ParentCtx::ObjectPropertyKey)
                | Some(ParentCtx::ClassPropertyKey)
                | Some(ParentCtx::RequireOrSymbolCall)
        )
    }

    /// Find byte span of an infix operator between `left_end` and `right_start`.
    fn find_op_span(&self, left_end: usize, right_start: usize, op: &str) -> Option<(usize, usize)> {
        if left_end > right_start || right_start > self.source.len() {
            return None;
        }
        let between = &self.source[left_end..right_start];
        let bytes = between.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // Skip line comments
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // Skip block comments
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            if between[i..].starts_with(op) {
                return Some((left_end + i, left_end + i + op.len()));
            }
            i += 1;
        }
        None
    }

    fn emit_method_mutations(
        &mut self,
        call_span: Span,
        object_span: Span,
        prop_name: &str,
        prop_span: Span,
    ) {
        // 1. Removals
        const REMOVALS: &[&str] = &[
            "charAt", "filter", "reverse", "slice", "sort", "substr", "substring", "trim",
        ];
        if REMOVALS.contains(&prop_name) {
            let obj_src = self.source[object_span.start as usize..object_span.end as usize].to_string();
            self.add_mutant(
                "MethodExpression",
                call_span,
                SpanEdit {
                    start: call_span.start as usize,
                    end: call_span.end as usize,
                    replacement: obj_src.clone(),
                },
                obj_src,
            );
            return;
        }

        // 2. Renames (bidirectional + one-way `setUTCDate` -> `setTime`)
        let renamed = match prop_name {
            "endsWith" => Some("startsWith"),
            "startsWith" => Some("endsWith"),
            "every" => Some("some"),
            "some" => Some("every"),
            "toLocaleLowerCase" => Some("toLocaleUpperCase"),
            "toLocaleUpperCase" => Some("toLocaleLowerCase"),
            "toLowerCase" => Some("toUpperCase"),
            "toUpperCase" => Some("toLowerCase"),
            "trimEnd" => Some("trimStart"),
            "trimStart" => Some("trimEnd"),
            "min" => Some("max"),
            "max" => Some("min"),
            "setDate" => Some("setTime"),
            "setTime" => Some("setDate"),
            "setUTCDate" => Some("setTime"),
            "setFullYear" => Some("setMonth"),
            "setMonth" => Some("setFullYear"),
            "setHours" => Some("setMinutes"),
            "setMinutes" => Some("setHours"),
            "setSeconds" => Some("setMilliseconds"),
            "setMilliseconds" => Some("setSeconds"),
            "setUTCFullYear" => Some("setUTCMonth"),
            "setUTCMonth" => Some("setUTCFullYear"),
            "setUTCHours" => Some("setUTCMinutes"),
            "setUTCMinutes" => Some("setUTCHours"),
            "setUTCSeconds" => Some("setUTCMilliseconds"),
            "setUTCMilliseconds" => Some("setUTCSeconds"),
            _ => None,
        };

        if let Some(new_name) = renamed {
            let edit = SpanEdit {
                start: prop_span.start as usize,
                end: prop_span.end as usize,
                replacement: new_name.to_string(),
            };
            let call_src = &self.source[call_span.start as usize..call_span.end as usize];
            let repl = apply_single_edit(call_src, call_span.start as usize, &edit);
            self.add_mutant("MethodExpression", call_span, edit, repl);
        }
    }

    fn emit_expression_mutators(&mut self, expr: &Expression<'_>) {
        let span = expr.span();

        // 1. ArithmeticOperator & 4. BitwiseOperator & 7. ConditionalExpression & 9. EqualityOperator
        if let Expression::BinaryExpression(bin) = expr {
            let op_str = bin.operator.as_str();
            let op_span = self.find_op_span(
                bin.left.span().end as usize,
                bin.right.span().start as usize,
                op_str,
            );

            // ArithmeticOperator (#1)
            let arith_repl = match bin.operator {
                BinaryOperator::Addition => Some("-"),
                BinaryOperator::Subtraction => Some("+"),
                BinaryOperator::Multiplication => Some("/"),
                BinaryOperator::Division => Some("*"),
                BinaryOperator::Remainder => Some("*"),
                _ => None,
            };
            if let (Some(repl_op), Some((os, oe))) = (arith_repl, op_span) {
                let is_str = |e: &Expression<'_>| {
                    matches!(e, Expression::StringLiteral(_) | Expression::TemplateLiteral(_))
                };
                let left_is_str = match &bin.left {
                    Expression::BinaryExpression(inner) => is_str(&inner.right),
                    other => is_str(other),
                };
                if !is_str(&bin.right) && !left_is_str {
                    let edit = SpanEdit {
                        start: os,
                        end: oe,
                        replacement: repl_op.to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("ArithmeticOperator", span, edit, repl);
                }
            }

            // BitwiseOperator (#4)
            let bit_repl = match bin.operator {
                BinaryOperator::BitwiseAnd => Some("|"),
                BinaryOperator::BitwiseOR => Some("&"),
                BinaryOperator::BitwiseXOR => Some("&"),
                BinaryOperator::ShiftLeft => Some(">>"),
                BinaryOperator::ShiftRight => Some("<<"),
                BinaryOperator::ShiftRightZeroFill => Some(">>"),
                _ => None,
            };
            if let (Some(repl_op), Some((os, oe))) = (bit_repl, op_span) {
                let edit = SpanEdit {
                    start: os,
                    end: oe,
                    replacement: repl_op.to_string(),
                };
                let raw = &self.source[span.start as usize..span.end as usize];
                let repl = apply_single_edit(raw, span.start as usize, &edit);
                self.add_mutant("BitwiseOperator", span, edit, repl);
            }
        }

        // 2. ArrayDeclaration
        match expr {
            Expression::ArrayExpression(arr) => {
                let repl = if arr.elements.is_empty() {
                    "['Stryker was here']"
                } else {
                    "[]"
                };
                self.add_mutant(
                    "ArrayDeclaration",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: repl.to_string(),
                    },
                    repl.to_string(),
                );
            }
            Expression::CallExpression(call) => {
                if let Expression::Identifier(id) = &call.callee {
                    if id.name == "Array" {
                        let repl = if call.arguments.is_empty() {
                            "Array([])"
                        } else {
                            "Array()"
                        };
                        self.add_mutant(
                            "ArrayDeclaration",
                            span,
                            SpanEdit {
                                start: span.start as usize,
                                end: span.end as usize,
                                replacement: repl.to_string(),
                            },
                            repl.to_string(),
                        );
                    }
                }
            }
            Expression::NewExpression(ne) => {
                if let Expression::Identifier(id) = &ne.callee {
                    if id.name == "Array" {
                        let repl = if ne.arguments.is_empty() {
                            "new Array([])"
                        } else {
                            "new Array()"
                        };
                        self.add_mutant(
                            "ArrayDeclaration",
                            span,
                            SpanEdit {
                                start: span.start as usize,
                                end: span.end as usize,
                                replacement: repl.to_string(),
                            },
                            repl.to_string(),
                        );
                    }
                }
            }
            _ => {}
        }

        // 3. ArrowFunction
        if let Expression::ArrowFunctionExpression(arrow) = expr {
            if !matches!(arrow.body, ArrowFunctionBody::FunctionBody(_)) {
                let is_undefined = matches!(
                    &arrow.body,
                    ArrowFunctionBody::Identifier(id) if id.name == "undefined"
                );
                if !is_undefined {
                    let repl = "() => undefined".to_string();
                    self.add_mutant(
                        "ArrowFunction",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: repl.clone(),
                        },
                        repl,
                    );
                }
            }
        }

        // 6. BooleanLiteral
        match expr {
            Expression::BooleanLiteral(b) => {
                let repl = if b.value { "false" } else { "true" }.to_string();
                self.add_mutant(
                    "BooleanLiteral",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: repl.clone(),
                    },
                    repl,
                );
            }
            Expression::UnaryExpression(u) if u.operator == UnaryOperator::LogicalNot => {
                let arg_span = u.argument.span();
                let arg_src =
                    self.source[arg_span.start as usize..arg_span.end as usize].to_string();
                self.add_mutant(
                    "BooleanLiteral",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: arg_src.clone(),
                    },
                    arg_src,
                );
            }
            _ => {}
        }

        // 7. ConditionalExpression (mutually exclusive chain matching StrykerJS)
        match self.parent_stack.last() {
            Some(ParentCtx::LoopTest) => {
                self.add_mutant(
                    "ConditionalExpression",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: "false".to_string(),
                    },
                    "false".to_string(),
                );
            }
            Some(ParentCtx::IfTest) => {
                for val in ["true", "false"] {
                    self.add_mutant(
                        "ConditionalExpression",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: val.to_string(),
                        },
                        val.to_string(),
                    );
                }
            }
            parent_opt => {
                let is_bool_expr = match expr {
                    Expression::BinaryExpression(b) => matches!(
                        b.operator,
                        BinaryOperator::Inequality
                            | BinaryOperator::StrictInequality
                            | BinaryOperator::LessThan
                            | BinaryOperator::LessEqualThan
                            | BinaryOperator::Equality
                            | BinaryOperator::StrictEquality
                            | BinaryOperator::GreaterThan
                            | BinaryOperator::GreaterEqualThan
                    ),
                    Expression::LogicalExpression(l) => {
                        matches!(l.operator, LogicalOperator::And | LogicalOperator::Or)
                    }
                    _ => false,
                };
                if is_bool_expr {
                    let vals: &[&str] = match parent_opt {
                        Some(ParentCtx::LogicalExpr(LogicalOperator::Or)) => &["false"],
                        Some(ParentCtx::LogicalExpr(LogicalOperator::And)) => &["true"],
                        _ => &["true", "false"],
                    };
                    for &val in vals {
                        self.add_mutant(
                            "ConditionalExpression",
                            span,
                            SpanEdit {
                                start: span.start as usize,
                                end: span.end as usize,
                                replacement: val.to_string(),
                            },
                            val.to_string(),
                        );
                    }
                }
            }
        }

        // 8. CallExpression (expression context only; statement context handled in visit_statement)
        if self.is_expression_context {
            if let Expression::CallExpression(call) = expr {
                if !call.optional && !matches!(call.callee, Expression::Super(_)) {
                    self.add_mutant(
                        "CallExpression",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: "void 0".to_string(),
                        },
                        "void 0".to_string(),
                    );
                }
            }
        }

        // 9. EqualityOperator
        if let Expression::BinaryExpression(bin) = expr {
            let eq_repls: &[&str] = match bin.operator {
                BinaryOperator::LessThan => &["<=", ">="],
                BinaryOperator::LessEqualThan => &["<", ">"],
                BinaryOperator::GreaterThan => &[">=", "<="],
                BinaryOperator::GreaterEqualThan => &[">", "<"],
                BinaryOperator::Equality => &["!="],
                BinaryOperator::Inequality => &["=="],
                BinaryOperator::StrictEquality => &["!=="],
                BinaryOperator::StrictInequality => &["==="],
                _ => &[],
            };
            if !eq_repls.is_empty() {
                if let Some((os, oe)) = self.find_op_span(
                    bin.left.span().end as usize,
                    bin.right.span().start as usize,
                    bin.operator.as_str(),
                ) {
                    let raw = &self.source[span.start as usize..span.end as usize];
                    for &repl_op in eq_repls {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: repl_op.to_string(),
                        };
                        let repl = apply_single_edit(raw, span.start as usize, &edit);
                        self.add_mutant("EqualityOperator", span, edit, repl);
                    }
                }
            }
        }

        // 10. LogicalOperator
        if let Expression::LogicalExpression(log) = expr {
            let repl_op = match log.operator {
                LogicalOperator::And => "||",
                LogicalOperator::Or => "&&",
                LogicalOperator::Coalesce => "&&",
            };
            if let Some((os, oe)) = self.find_op_span(
                log.left.span().end as usize,
                log.right.span().start as usize,
                log.operator.as_str(),
            ) {
                let raw = &self.source[span.start as usize..span.end as usize];
                let edit = SpanEdit {
                    start: os,
                    end: oe,
                    replacement: repl_op.to_string(),
                };
                let repl = apply_single_edit(raw, span.start as usize, &edit);
                self.add_mutant("LogicalOperator", span, edit, repl);
            }
        }

        // 11. MethodExpression
        if let Expression::CallExpression(call) = expr {
            if let Expression::StaticMemberExpression(sm) = &call.callee {
                self.emit_method_mutations(span, sm.object.span(), &sm.property.name, sm.property.span);
            }
        } else if let Expression::ChainExpression(chain) = expr {
            if let ChainElement::CallExpression(call) = &chain.expression {
                if let Expression::StaticMemberExpression(sm) = &call.callee {
                    self.emit_method_mutations(
                        call.span,
                        sm.object.span(),
                        &sm.property.name,
                        sm.property.span,
                    );
                }
            }
        }

        // 12. ObjectLiteral
        if let Expression::ObjectExpression(obj) = expr {
            if !obj.properties.is_empty() {
                self.add_mutant(
                    "ObjectLiteral",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: "{}".to_string(),
                    },
                    "{}".to_string(),
                );
            }
        }

        // 13. StringLiteral
        match expr {
            Expression::TemplateLiteral(tpl) => {
                let is_empty = tpl.expressions.is_empty()
                    && tpl.quasis.len() == 1
                    && tpl.quasis[0].value.raw.is_empty();
                let repl = if is_empty {
                    "`Stryker was here!`"
                } else {
                    "``"
                };
                self.add_mutant(
                    "StringLiteral",
                    span,
                    SpanEdit {
                        start: span.start as usize,
                        end: span.end as usize,
                        replacement: repl.to_string(),
                    },
                    repl.to_string(),
                );
            }
            Expression::StringLiteral(s) => {
                if self.is_valid_string_parent() {
                    let repl = if s.value.is_empty() {
                        "\"Stryker was here!\""
                    } else {
                        "\"\""
                    };
                    self.add_mutant(
                        "StringLiteral",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: repl.to_string(),
                        },
                        repl.to_string(),
                    );
                }
            }
            _ => {}
        }

        // 14. UnaryOperator (+, -, ~)
        if let Expression::UnaryExpression(u) = expr {
            match u.operator {
                UnaryOperator::UnaryPlus => {
                    let edit = SpanEdit {
                        start: span.start as usize,
                        end: span.start as usize + 1,
                        replacement: "-".to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("UnaryOperator", span, edit, repl);
                }
                UnaryOperator::UnaryNegation => {
                    let edit = SpanEdit {
                        start: span.start as usize,
                        end: span.start as usize + 1,
                        replacement: "+".to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("UnaryOperator", span, edit, repl);
                }
                UnaryOperator::BitwiseNot => {
                    let arg_span = u.argument.span();
                    let arg_src =
                        self.source[arg_span.start as usize..arg_span.end as usize].to_string();
                    self.add_mutant(
                        "UnaryOperator",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: arg_src.clone(),
                        },
                        arg_src,
                    );
                }
                _ => {}
            }
        }

        // 15. UpdateOperator
        if let Expression::UpdateExpression(up) = expr {
            let new_op = match up.operator {
                UpdateOperator::Increment => "--",
                UpdateOperator::Decrement => "++",
            };
            let (os, oe) = if up.prefix {
                (span.start as usize, span.start as usize + 2)
            } else {
                (span.end as usize - 2, span.end as usize)
            };
            let edit = SpanEdit {
                start: os,
                end: oe,
                replacement: new_op.to_string(),
            };
            let raw = &self.source[span.start as usize..span.end as usize];
            let repl = apply_single_edit(raw, span.start as usize, &edit);
            self.add_mutant("UpdateOperator", span, edit, repl);
        }

        // 16. Regex
        match expr {
            Expression::RegExpLiteral(re) => {
                let pat = re.regex.pattern.text.as_str();
                let flags_str = re.regex.flags.to_string();
                let flags_opt = if flags_str.is_empty() {
                    None
                } else {
                    Some(flags_str.as_str())
                };
                for mutated_pat in mutate_regex_pattern(pat, flags_opt) {
                    let repl = format!("/{mutated_pat}/{flags_str}");
                    self.add_mutant(
                        "Regex",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: repl.clone(),
                        },
                        repl,
                    );
                }
            }
            Expression::StringLiteral(s) => {
                if let Some(ParentCtx::NewRegExpFirstArg { flags }) = self.parent_stack.last().cloned() {
                    if let Some(pat_str) = s.value.as_str() {
                        for mutated_pat in mutate_regex_pattern(pat_str, flags.as_deref()) {
                            let repl = serde_json::to_string(&mutated_pat).unwrap_or_else(|_| format!("\"{mutated_pat}\""));
                            self.add_mutant(
                                "Regex",
                                span,
                                SpanEdit {
                                    start: span.start as usize,
                                    end: span.end as usize,
                                    replacement: repl.clone(),
                                },
                                repl,
                            );
                        }
                    }
                }
            }
            _ => {}
        }

        // 17. OptionalChaining (handled on StaticMember / ComputedMember / PrivateField / CallExpression with `optional: true`)
        match expr {
            Expression::StaticMemberExpression(sm) if sm.optional => {
                if let Some((os, oe)) = self.find_op_span(
                    sm.object.span().end as usize,
                    sm.property.span.start as usize,
                    "?.",
                ) {
                    let edit = SpanEdit {
                        start: os,
                        end: oe,
                        replacement: ".".to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("OptionalChaining", span, edit, repl);
                }
            }
            Expression::ComputedMemberExpression(cm) if cm.optional => {
                if let Some((os, oe)) = self.find_op_span(
                    cm.object.span().end as usize,
                    cm.expression.span().start as usize,
                    "?.",
                ) {
                    let edit = SpanEdit {
                        start: os,
                        end: oe,
                        replacement: String::new(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("OptionalChaining", span, edit, repl);
                }
            }
            Expression::PrivateFieldExpression(pf) if pf.optional => {
                if let Some((os, oe)) = self.find_op_span(
                    pf.object.span().end as usize,
                    pf.field.span.start as usize,
                    "?.",
                ) {
                    let edit = SpanEdit {
                        start: os,
                        end: oe,
                        replacement: ".".to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("OptionalChaining", span, edit, repl);
                }
            }
            Expression::CallExpression(call) if call.optional => {
                if let Some((os, oe)) = self.find_op_span(
                    call.callee.span().end as usize,
                    span.end as usize,
                    "?.",
                ) {
                    let edit = SpanEdit {
                        start: os,
                        end: oe,
                        replacement: String::new(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("OptionalChaining", span, edit, repl);
                }
            }
            _ => {}
        }

        // 18. AssignmentOperator
        if let Expression::AssignmentExpression(assign) = expr {
            let is_logical = matches!(
                assign.operator,
                AssignmentOperator::LogicalAnd
                    | AssignmentOperator::LogicalOr
                    | AssignmentOperator::LogicalNullish
            );
            let repl_op = match assign.operator {
                AssignmentOperator::Addition => Some("-="),
                AssignmentOperator::Subtraction => Some("+="),
                AssignmentOperator::Multiplication => Some("/="),
                AssignmentOperator::Division => Some("*="),
                AssignmentOperator::Remainder => Some("*="),
                AssignmentOperator::ShiftLeft => Some(">>="),
                AssignmentOperator::ShiftRight => Some("<<="),
                AssignmentOperator::ShiftRightZeroFill => Some(">>="),
                AssignmentOperator::BitwiseAnd => Some("|="),
                AssignmentOperator::BitwiseOR => Some("&="),
                AssignmentOperator::BitwiseXOR => Some("&="),
                AssignmentOperator::LogicalAnd => Some("||="),
                AssignmentOperator::LogicalOr => Some("&&="),
                AssignmentOperator::LogicalNullish => Some("&&="),
                _ => None,
            };
            if let Some(new_op) = repl_op {
                let rhs_is_str = matches!(
                    assign.right,
                    Expression::StringLiteral(_) | Expression::TemplateLiteral(_)
                );
                if !(rhs_is_str && !is_logical) {
                    if let Some((os, oe)) = self.find_op_span(
                        assign.left.span().end as usize,
                        assign.right.span().start as usize,
                        assign.operator.as_str(),
                    ) {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: new_op.to_string(),
                        };
                        let raw = &self.source[span.start as usize..span.end as usize];
                        let repl = apply_single_edit(raw, span.start as usize, &edit);
                        self.add_mutant("AssignmentOperator", span, edit, repl);
                    }
                }
            }
        }
    }

    fn check_angular_ignore(&self, expr: &Expression<'_>) -> Option<String> {
        if !self.ignorers.angular_enabled {
            return None;
        }
        if !matches!(self.parent_stack.last(), Some(ParentCtx::AngularPropertyCall)) {
            return None;
        }
        if let Expression::ObjectExpression(_) = expr {
            return Some("Ignored because of Angular signal/query config object".to_string());
        }
        None
    }
}

/// Checks if a block contains a `super(...)` call anywhere in its subtree.
fn block_contains_super_call(block: &BlockStatement<'_>) -> bool {
    struct SuperFinder {
        found: bool,
    }
    impl<'a> Visit<'a> for SuperFinder {
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if matches!(it.callee, Expression::Super(_)) {
                self.found = true;
                return;
            }
            if !self.found {
                walk::walk_call_expression(self, it);
            }
        }
    }
    let mut finder = SuperFinder { found: false };
    finder.visit_block_statement(block);
    finder.found
}

impl<'a, 's> Visit<'a> for MutatorWalker<'s> {
    fn visit_statement(&mut self, stmt: &Statement<'a>) {
        let span = stmt.span();
        let node_line = self.loc(span).start.line;
        self.process_directives_up_to(span.start as usize, node_line);

        // Skip type-only declarations and imports (matching `shouldSkip` in StrykerJS)
        match stmt {
            Statement::ImportDeclaration(_)
            | Statement::TSImportEqualsDeclaration(_)
            | Statement::TSInterfaceDeclaration(_)
            | Statement::TSTypeAliasDeclaration(_)
            | Statement::TSEnumDeclaration(_)
            | Statement::ExportNamedDeclaration(_)
            | Statement::ExportFromDeclaration(_)
            | Statement::ExportAllDeclaration(_) => return,
            Statement::VariableDeclaration(vd) if vd.declare => return,
            Statement::FunctionDeclaration(fd) if fd.declare || fd.body.is_none() => return,
            Statement::ClassDeclaration(cd) if cd.declare => return,
            _ => {}
        }

        if !self.overlaps_mutate_ranges(span) {
            return;
        }

        let is_block = matches!(stmt, Statement::BlockStatement(_));
        // Don't register a statement placer on Export/Module declarations or VariableDeclaration
        // (expressions inside them get their own expression placers; prevents trapping `export` or `const` inside `if`)
        let can_place_stmt = !matches!(
            stmt,
            Statement::ExportDeclaration(_)
                | Statement::ExportNamedDeclaration(_)
                | Statement::ExportDefaultDeclaration(_)
                | Statement::ExportFromDeclaration(_)
                | Statement::ExportAllDeclaration(_)
                | Statement::VariableDeclaration(_)
                | Statement::FunctionDeclaration(_)
                | Statement::ClassDeclaration(_)
        );

        let pushed_placer = if can_place_stmt {
            self.push_placer(span, PlacerKind::Statement { is_block }, None);
            true
        } else {
            false
        };

        // Track subtree start for CallExpression filter
        let subtree_start = self.mutants.len();
        let mut has_call_expr_mutant = false;

        // Statement-level mutators:
        // 5. BlockStatement
        if let Statement::BlockStatement(block) = stmt {
            if !block.body.is_empty() {
                let skip_ctor = match self.parent_stack.last() {
                    Some(ParentCtx::ConstructorMethod {
                        has_ts_param_prop,
                        class_has_init_prop,
                    }) => (*has_ts_param_prop || *class_has_init_prop) && block_contains_super_call(block),
                    _ => false,
                };
                if !skip_ctor {
                    self.add_mutant(
                        "BlockStatement",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: "{}".to_string(),
                        },
                        "{}".to_string(),
                    );
                }
            }
        }

        // 7. ConditionalExpression: ForStatement with missing test
        if let Statement::ForStatement(fs) = stmt {
            if fs.test.is_none() {
                let search_from = fs
                    .init
                    .as_ref()
                    .map(|i| i.span().end as usize)
                    .unwrap_or(span.start as usize);
                if let Some(rel_semi) = self.source[search_from..span.end as usize].find(';') {
                    let insert_pos = search_from + rel_semi + 1;
                    let edit = SpanEdit {
                        start: insert_pos,
                        end: insert_pos,
                        replacement: " false".to_string(),
                    };
                    let raw = &self.source[span.start as usize..span.end as usize];
                    let repl = apply_single_edit(raw, span.start as usize, &edit);
                    self.add_mutant("ConditionalExpression", span, edit, repl);
                }
            }
        }

        // 8. CallExpression (statement context)
        if !self.is_expression_context {
            match stmt {
                Statement::ExpressionStatement(es) => {
                    if let Expression::CallExpression(call) = &es.expression {
                        if !call.optional && !matches!(call.callee, Expression::Super(_)) {
                            self.add_mutant(
                                "CallExpression",
                                span,
                                SpanEdit {
                                    start: span.start as usize,
                                    end: span.end as usize,
                                    replacement: ";".to_string(),
                                },
                                ";".to_string(),
                            );
                            has_call_expr_mutant = true;
                        }
                    }
                }
                Statement::ThrowStatement(ts) => {
                    if matches!(ts.argument, Expression::NewExpression(_)) {
                        self.add_mutant(
                            "CallExpression",
                            span,
                            SpanEdit {
                                start: span.start as usize,
                                end: span.end as usize,
                                replacement: ";".to_string(),
                            },
                            ";".to_string(),
                        );
                        has_call_expr_mutant = true;
                    }
                }
                _ => {}
            }
        }

        // Walk children with appropriate parent context
        match stmt {
            Statement::ExpressionStatement(es) => {
                self.parent_stack.push(ParentCtx::ExpressionStatement);
                self.visit_expression(&es.expression);
                self.parent_stack.pop();
            }
            Statement::IfStatement(ifs) => {
                self.parent_stack.push(ParentCtx::IfTest);
                self.visit_expression(&ifs.test);
                self.parent_stack.pop();

                self.parent_stack.push(ParentCtx::Other);
                self.visit_statement(&ifs.consequent);
                if let Some(alt) = &ifs.alternate {
                    self.visit_statement(alt);
                }
                self.parent_stack.pop();
            }
            Statement::WhileStatement(ws) => {
                self.parent_stack.push(ParentCtx::LoopTest);
                self.visit_expression(&ws.test);
                self.parent_stack.pop();

                self.parent_stack.push(ParentCtx::Other);
                self.visit_statement(&ws.body);
                self.parent_stack.pop();
            }
            Statement::DoWhileStatement(dws) => {
                self.parent_stack.push(ParentCtx::Other);
                self.visit_statement(&dws.body);
                self.parent_stack.pop();

                self.parent_stack.push(ParentCtx::LoopTest);
                self.visit_expression(&dws.test);
                self.parent_stack.pop();
            }
            Statement::ForStatement(fs) => {
                self.parent_stack.push(ParentCtx::Other);
                if let Some(init) = &fs.init {
                    self.visit_for_statement_init(init);
                }
                self.parent_stack.pop();

                if let Some(test) = &fs.test {
                    self.parent_stack.push(ParentCtx::LoopTest);
                    self.visit_expression(test);
                    self.parent_stack.pop();
                }

                self.parent_stack.push(ParentCtx::Other);
                if let Some(update) = &fs.update {
                    self.visit_expression(update);
                }
                self.visit_statement(&fs.body);
                self.parent_stack.pop();
            }
            Statement::ExportDeclaration(ed) => {
                self.parent_stack.push(ParentCtx::ImportOrExport);
                self.visit_declaration(&ed.declaration);
                self.parent_stack.pop();
            }
            Statement::ExportDefaultDeclaration(ed) => {
                self.parent_stack.push(ParentCtx::ImportOrExport);
                walk::walk_export_default_declaration(self, ed);
                self.parent_stack.pop();
            }
            _ => {
                self.parent_stack.push(ParentCtx::Other);
                walk::walk_statement(self, stmt);
                self.parent_stack.pop();
            }
        }

        if has_call_expr_mutant {
            self.apply_call_expr_filter(subtree_start, (span.start as usize, span.end as usize));
        }

        if pushed_placer {
            self.pop_placer();
        }
    }

    fn visit_function_body(&mut self, body: &FunctionBody<'a>) {
        let span = body.span;
        let node_line = self.loc(span).start.line;
        self.process_directives_up_to(span.start as usize, node_line);
        if !self.overlaps_mutate_ranges(span) {
            return;
        }

        // In OXC, FunctionBody is distinct from BlockStatement, but in Babel it IS a BlockStatement!
        let is_brace_block = self.source.as_bytes().get(span.start as usize) == Some(&b'{');
        if is_brace_block {
            self.push_placer(span, PlacerKind::Statement { is_block: true }, None);
            if !body.statements.is_empty() {
                let skip_ctor = match self.parent_stack.last() {
                    Some(ParentCtx::ConstructorMethod {
                        has_ts_param_prop,
                        class_has_init_prop,
                    }) => {
                        if *has_ts_param_prop || *class_has_init_prop {
                            struct SuperFinder {
                                found: bool,
                            }
                            impl<'b> Visit<'b> for SuperFinder {
                                fn visit_call_expression(&mut self, it: &CallExpression<'b>) {
                                    if matches!(it.callee, Expression::Super(_)) {
                                        self.found = true;
                                        return;
                                    }
                                    if !self.found {
                                        walk::walk_call_expression(self, it);
                                    }
                                }
                            }
                            let mut f = SuperFinder { found: false };
                            f.visit_function_body(body);
                            f.found
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if !skip_ctor {
                    self.add_mutant(
                        "BlockStatement",
                        span,
                        SpanEdit {
                            start: span.start as usize,
                            end: span.end as usize,
                            replacement: "{}".to_string(),
                        },
                        "{}".to_string(),
                    );
                }
            }
            self.parent_stack.push(ParentCtx::Other);
            walk::walk_function_body(self, body);
            self.parent_stack.pop();
            self.pop_placer();
        } else {
            // Concise arrow function body (expression)
            walk::walk_function_body(self, body);
        }
    }

    fn visit_switch_case(&mut self, case: &SwitchCase<'a>) {
        let span = case.span;
        let node_line = self.loc(span).start.line;
        self.process_directives_up_to(span.start as usize, node_line);
        if !self.overlaps_mutate_ranges(span) {
            return;
        }

        // Find the `:` right after `case <test>` or `default`
        let search_from = case
            .test
            .as_ref()
            .map(|t| t.span().end as usize)
            .unwrap_or(span.start as usize);
        let colon_end = self.source[search_from..span.end as usize]
            .find(':')
            .map(|rel| search_from + rel + 1)
            .unwrap_or(search_from);

        self.push_placer(span, PlacerKind::SwitchCase { colon_end }, None);

        // ConditionalExpression (#7): non-empty SwitchCase -> empty consequent
        if !case.consequent.is_empty() {
            let first_start = case.consequent.first().unwrap().span().start as usize;
            let last_end = case.consequent.last().unwrap().span().end as usize;
            let edit = SpanEdit {
                start: first_start,
                end: last_end,
                replacement: String::new(),
            };
            let repl = self.source[span.start as usize..colon_end].to_string();
            self.add_mutant("ConditionalExpression", span, edit, repl);
        }

        self.parent_stack.push(ParentCtx::Other);
        walk::walk_switch_case(self, case);
        self.parent_stack.pop();

        self.pop_placer();
    }

    fn visit_class_body(&mut self, body: &ClassBody<'a>) {
        let has_init_prop = body.body.iter().any(|el| match el {
            ClassElement::PropertyDefinition(p) => p.value.is_some(),
            _ => false,
        });
        if has_init_prop {
            self.parent_stack.push(ParentCtx::ClassBodyWithInitializedProp);
        } else {
            self.parent_stack.push(ParentCtx::Other);
        }
        walk::walk_class_body(self, body);
        self.parent_stack.pop();
    }

    fn visit_method_definition(&mut self, method: &MethodDefinition<'a>) {
        if method.kind == MethodDefinitionKind::Constructor {
            let class_has_init_prop = matches!(
                self.parent_stack.last(),
                Some(ParentCtx::ClassBodyWithInitializedProp)
            );
            let has_ts_param_prop = method
                .value
                .params
                .items
                .iter()
                .any(|p| p.accessibility.is_some() || p.readonly || p.r#override);
            self.parent_stack.push(ParentCtx::ConstructorMethod {
                has_ts_param_prop,
                class_has_init_prop,
            });
            if let Some(body) = &method.value.body {
                self.visit_function_body(body);
            }
            self.parent_stack.pop();
        } else {
            self.parent_stack.push(ParentCtx::Other);
            walk::walk_method_definition(self, method);
            self.parent_stack.pop();
        }
    }

    fn visit_property_definition(&mut self, prop: &PropertyDefinition<'a>) {
        // Key is skipped for StringLiteral mutator
        self.parent_stack.push(ParentCtx::ClassPropertyKey);
        self.visit_property_key(&prop.key);
        self.parent_stack.pop();

        if let Some(val) = &prop.value {
            let is_angular_call = self.ignorers.angular_enabled && is_angular_signal_call(val);
            if is_angular_call {
                self.parent_stack.push(ParentCtx::AngularPropertyCall);
                self.visit_expression(val);
                self.parent_stack.pop();
            } else {
                self.parent_stack.push(ParentCtx::Other);
                self.visit_expression(val);
                self.parent_stack.pop();
            }
        }
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        let var_name = match &decl.id {
            BindingPattern::BindingIdentifier(id) => Some(id.name.to_string()),
            _ => None,
        };
        self.parent_stack.push(ParentCtx::Other);
        self.visit_binding_pattern(&decl.id);
        self.parent_stack.pop();

        if let Some(init) = &decl.init {
            self.parent_stack.push(ParentCtx::VariableDeclaratorInit(var_name));
            self.visit_expression(init);
            self.parent_stack.pop();
        }
    }

    fn visit_object_property(&mut self, prop: &ObjectProperty<'a>) {
        let key_name = match &prop.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
            _ => None,
        };
        let in_var_decl = self.is_in_var_decl();

        if !prop.shorthand {
            self.parent_stack.push(ParentCtx::ObjectPropertyKey);
            self.visit_property_key(&prop.key);
            self.parent_stack.pop();
        }

        self.parent_stack.push(ParentCtx::ObjectPropertyValue {
            key_name,
            in_var_decl,
        });
        self.visit_expression(&prop.value);
        self.parent_stack.pop();
    }

    fn visit_decorator(&mut self, _it: &Decorator<'a>) {
        // StrykerJS skips decorators completely
    }

    fn visit_ts_type(&mut self, _it: &TSType<'a>) {
        // Skip all TypeScript type nodes
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {
        // Skip type annotations
    }

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}
    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_jsx_attribute(&mut self, attr: &JSXAttribute<'a>) {
        if let Some(val) = &attr.value {
            match val {
                JSXAttributeValue::StringLiteral(_) => {
                    // StringLiteral mutator excludes JSXAttribute string values
                }
                _ => {
                    self.parent_stack.push(ParentCtx::Other);
                    self.visit_jsx_attribute_value(val);
                    self.parent_stack.pop();
                }
            }
        }
    }

    fn visit_expression(&mut self, expr: &Expression<'a>) {
        let span = expr.span();
        let node_line = self.loc(span).start.line;
        self.process_directives_up_to(span.start as usize, node_line);

        // Skip `TSAsExpression` / `TSSatisfiesExpression`? Wait: StrykerJS skips TSAsExpression!
        if matches!(expr, Expression::TSAsExpression(_)) {
            return;
        }

        if !self.overlaps_mutate_ranges(span) {
            return;
        }

        // Check Angular ignorer on ObjectExpression inside angular calls
        let ang_msg = self.check_angular_ignore(expr);
        self.ignorers.enter_span(span.end as usize, ang_msg);

        let is_expr_stmt_root = matches!(
            self.parent_stack.last(),
            Some(ParentCtx::ExpressionStatement)
        );
        let (anonymous_name, anon_id) = self.anonymous_info(expr);
        let pushed_placer = if self.can_place_expression(expr) {
            self.push_placer(
                span,
                PlacerKind::Expression {
                    is_expr_stmt_root,
                    anonymous_name,
                },
                anon_id,
            );
            true
        } else {
            false
        };

        let subtree_start = self.mutants.len();
        let is_call_expr_in_expr_ctx =
            self.is_expression_context && matches!(expr, Expression::CallExpression(_));

        // Run all expression-level mutators on this node
        self.emit_expression_mutators(expr);

        // Recurse into children with exact parent context
        match expr {
            Expression::LogicalExpression(log) => {
                self.parent_stack.push(ParentCtx::LogicalExpr(log.operator));
                self.visit_expression(&log.left);
                self.visit_expression(&log.right);
                self.parent_stack.pop();
            }
            Expression::UnaryExpression(u) if u.operator == UnaryOperator::Delete => {
                self.parent_stack.push(ParentCtx::DeleteArg);
                self.visit_expression(&u.argument);
                self.parent_stack.pop();
            }
            Expression::AssignmentExpression(a) => {
                self.parent_stack.push(ParentCtx::AssignmentLhs);
                self.visit_assignment_target(&a.left);
                self.parent_stack.pop();

                self.parent_stack.push(ParentCtx::Other);
                self.visit_expression(&a.right);
                self.parent_stack.pop();
            }
            Expression::UpdateExpression(u) => {
                self.parent_stack.push(ParentCtx::UpdateArg);
                self.visit_simple_assignment_target(&u.argument);
                self.parent_stack.pop();
            }
            Expression::TaggedTemplateExpression(tt) => {
                self.parent_stack.push(ParentCtx::TaggedTemplate);
                self.visit_expression(&tt.tag);
                self.visit_template_literal(&tt.quasi);
                self.parent_stack.pop();
            }
            Expression::StaticMemberExpression(sm) => {
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&sm.object);
                self.parent_stack.pop();
            }
            Expression::ComputedMemberExpression(cm) => {
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&cm.object);
                self.parent_stack.pop();

                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: true,
                });
                self.visit_expression(&cm.expression);
                self.parent_stack.pop();
            }
            Expression::PrivateFieldExpression(pf) => {
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&pf.object);
                self.parent_stack.pop();
            }
            Expression::TSNonNullExpression(nn) => {
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&nn.expression);
                self.parent_stack.pop();
            }
            Expression::CallExpression(call) => {
                let is_req_or_sym = matches!(
                    &call.callee,
                    Expression::Identifier(id) if id.name == "require" || id.name == "Symbol"
                );
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&call.callee);
                self.parent_stack.pop();

                let arg_ctx = if is_req_or_sym {
                    ParentCtx::RequireOrSymbolCall
                } else if matches!(self.parent_stack.last(), Some(ParentCtx::AngularPropertyCall)) {
                    ParentCtx::AngularPropertyCall
                } else {
                    ParentCtx::Other
                };
                self.parent_stack.push(arg_ctx);
                for arg in &call.arguments {
                    self.visit_argument(arg);
                }
                self.parent_stack.pop();
            }
            Expression::NewExpression(ne) => {
                let is_regexp = matches!(
                    &ne.callee,
                    Expression::Identifier(id) if id.name == "RegExp"
                );
                self.parent_stack.push(ParentCtx::Other);
                self.visit_expression(&ne.callee);
                self.parent_stack.pop();

                let flags = if is_regexp {
                    ne.arguments.get(1).and_then(|a| match a {
                        Argument::StringLiteral(s) => s.value.as_str().map(|v| v.to_string()),
                        _ => None,
                    })
                } else {
                    None
                };

                for (i, arg) in ne.arguments.iter().enumerate() {
                    if is_regexp && i == 0 {
                        self.parent_stack.push(ParentCtx::NewRegExpFirstArg {
                            flags: flags.clone(),
                        });
                        self.visit_argument(arg);
                        self.parent_stack.pop();
                    } else {
                        self.parent_stack.push(ParentCtx::Other);
                        self.visit_argument(arg);
                        self.parent_stack.pop();
                    }
                }
            }
            Expression::ImportExpression(ie) => {
                // Skip string literal inside dynamic `import("...")`
                self.parent_stack.push(ParentCtx::ImportOrExport);
                self.visit_expression(&ie.source);
                self.parent_stack.pop();
            }
            Expression::ChainExpression(chain) => {
                // ChainExpression wraps optional chains (`a?.b?.()`); visit inner element
                self.visit_chain_element(&chain.expression);
            }
            _ => {
                self.parent_stack.push(ParentCtx::Other);
                walk::walk_expression(self, expr);
                self.parent_stack.pop();
            }
        }

        if is_call_expr_in_expr_ctx {
            self.apply_call_expr_filter(subtree_start, (span.start as usize, span.end as usize));
        }

        if pushed_placer {
            self.pop_placer();
        }
        self.ignorers.leave_span(span.end as usize);
    }

    fn visit_chain_element(&mut self, el: &ChainElement<'a>) {
        // Optional chaining mutations on inner chain elements!
        match el {
            ChainElement::StaticMemberExpression(sm) => {
                if sm.optional {
                    if let Some((os, oe)) = self.find_op_span(
                        sm.object.span().end as usize,
                        sm.property.span.start as usize,
                        "?.",
                    ) {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: ".".to_string(),
                        };
                        let raw = &self.source[sm.span.start as usize..sm.span.end as usize];
                        let repl = apply_single_edit(raw, sm.span.start as usize, &edit);
                        self.add_mutant("OptionalChaining", sm.span, edit, repl);
                    }
                }
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&sm.object);
                self.parent_stack.pop();
            }
            ChainElement::ComputedMemberExpression(cm) => {
                if cm.optional {
                    if let Some((os, oe)) = self.find_op_span(
                        cm.object.span().end as usize,
                        cm.expression.span().start as usize,
                        "?.",
                    ) {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: String::new(),
                        };
                        let raw = &self.source[cm.span.start as usize..cm.span.end as usize];
                        let repl = apply_single_edit(raw, cm.span.start as usize, &edit);
                        self.add_mutant("OptionalChaining", cm.span, edit, repl);
                    }
                }
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&cm.object);
                self.parent_stack.pop();
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: true,
                });
                self.visit_expression(&cm.expression);
                self.parent_stack.pop();
            }
            ChainElement::PrivateFieldExpression(pf) => {
                if pf.optional {
                    if let Some((os, oe)) = self.find_op_span(
                        pf.object.span().end as usize,
                        pf.field.span.start as usize,
                        "?.",
                    ) {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: ".".to_string(),
                        };
                        let raw = &self.source[pf.span.start as usize..pf.span.end as usize];
                        let repl = apply_single_edit(raw, pf.span.start as usize, &edit);
                        self.add_mutant("OptionalChaining", pf.span, edit, repl);
                    }
                }
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&pf.object);
                self.parent_stack.pop();
            }
            ChainElement::CallExpression(call) => {
                if call.optional {
                    if let Some((os, oe)) = self.find_op_span(
                        call.callee.span().end as usize,
                        call.span.end as usize,
                        "?.",
                    ) {
                        let edit = SpanEdit {
                            start: os,
                            end: oe,
                            replacement: String::new(),
                        };
                        let raw = &self.source[call.span.start as usize..call.span.end as usize];
                        let repl = apply_single_edit(raw, call.span.start as usize, &edit);
                        self.add_mutant("OptionalChaining", call.span, edit, repl);
                    }
                }
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&call.callee);
                self.parent_stack.pop();
                self.parent_stack.push(ParentCtx::Other);
                for arg in &call.arguments {
                    self.visit_argument(arg);
                }
                self.parent_stack.pop();
            }
            ChainElement::TSNonNullExpression(nn) => {
                self.parent_stack.push(ParentCtx::ChainParent {
                    is_computed_prop: false,
                });
                self.visit_expression(&nn.expression);
                self.parent_stack.pop();
            }
        }
    }
}

fn is_angular_signal_call(expr: &Expression<'_>) -> bool {
    let Expression::CallExpression(call) = expr else {
        return false;
    };
    const DIRECT: &[&str] = &[
        "input",
        "model",
        "output",
        "contentChild",
        "contentChildren",
        "viewChild",
        "viewChildren",
    ];
    match &call.callee {
        Expression::Identifier(id) => DIRECT.contains(&id.name.as_str()),
        Expression::StaticMemberExpression(sm) => {
            sm.property.name == "required"
                && matches!(&sm.object, Expression::Identifier(id) if DIRECT.contains(&id.name.as_str()))
        }
        _ => false,
    }
}
