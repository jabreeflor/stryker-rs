use anyhow::{Context, Result};
use globset::{Glob, GlobBuilder, GlobMatcher};
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use stryker_api::{Location, MutationTestReport, Position, StrykerConfig};
use walkdir::WalkDir;

pub const ALWAYS_IGNORE: &[&str] = &[
    "node_modules",
    ".git",
    "*.tsbuildinfo",
    "stryker.log",
    ".next",
    ".nuxt",
    ".svelte-kit",
    "target",
];

#[derive(Debug, Clone)]
pub struct ProjectFile {
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub original_content: Option<String>,
    pub current_content: Option<String>,
    pub mutate: bool,
    pub mutate_ranges: Option<Vec<Location>>,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub files: BTreeMap<String, ProjectFile>,
    pub files_to_mutate: Vec<String>,
    pub test_files: Option<Vec<String>>,
    pub incremental_report: Option<MutationTestReport>,
}

impl Project {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

struct CompiledPattern {
    negated: bool,
    matcher: GlobMatcher,
    range: Option<Location>,
}

fn mutate_range_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(.*?):(\d+)(?::(\d+))?-(\d+)(?::(\d+))?$").expect("valid range regex")
    })
}

fn compile_glob(pattern: &str) -> Result<GlobMatcher> {
    let normalized = pattern.trim_start_matches("./").trim_start_matches('/');
    let glob = GlobBuilder::new(normalized)
        .literal_separator(false)
        .case_insensitive(false)
        .build()
        .or_else(|_| Glob::new(normalized))
        .with_context(|| format!("Invalid glob pattern: {pattern}"))?;
    Ok(glob.compile_matcher())
}

fn compile_patterns(patterns: &[String], parse_ranges: bool) -> Result<Vec<CompiledPattern>> {
    let mut out = Vec::with_capacity(patterns.len());
    for raw in patterns {
        let (negated, rest) = if let Some(stripped) = raw.strip_prefix('!') {
            (true, stripped)
        } else {
            (false, raw.as_str())
        };

        let (pat_str, range) = if parse_ranges && !negated {
            if let Some(caps) = mutate_range_re().captures(rest) {
                let file_pat = caps.get(1).unwrap().as_str();
                let start_line: usize = caps.get(2).unwrap().as_str().parse().unwrap_or(1);
                let start_col: usize = caps
                    .get(3)
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(0);
                let end_line: usize = caps.get(4).unwrap().as_str().parse().unwrap_or(1);
                let end_col: usize = caps
                    .get(5)
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(usize::MAX / 2);
                let loc = Location {
                    start: Position {
                        line: start_line.saturating_sub(1),
                        column: start_col,
                    },
                    end: Position {
                        line: end_line.saturating_sub(1),
                        column: end_col,
                    },
                };
                (file_pat, Some(loc))
            } else {
                (rest, None)
            }
        } else {
            (rest, None)
        };

        out.push(CompiledPattern {
            negated,
            matcher: compile_glob(pat_str)?,
            range,
        });
    }
    Ok(out)
}

fn matches_pattern_list(rel_path: &str, patterns: &[CompiledPattern]) -> (bool, Option<Vec<Location>>) {
    let mut matched = false;
    let mut ranges: Vec<Location> = Vec::new();
    let mut has_full_match = false;

    for p in patterns {
        if p.matcher.is_match(rel_path) {
            if p.negated {
                matched = false;
                ranges.clear();
                has_full_match = false;
            } else {
                matched = true;
                match p.range {
                    Some(r) => ranges.push(r),
                    None => has_full_match = true,
                }
            }
        }
    }

    if !matched {
        (false, None)
    } else if has_full_match || ranges.is_empty() {
        (true, None)
    } else {
        (true, Some(ranges))
    }
}

fn normalize_rel_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn read_project(cwd: &Path, config: &StrykerConfig) -> Result<Project> {
    let mut ignore_raw: Vec<String> = ALWAYS_IGNORE.iter().map(|s| s.to_string()).collect();
    ignore_raw.push(config.temp_dir_name.clone());
    ignore_raw.push(format!("{}/**", config.temp_dir_name));
    ignore_raw.push(config.incremental_file.clone());
    ignore_raw.push(config.html_reporter.file_name.clone());
    ignore_raw.push(config.json_reporter.file_name.clone());
    ignore_raw.extend(config.ignore_patterns.iter().cloned());

    let ignore_patterns = compile_patterns(&ignore_raw, false)?;
    let mutate_patterns = compile_patterns(&config.mutate, true)?;
    let test_file_patterns = if config.test_files.is_empty() {
        None
    } else {
        Some(compile_patterns(&config.test_files, false)?)
    };

    let mut files: BTreeMap<String, ProjectFile> = BTreeMap::new();
    let mut files_to_mutate: Vec<String> = Vec::new();
    let mut matched_test_files: Vec<String> = Vec::new();

    let walker = WalkDir::new(cwd).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let Ok(rel) = entry.path().strip_prefix(cwd) else {
            return true;
        };
        let rel_str = normalize_rel_path(rel);
        let name = entry.file_name().to_string_lossy();
        if entry.file_type().is_dir() {
            if name == "node_modules"
                || name == ".git"
                || name == config.temp_dir_name
                || name == ".next"
                || name == ".nuxt"
                || name == ".svelte-kit"
                || name == "target"
            {
                return false;
            }
        }
        // Check ignore patterns for directories only if no negated patterns exist
        let has_negated = ignore_patterns.iter().any(|p| p.negated);
        if entry.file_type().is_dir() && !has_negated {
            let (ignored, _) = matches_pattern_list(&rel_str, &ignore_patterns);
            if ignored {
                return false;
            }
        }
        true
    });

    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(cwd) else {
            continue;
        };
        let rel_str = normalize_rel_path(rel);
        let (is_ignored, _) = matches_pattern_list(&rel_str, &ignore_patterns);
        if is_ignored {
            continue;
        }

        let (should_mutate, mutate_ranges) = matches_pattern_list(&rel_str, &mutate_patterns);
        let original_content = if should_mutate {
            match std::fs::read_to_string(entry.path()) {
                Ok(c) => Some(c),
                Err(_) => None, // skip binary files
            }
        } else {
            None
        };

        let effective_mutate = should_mutate && original_content.is_some();
        if effective_mutate {
            files_to_mutate.push(rel_str.clone());
        }

        if let Some(ref tf_pats) = test_file_patterns {
            let (is_test, _) = matches_pattern_list(&rel_str, tf_pats);
            if is_test {
                matched_test_files.push(rel_str.clone());
            }
        }

        files.insert(
            rel_str.clone(),
            ProjectFile {
                relative_path: rel_str,
                absolute_path: entry.path().to_path_buf(),
                original_content,
                current_content: None,
                mutate: effective_mutate,
                mutate_ranges,
            },
        );
    }

    // Read incremental report if enabled and exists
    let incremental_report = if config.incremental {
        let inc_path = cwd.join(&config.incremental_file);
        if inc_path.is_file() {
            match std::fs::read_to_string(&inc_path)
                .ok()
                .and_then(|s| serde_json::from_str::<MutationTestReport>(&s).ok())
            {
                Some(report) => Some(report),
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let test_files = if test_file_patterns.is_some() {
        Some(matched_test_files)
    } else {
        None
    };

    Ok(Project {
        root: cwd.to_path_buf(),
        files,
        files_to_mutate,
        test_files,
        incremental_report,
    })
}

/// Helper to build a map from original file contents for report generation.
pub fn original_sources_map(project: &Project) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (rel, f) in &project.files {
        if let Some(ref src) = f.original_content {
            map.insert(rel.clone(), src.clone());
        }
    }
    map
}
