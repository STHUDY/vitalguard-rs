//! Daemon-managed configuration written on behalf of `vitalguard-rs-gui`.
//!
//! The GUI never writes `/etc` directly; it sends the selected protected
//! process names over IPC and the root daemon validates and atomically writes
//! this dedicated file, then hot-reloads the merged configuration.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const MAX_MANAGED_PROCESSES: usize = 200;
pub const MAX_PROCESS_PATTERN_LEN: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiConfigFile {
    pub protection: GuiProtectionConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiProtectionConfig {
    pub critical_processes: Vec<String>,
}

/// Normalize and validate a GUI-provided protected process list.
pub fn validate_processes<I>(processes: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut out = Vec::new();
    for raw in processes {
        let value = raw.trim();
        if value.is_empty() {
            return Err("protected process pattern must not be empty".to_string());
        }
        if value.chars().count() > MAX_PROCESS_PATTERN_LEN {
            return Err(format!(
                "protected process pattern is too long (max {MAX_PROCESS_PATTERN_LEN} characters)"
            ));
        }
        if value.chars().any(|c| c.is_control()) {
            return Err(
                "protected process pattern must not contain control characters".to_string(),
            );
        }
        if !out.iter().any(|existing| existing == value) {
            out.push(value.to_string());
        }
        if out.len() > MAX_MANAGED_PROCESSES {
            return Err(format!(
                "too many protected processes (max {MAX_MANAGED_PROCESSES})"
            ));
        }
    }
    Ok(out)
}

/// Read the GUI-managed list from an existing config file (missing/invalid -> empty).
pub fn load_managed_processes(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(file) = toml::from_str::<GuiConfigFile>(&text) else {
        return Vec::new();
    };
    validate_processes(file.protection.critical_processes).unwrap_or_default()
}

/// Atomically write the dedicated GUI config file (mode 0644).
pub fn save_managed_processes(path: &Path, processes: &[String]) -> Result<Vec<String>, String> {
    let normalized = validate_processes(processes.iter().cloned())?;
    let file = GuiConfigFile {
        protection: GuiProtectionConfig {
            critical_processes: normalized.clone(),
        },
    };
    let body = toml::to_string_pretty(&file)
        .map_err(|e| format!("failed to serialize GUI config: {e}"))?;
    let content = format!(
        "# Managed by vitalguard-rs-gui via vitalguard-rs IPC.\n\
         # Selected protected processes for [protection].critical_processes.\n\
         # Changes made here are appended to the base config at runtime by vitalguard-rs.\n\n{body}"
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create config directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let tmp = path.with_extension("toml.tmp");
    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    out.write_all(content.as_bytes())
        .and_then(|_| out.sync_all())
        .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp, path).map_err(|e| format!("failed to replace {}: {e}", path.display()))?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_path(label: &str) -> std::path::PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "vitalguard-rs-guiconfig-{label}-{}-{id}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn validates_and_deduplicates_processes() {
        let out = validate_processes(vec![
            " kwin_wayland ".to_string(),
            "kwin_wayland".to_string(),
            "my-app".to_string(),
        ])
        .unwrap();
        assert_eq!(out, vec!["kwin_wayland", "my-app"]);
        assert!(validate_processes(vec!["".to_string()]).is_err());
        assert!(validate_processes(vec!["a\nb".to_string()]).is_err());
        assert!(validate_processes(vec!["x".repeat(MAX_PROCESS_PATTERN_LEN + 1)]).is_err());
    }

    #[test]
    fn writes_and_loads_atomic_gui_config() {
        let path = temp_path("save");
        let saved = save_managed_processes(&path, &["alpha".to_string(), "beta*".to_string()])
            .expect("save");
        assert_eq!(saved, vec!["alpha", "beta*"]);
        assert_eq!(load_managed_processes(&path), vec!["alpha", "beta*"]);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("Managed by vitalguard-rs-gui"));
        assert!(text.contains("[protection]"));
        assert!(text.contains("beta*"));
        let parsed: crate::config::Config =
            crate::config::Config::load_files(std::slice::from_ref(&path))
                .expect("generated file is valid vitalguard-rs config");
        assert_eq!(parsed.protection.critical_processes, vec!["alpha", "beta*"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_or_invalid_managed_file_loads_empty() {
        let path = temp_path("missing");
        assert!(load_managed_processes(&path).is_empty());
        fs::write(&path, "not = [valid").unwrap();
        assert!(load_managed_processes(&path).is_empty());
        let _ = fs::remove_file(&path);
    }
}
