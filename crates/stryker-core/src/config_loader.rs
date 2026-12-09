use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use stryker_api::StrykerConfig;

pub const SUPPORTED_CONFIG_FILES: &[&str] = &[
    "stryker.config.json",
    "stryker.conf.json",
    ".stryker.config.json",
    ".stryker.conf.json",
    "stryker.config.mjs",
    "stryker.conf.mjs",
    ".stryker.config.mjs",
    ".stryker.conf.mjs",
    "stryker.config.js",
    "stryker.conf.js",
    ".stryker.config.js",
    ".stryker.conf.js",
    "stryker.config.cjs",
    "stryker.conf.cjs",
    ".stryker.config.cjs",
    ".stryker.conf.cjs",
];

pub fn find_config_file(cwd: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        });
    }
    for name in SUPPORTED_CONFIG_FILES {
        let candidate = cwd.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn load_config(
    cwd: &Path,
    explicit_file: Option<&Path>,
    cli_overrides: Option<Value>,
) -> Result<(StrykerConfig, Option<PathBuf>)> {
    let config_path = find_config_file(cwd, explicit_file);
    let mut base_value = serde_json::to_value(StrykerConfig::default())?;

    if let Some(ref path) = config_path {
        let file_val = read_config_value(path)?;
        deep_merge(&mut base_value, file_val);
    }

    if let Some(overrides) = cli_overrides {
        deep_merge(&mut base_value, overrides);
    }

    let config: StrykerConfig =
        serde_json::from_value(base_value).context("Invalid Stryker configuration")?;
    Ok((config, config_path))
}

fn read_config_value(path: &Path) -> Result<Value> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "json" {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file {}", path.display()))?;
        let val: Value = serde_json::from_str(&content)
            .with_context(|| format!("Invalid JSON in {}", path.display()))?;
        return Ok(val);
    }

    // Load `.js` / `.mjs` / `.cjs` config via Node so JS config files work transparently
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let script = r#"
import { pathToFileURL } from 'node:url';
const mod = await import(pathToFileURL(process.argv[1]).href);
const cfg = mod.default ?? mod;
const resolved = typeof cfg === 'function' ? await cfg() : cfg;
process.stdout.write(JSON.stringify(resolved));
"#;
    let output = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .arg(&abs)
        .output()
        .with_context(|| format!("Failed to execute node to load JS config {}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("Failed to load JS config {}: {}", path.display(), stderr);
    }

    let val: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("JS config {} did not export valid JSON", path.display()))?;
    Ok(val)
}

pub fn deep_merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                if v.is_null() {
                    continue;
                }
                match base_map.get_mut(&k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (base_slot, overlay_val) => {
            *base_slot = overlay_val;
        }
    }
}
