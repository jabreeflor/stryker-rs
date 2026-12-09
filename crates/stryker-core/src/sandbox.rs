use crate::project::Project;
use anyhow::{Context, Result};
use globset::{Glob, GlobMatcher};
use rand::Rng;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use stryker_api::{DisableTypeChecks, StrykerConfig};
use stryker_instrumenter::disable_type_checks::disable_type_checks;
use walkdir::WalkDir;

pub struct Sandbox {
    pub root: PathBuf,
    pub working_directory: PathBuf,
    pub temp_dir: PathBuf,
    pub backup_directory: Option<PathBuf>,
    pub in_place: bool,
    pub clean_temp_dir: stryker_api::CleanTempDir,
    pub file_map: HashMap<String, PathBuf>,
    pub disable_type_checks_files: std::collections::HashSet<String>,
    cleaned: bool,
}

impl Sandbox {
    /// Creates the sandbox (or sets up in-place backup), applies `DisableTypeChecks`
    /// and `TSConfigPreprocessor`, writes files in parallel, symlinks `node_modules`,
    /// and executes `buildCommand` if configured.
    pub fn init(project: &mut Project, config: &StrykerConfig) -> Result<Self> {
        let root = project.root.clone();
        let temp_dir = root.join(&config.temp_dir_name);
        std::fs::create_dir_all(&temp_dir)
            .with_context(|| format!("Failed to create temp dir {}", temp_dir.display()))?;

        let suffix: u32 = rand::thread_rng().gen_range(100_000..999_999);
        let (working_directory, backup_directory) = if config.in_place {
            let backup = temp_dir.join(format!("backup-{suffix}"));
            std::fs::create_dir_all(&backup)?;
            (root.clone(), Some(backup))
        } else {
            let wd = temp_dir.join(format!("sandbox-{suffix}"));
            std::fs::create_dir_all(&wd)?;
            (wd, None)
        };

        // 1. DisableTypeChecksPreprocessor (parallel)
        let dtc_matcher = build_disable_type_checks_matcher(&config.disable_type_checks);
        let mut disable_type_checks_files = std::collections::HashSet::new();
        if let Some(matcher) = dtc_matcher {
            let targets: Vec<String> = project
                .files
                .iter()
                .filter(|(rel, f)| {
                    (f.current_content.is_some() || f.mutate) && matcher.matches(rel)
                })
                .map(|(rel, _)| rel.clone())
                .collect();

            let processed: Vec<(String, String)> = targets
                .par_iter()
                .filter_map(|rel| {
                    let f = project.files.get(rel)?;
                    let src = f.current_content.as_deref().or(f.original_content.as_deref())?;
                    Some((rel.clone(), disable_type_checks(rel, src)))
                })
                .collect();

            for (rel, content) in processed {
                disable_type_checks_files.insert(rel.clone());
                if let Some(f) = project.files.get_mut(&rel) {
                    f.current_content = Some(content);
                }
            }
        }

        // 2. TSConfigPreprocessor (when not inPlace)
        if !config.in_place {
            preprocess_tsconfig(project, &config.tsconfig_file);
        }

        // 3. Fill sandbox in parallel
        let mut file_map = HashMap::with_capacity(project.files.len());
        if config.in_place {
            let backup_dir = backup_directory.as_ref().unwrap();
            let modified: Vec<(&String, &crate::project::ProjectFile)> = project
                .files
                .iter()
                .filter(|(_, f)| f.current_content.is_some())
                .collect();

            for (rel, f) in &project.files {
                file_map.insert(rel.clone(), f.absolute_path.clone());
            }

            modified.par_iter().try_for_each(|(rel, f)| -> Result<()> {
                let backup_path = backup_dir.join(rel);
                if let Some(parent) = backup_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&f.absolute_path, &backup_path)?;
                if let Some(ref content) = f.current_content {
                    std::fs::write(&f.absolute_path, content)?;
                }
                Ok(())
            })?;
        } else {
            // Collect unique parent directories first so parallel writes don't race on mkdir
            let mut dirs = std::collections::HashSet::new();
            for rel in project.files.keys() {
                let dest = working_directory.join(rel);
                if let Some(parent) = dest.parent() {
                    dirs.insert(parent.to_path_buf());
                }
                file_map.insert(rel.clone(), dest);
            }
            for d in dirs {
                std::fs::create_dir_all(&d)?;
            }

            let items: Vec<(&String, &crate::project::ProjectFile)> =
                project.files.iter().collect();
            items.par_iter().try_for_each(|(rel, f)| -> Result<()> {
                let dest = working_directory.join(rel);
                if let Some(ref content) = f.current_content {
                    std::fs::write(&dest, content)?;
                } else {
                    // Hardlink if on same filesystem for blazing speed, fallback to copy
                    if std::fs::hard_link(&f.absolute_path, &dest).is_err() {
                        std::fs::copy(&f.absolute_path, &dest)?;
                    }
                }
                Ok(())
            })?;
        }

        // 4. Symlink `node_modules` (including nested monorepo `node_modules`)
        if config.symlink_node_modules && !config.in_place {
            symlink_node_modules(&root, &working_directory, &config.temp_dir_name)?;
        }

        // 5. Run `buildCommand` if configured
        if let Some(ref cmd) = config.build_command {
            let status = run_shell_command(cmd, &working_directory)?;
            if !status.success() {
                anyhow::bail!("buildCommand `{cmd}` failed with exit code {:?}", status.code());
            }
        }

        Ok(Self {
            root,
            working_directory,
            temp_dir,
            backup_directory,
            in_place: config.in_place,
            clean_temp_dir: config.clean_temp_dir.clone(),
            file_map,
            disable_type_checks_files,
            cleaned: false,
        })
    }

    pub fn sandbox_file_for(&self, rel_path: &str) -> String {
        self.file_map
            .get(rel_path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.working_directory.join(rel_path).to_string_lossy().into_owned())
    }

    pub fn original_file_for(&self, sandbox_or_abs: &str) -> String {
        let p = Path::new(sandbox_or_abs);
        if let Ok(rel) = p.strip_prefix(&self.working_directory) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        if let Ok(rel) = p.strip_prefix(&self.root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        sandbox_or_abs.replace('\\', "/")
    }

    pub fn was_type_check_disabled(&self, rel_path: &str) -> bool {
        self.disable_type_checks_files.contains(rel_path)
    }

    /// Dispose sandbox (restore backup if `inPlace`, remove temp dir according to `cleanTempDir`).
    pub fn dispose(&mut self, succeeded: bool) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;

        if self.in_place {
            if let Some(ref backup_dir) = self.backup_directory {
                for entry in WalkDir::new(backup_dir).into_iter().filter_map(|e| e.ok()) {
                    if entry.file_type().is_file() {
                        if let Ok(rel) = entry.path().strip_prefix(backup_dir) {
                            let orig = self.root.join(rel);
                            let _ = std::fs::copy(entry.path(), orig);
                        }
                    }
                }
                let _ = std::fs::remove_dir_all(backup_dir);
            }
        } else if self.clean_temp_dir.is_always()
            || (succeeded && self.clean_temp_dir.should_clean_on_success())
        {
            let _ = std::fs::remove_dir_all(&self.working_directory);
            // Also remove `.stryker-tmp` if empty
            if let Ok(mut rd) = std::fs::read_dir(&self.temp_dir) {
                if rd.next().is_none() {
                    let _ = std::fs::remove_dir(&self.temp_dir);
                }
            }
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.dispose(false);
    }
}

enum DtcMatcher {
    All,
    Glob(GlobMatcher),
}

impl DtcMatcher {
    fn matches(&self, rel: &str) -> bool {
        match self {
            Self::All => true,
            Self::Glob(g) => g.is_match(rel),
        }
    }
}

fn build_disable_type_checks_matcher(cfg: &DisableTypeChecks) -> Option<DtcMatcher> {
    match cfg {
        DisableTypeChecks::Bool(false) => None,
        DisableTypeChecks::Bool(true) => Some(DtcMatcher::All),
        DisableTypeChecks::Glob(pat) => Glob::new(pat)
            .ok()
            .map(|g| DtcMatcher::Glob(g.compile_matcher())),
    }
}

fn preprocess_tsconfig(project: &mut Project, tsconfig_file: &str) {
    let rel = tsconfig_file.trim_start_matches("./");
    let Some(f) = project.files.get(rel) else {
        return;
    };
    let Ok(raw) = std::fs::read_to_string(&f.absolute_path) else {
        return;
    };
    let Ok(mut json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };

    let mut changed = false;
    if let Some(obj) = json.as_object_mut() {
        for key in ["extends"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()).map(|s| s.to_string()) {
                if s.starts_with("../") {
                    obj.insert(key.to_string(), serde_json::Value::String(format!("../../{s}")));
                    changed = true;
                }
            }
        }
        for key in ["include", "exclude", "files"] {
            if let Some(arr) = obj.get_mut(key).and_then(|v| v.as_array_mut()) {
                for item in arr.iter_mut() {
                    if let Some(s) = item.as_str() {
                        if s.starts_with("../") {
                            *item = serde_json::Value::String(format!("../../{s}"));
                            changed = true;
                        }
                    }
                }
            }
        }
        if let Some(refs) = obj.get_mut("references").and_then(|v| v.as_array_mut()) {
            for r in refs.iter_mut() {
                if let Some(p) = r.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                    if p.starts_with("../") {
                        r["path"] = serde_json::Value::String(format!("../../{p}"));
                        changed = true;
                    }
                }
            }
        }
    }

    if changed {
        if let Ok(pretty) = serde_json::to_string_pretty(&json) {
            if let Some(f) = project.files.get_mut(rel) {
                f.current_content = Some(pretty);
            }
        }
    }
}

fn symlink_node_modules(root: &Path, sandbox: &Path, temp_dir_name: &str) -> Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() && !ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == ".git" || name_str == temp_dir_name || name_str == "target" {
                continue;
            }
            let path = entry.path();
            if name_str == "node_modules" {
                if let Ok(rel) = path.strip_prefix(root) {
                    let target = sandbox.join(rel);
                    if let Some(parent) = target.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if !target.exists() {
                        #[cfg(unix)]
                        {
                            let _ = std::os::unix::fs::symlink(&path, &target);
                        }
                        #[cfg(windows)]
                        {
                            let _ = std::os::windows::fs::symlink_dir(&path, &target);
                        }
                    }
                }
            } else if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

fn run_shell_command(cmd: &str, cwd: &Path) -> Result<std::process::ExitStatus> {
    #[cfg(unix)]
    let status = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("Failed to run buildCommand `{cmd}`"))?;
    #[cfg(windows)]
    let status = Command::new("cmd")
        .arg("/C")
        .arg(cmd)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("Failed to run buildCommand `{cmd}`"))?;
    Ok(status)
}
