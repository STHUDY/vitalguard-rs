//! Daemon-managed configuration written on behalf of `vitalguard-rs-gui`.
//!
//! The GUI never writes `/etc` directly; it sends the selected protected
//! process names and protection parameters over IPC and the root daemon
//! validates and atomically writes this dedicated file, then hot-reloads the
//! merged configuration.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const MAX_MANAGED_PROCESSES: usize = 200;
pub const MAX_PROCESS_PATTERN_LEN: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiConfigFile {
    pub protection: GuiProtectionConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub survival: Option<GuiSurvivalConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiProtectionConfig {
    pub critical_processes: Vec<String>,
}

/// Editable subset of `[survival]` persisted into the GUI-managed config file.
/// Fields are optional so partial updates keep working and only present
/// overrides are serialized into TOML.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiSurvivalConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_available_min_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_available_min_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_pressure_high: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_samples: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_samples: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rearm_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_mem_margin_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_pressure_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_offenders: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserve_cpus: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_io_limits: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offender_io_read_bps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offender_io_write_bps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offender_io_read_iops: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offender_io_write_iops: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_memory_max: Option<bool>,
}

fn read_gui_file(path: &Path) -> GuiConfigFile {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<GuiConfigFile>(&text).ok())
        .unwrap_or_default()
}

fn write_gui_file(path: &Path, file: &GuiConfigFile) -> Result<(), String> {
    let body =
        toml::to_string_pretty(file).map_err(|e| format!("failed to serialize GUI config: {e}"))?;
    let content = format!(
        "# Managed by vitalguard-rs-gui via vitalguard-rs IPC.\n\
         # Contains selected protected processes and optional [survival] overrides.\n\
         # Changes made here are merged at runtime by vitalguard-rs and hot-reloaded.\n\n{body}"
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
    Ok(())
}

/// Normalize and validate a GUI-provided protected process list.
pub fn validate_processes<I>(processes: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut out = Vec::new();
    for raw in processes {
        let value = raw.trim();
        crate::config::validate_process_pattern(value)?;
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

/// Validate survival overrides before writing the GUI config file.
pub fn validate_survival(survival: &GuiSurvivalConfig) -> Result<(), String> {
    let non_negative = |name: &str, value: f64| -> Result<(), String> {
        if !value.is_finite() || value < 0.0 {
            Err(format!(
                "survival.{name} must be a non-negative finite number"
            ))
        } else {
            Ok(())
        }
    };
    if let Some(v) = survival.sample_ms
        && !(200..=5000).contains(&v)
    {
        return Err("survival.sample_ms must be in 200..=5000".to_string());
    }
    if let Some(v) = survival.mem_available_min_ratio
        && (!v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err("survival.mem_available_min_ratio must be within 0..=1".to_string());
    }
    if let Some(v) = survival.cpu_pressure_high
        && (!v.is_finite() || !(0.0..=100.0).contains(&v))
    {
        return Err("survival.cpu_pressure_high must be within 0..=100".to_string());
    }
    if let Some(v) = survival.release_mem_margin_ratio
        && (!v.is_finite() || !(0.0..=0.25).contains(&v))
    {
        return Err("survival.release_mem_margin_ratio must be within 0..=0.25".to_string());
    }
    if let Some(v) = survival.release_pressure_ratio
        && (!v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err("survival.release_pressure_ratio must be within 0..=1".to_string());
    }
    if let Some(v) = survival.reserve_cpus {
        non_negative("reserve_cpus", v)?;
    }
    if let Some(v) = survival.trigger_samples
        && !(1..=1000).contains(&v)
    {
        return Err("survival.trigger_samples must be within 1..=1000".to_string());
    }
    if let Some(v) = survival.release_samples
        && !(1..=10000).contains(&v)
    {
        return Err("survival.release_samples must be within 1..=10000".to_string());
    }
    if let Some(v) = survival.max_offenders
        && !(1..=64).contains(&v)
    {
        return Err("survival.max_offenders must be within 1..=64".to_string());
    }
    if let Some(v) = survival.cooldown_secs
        && v > 86400
    {
        return Err("survival.cooldown_secs must be <= 86400".to_string());
    }
    if let Some(v) = survival.rearm_secs
        && v > 86400
    {
        return Err("survival.rearm_secs must be <= 86400".to_string());
    }
    if let Some(v) = survival.reserve_cpus
        && v > 1024.0
    {
        return Err("survival.reserve_cpus is too large".to_string());
    }
    Ok(())
}

/// Read the GUI-managed list from an existing config file (missing/invalid -> empty).
pub fn load_managed_processes(path: &Path) -> Vec<String> {
    let file = read_gui_file(path);
    validate_processes(file.protection.critical_processes).unwrap_or_default()
}

/// Atomically write the dedicated GUI config file preserving existing survival overrides.
pub fn save_managed_processes(path: &Path, processes: &[String]) -> Result<Vec<String>, String> {
    save_protection_settings(path, processes, None)
}

/// Atomically write protected processes and optional survival overrides.
pub fn save_protection_settings(
    path: &Path,
    processes: &[String],
    survival: Option<&GuiSurvivalConfig>,
) -> Result<Vec<String>, String> {
    let normalized = validate_processes(processes.iter().cloned())?;
    if let Some(survival) = survival {
        validate_survival(survival)?;
    }
    let mut file = read_gui_file(path);
    file.protection.critical_processes = normalized.clone();
    if let Some(survival) = survival {
        file.survival = Some(survival.clone());
    }
    write_gui_file(path, &file)?;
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

    fn sample_survival() -> GuiSurvivalConfig {
        GuiSurvivalConfig {
            sample_ms: Some(1000),
            mem_available_min_ratio: Some(0.12),
            mem_available_min_bytes: Some(160 * 1024 * 1024),
            cpu_pressure_high: Some(35.0),
            trigger_samples: Some(2),
            release_samples: Some(10),
            cooldown_secs: Some(6),
            rearm_secs: Some(12),
            release_mem_margin_ratio: Some(0.015),
            release_pressure_ratio: Some(0.75),
            max_offenders: Some(4),
            reserve_cpus: Some(1.0),
            apply_io_limits: Some(true),
            offender_io_read_bps: Some(40 * 1024 * 1024),
            offender_io_write_bps: Some(15 * 1024 * 1024),
            offender_io_read_iops: Some(1500),
            offender_io_write_iops: Some(800),
            enable_memory_max: Some(false),
        }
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
        // Broad wildcard-only patterns would protect every process and disable offenders.
        for bad in ["*", "?", "**", "/*", "*/", "?", "*.*", "??"] {
            assert!(
                validate_processes(vec![bad.to_string()]).is_err(),
                "pattern `{bad}` must be rejected"
            );
        }
        assert!(validate_processes(vec!["kwin_*".to_string()]).is_ok());
        assert!(validate_processes(vec!["/usr/bin/my-app".to_string()]).is_ok());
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
    fn writes_survival_overrides_and_preserves_survival_when_saving_processes() {
        let path = temp_path("survival");
        let survival = sample_survival();
        save_protection_settings(&path, &["alpha".to_string()], Some(&survival)).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[survival]"));
        assert!(text.contains("max_offenders = 4"));
        let parsed: crate::config::Config =
            crate::config::Config::load_files(std::slice::from_ref(&path)).expect("valid config");
        assert_eq!(parsed.survival.max_offenders, 4);
        assert_eq!(parsed.survival.cpu_pressure_high, 35.0);

        // Saving processes through the legacy path must keep the survival overrides.
        save_managed_processes(&path, &["beta".to_string()]).unwrap();
        let parsed: crate::config::Config =
            crate::config::Config::load_files(std::slice::from_ref(&path)).expect("valid config");
        assert_eq!(parsed.protection.critical_processes, vec!["beta"]);
        assert_eq!(parsed.survival.max_offenders, 4);
        assert_eq!(parsed.survival.cpu_pressure_high, 35.0);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_invalid_survival_overrides() {
        let mut bad = sample_survival();
        bad.mem_available_min_ratio = Some(2.0);
        assert!(validate_survival(&bad).is_err());
        let mut bad = sample_survival();
        bad.trigger_samples = Some(0);
        assert!(validate_survival(&bad).is_err());
        let path = temp_path("invalid-survival");
        assert!(save_protection_settings(&path, &["alpha".to_string()], Some(&bad)).is_err());
        assert!(!path.exists());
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
