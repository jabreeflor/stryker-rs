pub mod directives;
pub mod disable_type_checks;
pub mod embedded;
pub mod header;
pub mod line_index;
pub mod regex_mutator;
pub mod transformer;

use embedded::{
    extract_html_scripts, extract_svelte_scripts, splice_embedded_scripts, ScriptFormat,
};
use header::{build_header, prepend_header};
use oxc::span::SourceType;
use rayon::prelude::*;
use std::collections::HashSet;
use stryker_api::{Location, Mutant, Position};
use thiserror::Error;
use transformer::{analyze_script, AnalyzeOptions, ScriptPlan};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AstFormat {
    Js,
    Ts,
    Tsx,
    Html,
    Svelte,
}

pub fn detect_format(file_name: &str) -> Option<AstFormat> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".tsx") {
        Some(AstFormat::Tsx)
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        Some(AstFormat::Ts)
    } else if lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
    {
        Some(AstFormat::Js)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".vue") {
        Some(AstFormat::Html)
    } else if lower.ends_with(".svelte") {
        Some(AstFormat::Svelte)
    } else {
        None
    }
}

fn source_type_for_file(file_name: &str, format: AstFormat) -> SourceType {
    match format {
        AstFormat::Js => {
            let lower = file_name.to_ascii_lowercase();
            let st = if lower.ends_with(".cjs") {
                SourceType::cjs()
            } else {
                SourceType::mjs()
            };
            st.with_jsx(true)
        }
        AstFormat::Ts => SourceType::ts(),
        AstFormat::Tsx => SourceType::tsx(),
        AstFormat::Html | AstFormat::Svelte => SourceType::mjs(),
    }
}

fn source_type_for_script_format(fmt: ScriptFormat) -> SourceType {
    match fmt {
        ScriptFormat::Js => SourceType::mjs().with_jsx(true),
        ScriptFormat::Ts => SourceType::ts(),
        ScriptFormat::Tsx => SourceType::tsx(),
    }
}

#[derive(Debug, Clone)]
pub struct FileInput {
    pub name: String,
    pub content: String,
    pub mutate_ranges: Option<Vec<Location>>,
}

#[derive(Debug, Clone)]
pub struct FileOutput {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Default)]
pub struct InstrumenterOptions {
    pub excluded_mutations: HashSet<String>,
    pub ignorers: Vec<String>,
    pub global_namespace: Option<String>,
    pub no_header: bool,
}

#[derive(Debug, Clone)]
pub struct InstrumentResult {
    pub files: Vec<FileOutput>,
    pub mutants: Vec<Mutant>,
}

#[derive(Debug, Error)]
pub enum InstrumenterError {
    #[error("Failed to parse {file}: {message}")]
    ParseError { file: String, message: String },
}

enum FilePlan {
    Passthrough {
        name: String,
        content: String,
    },
    SingleScript {
        plan: ScriptPlan,
    },
    EmbeddedHtml {
        name: String,
        raw: String,
        scripts: Vec<(usize, usize, ScriptPlan)>,
    },
    EmbeddedSvelte {
        name: String,
        raw: String,
        scripts: Vec<(usize, usize, bool, bool, ScriptPlan)>,
    },
}

/// High-performance 3-phase parallel Stryker instrumenter powered by `oxc`.
pub struct Instrumenter {
    options: InstrumenterOptions,
}

impl Instrumenter {
    pub fn new(options: InstrumenterOptions) -> Self {
        Self { options }
    }

    pub fn instrument(&self, files: &[FileInput]) -> Result<InstrumentResult, InstrumenterError> {
        // Phase 1 (parallel): Parse & discover mutants/placements for every file
        let mut plans: Vec<FilePlan> = files
            .par_iter()
            .map(|file| self.analyze_file(file))
            .collect::<Result<Vec<_>, _>>()?;

        // Phase 2 (sequential, microseconds): Assign deterministic sequential global mutant IDs
        let mut next_id = 0usize;
        let mut all_mutants: Vec<Mutant> = Vec::new();
        for fp in &mut plans {
            match fp {
                FilePlan::Passthrough { .. } => {}
                FilePlan::SingleScript { plan } => {
                    plan.assign_global_ids(&mut next_id);
                    all_mutants.extend(plan.to_api_mutants());
                }
                FilePlan::EmbeddedHtml { scripts, .. } => {
                    for (_, _, plan) in scripts {
                        plan.assign_global_ids(&mut next_id);
                        all_mutants.extend(plan.to_api_mutants());
                    }
                }
                FilePlan::EmbeddedSvelte { scripts, .. } => {
                    for (_, _, _, _, plan) in scripts {
                        plan.assign_global_ids(&mut next_id);
                        all_mutants.extend(plan.to_api_mutants());
                    }
                }
            }
        }

        // Phase 3 (parallel): Splice instrumented code and prepend runtime headers
        let outputs: Vec<FileOutput> = plans
            .par_iter()
            .map(|fp| self.render_file(fp))
            .collect();

        Ok(InstrumentResult {
            files: outputs,
            mutants: all_mutants,
        })
    }

    fn analyze_file(&self, file: &FileInput) -> Result<FilePlan, InstrumenterError> {
        let Some(format) = detect_format(&file.name) else {
            return Ok(FilePlan::Passthrough {
                name: file.name.clone(),
                content: file.content.clone(),
            });
        };

        match format {
            AstFormat::Js | AstFormat::Ts | AstFormat::Tsx => {
                let st = source_type_for_file(&file.name, format);
                let plan = analyze_script(
                    &file.content,
                    &AnalyzeOptions {
                        file_name: &file.name,
                        source_type: st,
                        offset: Position { line: 0, column: 0 },
                        mutate_ranges: file.mutate_ranges.as_deref(),
                        excluded_mutations: &self.options.excluded_mutations,
                        ignorers: &self.options.ignorers,
                        is_expression_context: false,
                    },
                )
                .map_err(|message| InstrumenterError::ParseError {
                    file: file.name.clone(),
                    message,
                })?;
                Ok(FilePlan::SingleScript { plan })
            }
            AstFormat::Html => {
                let scripts = extract_html_scripts(&file.content);
                let mut analyzed = Vec::with_capacity(scripts.len());
                for s in scripts {
                    let body = &file.content[s.start..s.end];
                    let plan = analyze_script(
                        body,
                        &AnalyzeOptions {
                            file_name: &file.name,
                            source_type: source_type_for_script_format(s.format),
                            offset: s.offset,
                            mutate_ranges: file.mutate_ranges.as_deref(),
                            excluded_mutations: &self.options.excluded_mutations,
                            ignorers: &self.options.ignorers,
                            is_expression_context: false,
                        },
                    )
                    .map_err(|message| InstrumenterError::ParseError {
                        file: file.name.clone(),
                        message,
                    })?;
                    analyzed.push((s.start, s.end, plan));
                }
                Ok(FilePlan::EmbeddedHtml {
                    name: file.name.clone(),
                    raw: file.content.clone(),
                    scripts: analyzed,
                })
            }
            AstFormat::Svelte => {
                let scripts = extract_svelte_scripts(&file.content);
                let mut analyzed = Vec::with_capacity(scripts.len());
                for s in scripts {
                    let body = &file.content[s.start..s.end];
                    let plan = analyze_script(
                        body,
                        &AnalyzeOptions {
                            file_name: &file.name,
                            source_type: source_type_for_script_format(s.format),
                            offset: s.offset,
                            mutate_ranges: file.mutate_ranges.as_deref(),
                            excluded_mutations: &self.options.excluded_mutations,
                            ignorers: &self.options.ignorers,
                            is_expression_context: s.is_expression,
                        },
                    );
                    if let Ok(plan) = plan {
                        analyzed.push((s.start, s.end, s.is_expression, s.is_module_script, plan));
                    }
                }
                Ok(FilePlan::EmbeddedSvelte {
                    name: file.name.clone(),
                    raw: file.content.clone(),
                    scripts: analyzed,
                })
            }
        }
    }

    fn render_file(&self, fp: &FilePlan) -> FileOutput {
        match fp {
            FilePlan::Passthrough { name, content } => FileOutput {
                name: name.clone(),
                content: content.clone(),
            },
            FilePlan::SingleScript { plan } => {
                let mut code = plan.render();
                if plan.has_placed_mutants() && !self.options.no_header {
                    code = prepend_header(&code, self.options.global_namespace.as_deref());
                }
                FileOutput {
                    name: plan.file_name.clone(),
                    content: code,
                }
            }
            FilePlan::EmbeddedHtml { name, raw, scripts } => {
                let replacements: Vec<(usize, usize, String)> = scripts
                    .iter()
                    .map(|(start, end, plan)| {
                        let mut code = plan.render();
                        if plan.has_placed_mutants() && !self.options.no_header {
                            code = prepend_header(&code, self.options.global_namespace.as_deref());
                        }
                        (*start, *end, format!("\n{code}\n"))
                    })
                    .collect();
                FileOutput {
                    name: name.clone(),
                    content: splice_embedded_scripts(raw, &replacements),
                }
            }
            FilePlan::EmbeddedSvelte { name, raw, scripts } => {
                let any_placed = scripts.iter().any(|(_, _, _, _, p)| p.has_placed_mutants());
                let mut header_placed = false;
                let mut replacements: Vec<(usize, usize, String)> = Vec::new();
                for (start, end, is_expr, is_module, plan) in scripts {
                    let mut code = plan.render();
                    if *is_expr {
                        // Strip synthetic `(...);` wrapper added during expression analysis
                        let trimmed = code.trim();
                        let unwrapped = trimmed
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(");"))
                            .unwrap_or(trimmed);
                        replacements.push((*start, *end, unwrapped.to_string()));
                    } else {
                        if any_placed && *is_module && !header_placed && !self.options.no_header {
                            code = prepend_header(&code, self.options.global_namespace.as_deref());
                            header_placed = true;
                        }
                        replacements.push((*start, *end, format!("\n{code}\n")));
                    }
                }
                let mut out = splice_embedded_scripts(raw, &replacements);
                if any_placed && !header_placed && !self.options.no_header {
                    let hdr = build_header(self.options.global_namespace.as_deref());
                    out = format!("<script context=\"module\">\n{hdr}</script>\n{out}");
                }
                FileOutput {
                    name: name.clone(),
                    content: out,
                }
            }
        }
    }
}
