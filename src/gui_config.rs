//! Daemon-managed configuration written on behalf of `vitalguard-rs-gui`.
//!
//! The GUI never writes `/etc` directly; it sends the selected protected
//! process names and protection parameters over IPC and the root daemon
//! validates and atomically writes this dedicated file, then hot-reloads the
//! merged configuration.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_MANAGED_PROCESSES: usize = 200;
pub const MAX_PROCESS_PATTERN_LEN: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiConfigFile {
    pub protection: GuiProtectionConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub survival: Option<GuiSurvivalConfig>,
    /// GUI-managed priority rules (used for per-program "优先限制" level).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<GuiPriorityConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiPriorityConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<GuiPriorityRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiPriorityRule {
    pub class: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comm: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exe: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiProtectionConfig {
    pub critical_processes: Vec<String>,
}

/// Process rules stored in one configuration file: critical protection list
/// (`[protection].critical_processes`) and bulk "优先限制" patterns
/// (`[[priority.rules]] class = "bulk"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileProcessRules {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub critical_processes: Vec<String>,
    #[serde(default)]
    pub throttle_processes: Vec<String>,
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
    pub dynamic_max_offenders: Option<bool>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_trigger_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_aggregate_budget: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregate_swap_cap_ratio: Option<f64>,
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
    if let Some(v) = survival.memory_trigger_ratio
        && (!v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err("survival.memory_trigger_ratio must be within 0..=1".to_string());
    }
    if let Some(v) = survival.aggregate_swap_cap_ratio
        && (!v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err("survival.aggregate_swap_cap_ratio must be within 0..=1".to_string());
    }
    Ok(())
}

/// Read the GUI-managed list from an existing config file (missing/invalid -> empty).
pub fn load_managed_processes(path: &Path) -> Vec<String> {
    let file = read_gui_file(path);
    validate_processes(file.protection.critical_processes).unwrap_or_default()
}

/// Read GUI-managed "优先限制" (`priority.rules` class bulk, comm patterns).
pub fn load_managed_throttle_processes(path: &Path) -> Vec<String> {
    let file = read_gui_file(path);
    let Some(priority) = file.priority else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rule in priority.rules {
        if rule.class != "bulk" {
            continue;
        }
        for pattern in rule.comm {
            let trimmed = pattern.trim().to_string();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
    }
    out
}

/// Atomically write the dedicated GUI config file preserving existing survival/priority overrides.
pub fn save_managed_processes(path: &Path, processes: &[String]) -> Result<Vec<String>, String> {
    save_protection_settings(path, Some(processes), None, None).map(|v| v.unwrap_or_default())
}

/// Atomically write protected processes, optional throttle processes, and optional
/// survival overrides. Any `None` component is left untouched, allowing the GUI
/// to save process levels and survival strategy independently.
pub fn save_protection_settings(
    path: &Path,
    processes: Option<&[String]>,
    throttle_processes: Option<&[String]>,
    survival: Option<&GuiSurvivalConfig>,
) -> Result<Option<Vec<String>>, String> {
    let normalized = match processes {
        Some(list) => Some(validate_processes(list.iter().cloned())?),
        None => None,
    };
    let throttle = match throttle_processes {
        Some(list) => Some(validate_processes(list.iter().cloned())?),
        None => None,
    };
    if let Some(survival) = survival {
        validate_survival(survival)?;
    }
    let mut file = read_gui_file(path);
    // A process rule must not be marked as both "保护" and "优先限制".
    // Validate the effective merged lists, including the case where only one
    // of the two lists is being updated.
    let final_critical: &[String] = normalized
        .as_deref()
        .unwrap_or(&file.protection.critical_processes);
    let existing_throttle: Vec<String> = file
        .priority
        .as_ref()
        .map(|p| {
            p.rules
                .iter()
                .filter(|r| r.class == "bulk")
                .flat_map(|r| r.comm.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    let final_throttle: &[String] = throttle.as_deref().unwrap_or(&existing_throttle);
    if let Some(dup) = final_throttle
        .iter()
        .find(|t| final_critical.iter().any(|c| c == *t))
    {
        return Err(format!("进程规则 `{dup}` 不能同时设为“保护”和“优先限制”"));
    }
    if let Some(normalized) = &normalized {
        file.protection.critical_processes = normalized.clone();
    }
    if let Some(survival) = survival {
        file.survival = Some(survival.clone());
    }
    if let Some(throttle) = throttle {
        if throttle.is_empty() {
            file.priority = None;
        } else {
            let rules = throttle
                .into_iter()
                .map(|pattern| GuiPriorityRule {
                    class: "bulk".to_string(),
                    comm: vec![pattern],
                    exe: Vec::new(),
                    cgroup_prefix: None,
                    uid: None,
                })
                .collect();
            file.priority = Some(GuiPriorityConfig { rules });
        }
    }
    write_gui_file(path, &file)?;
    Ok(normalized)
}

// ---------------------------------------------------------------------------
// Per-file process rules (critical_processes + bulk priority rules)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ProcessRulesFragment {
    #[serde(default)]
    protection: ProtectionRulesFragment,
    #[serde(default)]
    priority: PriorityRulesFragment,
}

#[derive(Deserialize, Default)]
struct ProtectionRulesFragment {
    #[serde(default)]
    critical_processes: Vec<String>,
}

#[derive(Deserialize, Default)]
struct PriorityRulesFragment {
    #[serde(default)]
    rules: Vec<PriorityRuleFragment>,
}

#[derive(Deserialize, Default)]
struct PriorityRuleFragment {
    #[serde(default)]
    class: String,
    #[serde(default)]
    comm: Vec<String>,
}

/// Read process rules from one configuration file. Unknown sections/fields are
/// ignored, and a missing file is treated as having no process rules.
pub fn read_process_rules_from_path(path: &Path) -> Result<FileProcessRules, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fragment: ProcessRulesFragment = if text.trim().is_empty() {
        ProcessRulesFragment::default()
    } else {
        toml::from_str(&text).map_err(|e| format!("failed to parse {}: {e}", path.display()))?
    };
    let mut throttle = Vec::new();
    for rule in fragment.priority.rules {
        if rule.class != "bulk" {
            continue;
        }
        for pattern in rule.comm {
            let trimmed = pattern.trim();
            if !trimmed.is_empty() && !throttle.iter().any(|p| p == trimmed) {
                throttle.push(trimmed.to_string());
            }
        }
    }
    let mut critical = Vec::new();
    for pattern in fragment.protection.critical_processes {
        let trimmed = pattern.trim();
        if !trimmed.is_empty() && !critical.iter().any(|p| p == trimmed) {
            critical.push(trimmed.to_string());
        }
    }
    Ok(FileProcessRules {
        path: path.display().to_string(),
        critical_processes: critical,
        throttle_processes: throttle,
    })
}

fn pretty_string_array(items: &[String]) -> toml_edit::Array {
    let mut arr = toml_edit::Array::new();
    if items.is_empty() {
        return arr;
    }
    for item in items {
        let mut value = toml_edit::Value::from(item.as_str());
        value.decor_mut().set_prefix("\n  ");
        value.decor_mut().set_suffix("");
        arr.push_formatted(value);
    }
    arr.set_trailing_comma(true);
    arr.set_trailing("\n");
    arr
}

fn bulk_rule_table(pattern: &str) -> toml_edit::Table {
    let mut table = toml_edit::Table::new();
    table.insert(
        "class",
        toml_edit::Item::Value(toml_edit::Value::from("bulk")),
    );
    let mut comm = toml_edit::Array::new();
    comm.push(pattern);
    table.insert(
        "comm",
        toml_edit::Item::Value(toml_edit::Value::Array(comm)),
    );
    table
}

fn bulk_rule_inline(pattern: &str) -> toml_edit::InlineTable {
    let mut table = toml_edit::InlineTable::new();
    table.insert("class", toml_edit::Value::from("bulk"));
    let mut comm = toml_edit::Array::new();
    comm.push(pattern);
    table.insert("comm", toml_edit::Value::from(comm));
    table
}

/// Rewrite the process rules of an arbitrary configuration file in place,
/// preserving all other sections and top-level comments (using `toml_edit`).
/// `critical_processes` replaces `[protection].critical_processes`;
/// `throttle_processes` replaces only the `class = "bulk"` entries of
/// `[[priority.rules]]` while keeping rules of other classes untouched.
pub fn save_process_rules_in_file(
    path: &Path,
    critical_processes: &[String],
    throttle_processes: &[String],
) -> Result<(), String> {
    let critical = validate_processes(critical_processes.iter().cloned())?;
    let throttle = validate_processes(throttle_processes.iter().cloned())?;
    if let Some(dup) = throttle.iter().find(|t| critical.contains(t)) {
        return Err(format!("进程规则 `{dup}` 不能同时设为“保护”和“优先限制”"));
    }
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let mut doc: toml_edit::DocumentMut = if existing.trim().is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        existing
            .parse()
            .map_err(|e| format!("TOML 解析失败（{}）: {e}", path.display()))?
    };

    {
        let protection = doc
            .entry("protection")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let table = protection
            .as_table_mut()
            .ok_or_else(|| "[protection] 必须是 TOML 表".to_string())?;
        table.insert(
            "critical_processes",
            toml_edit::Item::Value(toml_edit::Value::Array(pretty_string_array(&critical))),
        );
    }

    let remove_priority_table;
    {
        let priority = doc
            .entry("priority")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let ptable = priority
            .as_table_mut()
            .ok_or_else(|| "[priority] 必须是 TOML 表".to_string())?;
        let existing_rules = ptable.remove("rules");
        let mut replacement: Option<toml_edit::Item> = None;
        match existing_rules {
            Some(toml_edit::Item::ArrayOfTables(mut aot)) => {
                aot.retain(|t| t.get("class").and_then(|v| v.as_str()) != Some("bulk"));
                for pattern in &throttle {
                    aot.push(bulk_rule_table(pattern));
                }
                if !aot.is_empty() {
                    replacement = Some(toml_edit::Item::ArrayOfTables(aot));
                }
            }
            Some(toml_edit::Item::Value(toml_edit::Value::Array(arr))) => {
                let mut new_arr = toml_edit::Array::new();
                for value in arr.iter() {
                    if let Some(inline) = value.as_inline_table() {
                        if inline.get("class").and_then(|v| v.as_str()) == Some("bulk") {
                            continue;
                        }
                        new_arr.push(toml_edit::Value::InlineTable(inline.clone()));
                    } else {
                        new_arr.push(value.clone());
                    }
                }
                for pattern in &throttle {
                    new_arr.push(toml_edit::Value::InlineTable(bulk_rule_inline(pattern)));
                }
                if !new_arr.is_empty() {
                    replacement = Some(toml_edit::Item::Value(toml_edit::Value::Array(new_arr)));
                }
            }
            Some(_) => {
                return Err(
                    "priority.rules 必须是 [[priority.rules]] 表数组或内联表数组".to_string(),
                );
            }
            None => {
                if !throttle.is_empty() {
                    let mut aot = toml_edit::ArrayOfTables::new();
                    for pattern in &throttle {
                        aot.push(bulk_rule_table(pattern));
                    }
                    replacement = Some(toml_edit::Item::ArrayOfTables(aot));
                }
            }
        }
        if let Some(item) = replacement {
            ptable.insert("rules", item);
        }
        remove_priority_table = ptable.is_empty();
    }
    if remove_priority_table {
        doc.remove("priority");
    }
    write_config_file_atomic(path, &doc.to_string())
}

// ---------------------------------------------------------------------------
// Arbitrary config file access (restricted to configured config directories)
// ---------------------------------------------------------------------------

/// Maximum accepted size of a config file edited through the GUI.
pub const MAX_CONFIG_FILE_BYTES: usize = 256 * 1024;

/// Resolve allowed config directories from daemon-loaded config paths and the
/// dedicated GUI config path. Only direct child `.toml` files of these
/// directories may be read or written by the GUI.
pub fn config_roots(config_files: &[PathBuf], gui_path: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut add_root = |path: &Path| {
        if let Ok(canon) = fs::canonicalize(path)
            && !roots.contains(&canon)
        {
            roots.push(canon);
        }
    };
    for path in config_files {
        if path.is_dir() {
            add_root(path);
        } else if let Some(parent) = path.parent() {
            add_root(parent);
        }
    }
    if let Some(parent) = gui_path.parent() {
        add_root(parent);
    }
    roots.sort();
    roots
}

fn is_toml_file_name(name: &str) -> bool {
    name.ends_with(".toml")
        && name.len() > ".toml".len()
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
}

/// Validate and canonicalize a GUI-provided config path. It must be an absolute
/// `.toml` path directly under one of `roots` (no traversal or symlinks).
pub fn validate_config_file_path(roots: &[PathBuf], raw_path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw_path.trim());
    if !path.is_absolute() {
        return Err("config file path must be absolute".to_string());
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "config file path has no valid file name".to_string())?;
    if !is_toml_file_name(name) {
        return Err("config file must be a .toml file".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "config file path has no parent directory".to_string())?;
    let canon_parent =
        fs::canonicalize(parent).map_err(|e| format!("invalid config directory: {e}"))?;
    if !roots.iter().any(|root| root == &canon_parent) {
        return Err("config path is outside allowed configuration directories".to_string());
    }
    let target = canon_parent.join(name);
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("symbolic links are not allowed as config files".to_string());
            }
            if !meta.file_type().is_file() {
                return Err("config path is not a regular file".to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot inspect config file: {e}")),
    }
    Ok(target)
}

/// List all `.toml` regular files directly inside the allowed config roots.
pub fn list_config_files(roots: &[PathBuf]) -> Vec<String> {
    let mut files = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && is_toml_file_name(name)
            {
                files.push(path.display().to_string());
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

pub fn read_config_file(roots: &[PathBuf], raw_path: &str) -> Result<String, String> {
    let target = validate_config_file_path(roots, raw_path)?;
    let meta = fs::metadata(&target).map_err(|e| format!("config file not accessible: {e}"))?;
    if meta.len() as usize > MAX_CONFIG_FILE_BYTES {
        return Err(format!(
            "config file is too large (max {} KiB)",
            MAX_CONFIG_FILE_BYTES / 1024
        ));
    }
    fs::read_to_string(&target).map_err(|e| format!("failed to read config file: {e}"))
}

/// Atomically write a config file (mode 0644). Content must parse as a TOML table.
pub fn write_config_file_atomic(path: &Path, content: &str) -> Result<(), String> {
    if content.len() > MAX_CONFIG_FILE_BYTES {
        return Err(format!(
            "config file is too large (max {} KiB)",
            MAX_CONFIG_FILE_BYTES / 1024
        ));
    }
    let value: toml::Value =
        toml::from_str(content).map_err(|e| format!("invalid TOML syntax: {e}"))?;
    if !value.is_table() {
        return Err("config file must contain a TOML table".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "config file path has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("failed to create config directory: {e}"))?;
    let tmp = parent.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config")
    ));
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
            dynamic_max_offenders: Some(true),
            reserve_cpus: Some(1.0),
            apply_io_limits: Some(true),
            offender_io_read_bps: Some(40 * 1024 * 1024),
            offender_io_write_bps: Some(15 * 1024 * 1024),
            offender_io_read_iops: Some(1500),
            offender_io_write_iops: Some(800),
            enable_memory_max: Some(false),
            memory_trigger_ratio: Some(0.05),
            enable_aggregate_budget: Some(true),
            aggregate_swap_cap_ratio: Some(0.15),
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
        save_protection_settings(&path, Some(&["alpha".to_string()]), None, Some(&survival))
            .unwrap();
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
        assert!(
            save_protection_settings(&path, Some(&["alpha".to_string()]), None, Some(&bad))
                .is_err()
        );
        assert!(!path.exists());
    }

    #[test]
    fn writes_throttle_level_and_preserves_it_for_other_saves() {
        let path = temp_path("throttle");
        save_protection_settings(
            &path,
            Some(&["critical-app".to_string()]),
            Some(&["heavy-app".to_string(), "game-*".to_string()]),
            None,
        )
        .unwrap();
        assert_eq!(load_managed_processes(&path), vec!["critical-app"]);
        assert_eq!(
            load_managed_throttle_processes(&path),
            vec!["heavy-app", "game-*"]
        );
        save_managed_processes(&path, &["other".to_string()]).unwrap();
        assert_eq!(
            load_managed_throttle_processes(&path),
            vec!["heavy-app", "game-*"]
        );
        let parsed = crate::config::Config::load_files(std::slice::from_ref(&path)).unwrap();
        assert_eq!(parsed.priority.rules.len(), 2);
        assert!(parsed.priority.rules.iter().all(|r| r.class == "bulk"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn config_file_access_is_restricted_to_allowed_toml_files() {
        let root =
            std::env::temp_dir().join(format!("vitalguard-rs-config-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let roots = vec![fs::canonicalize(&root).unwrap()];
        let file = root.join("10-test.toml");
        fs::write(&file, "[monitor]\ninterval_ms = 1000\n").unwrap();
        assert_eq!(list_config_files(&roots), vec![file.display().to_string()]);
        assert!(
            read_config_file(&roots, &file.display().to_string())
                .unwrap()
                .contains("interval_ms")
        );
        // Traversal, non-TOML, relative and outside paths are rejected.
        let outside = temp_path("outside");
        fs::write(&outside, "x = 1").unwrap();
        assert!(read_config_file(&roots, &outside.display().to_string()).is_err());
        assert!(read_config_file(&roots, &format!("{}/../x.toml", root.display())).is_err());
        assert!(validate_config_file_path(&roots, "relative.toml").is_err());
        assert!(
            validate_config_file_path(&roots, &root.join("bad.txt").display().to_string()).is_err()
        );
        // Writes reject invalid TOML; valid writes are atomic.
        assert!(write_config_file_atomic(&root.join("bad.toml"), "not = [valid").is_err());
        write_config_file_atomic(&root.join("20-new.toml"), "[monitor]\ninterval_ms = 500\n")
            .unwrap();
        assert!(root.join("20-new.toml").is_file());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_file(&outside);
    }

    #[test]
    fn partial_updates_and_level_conflict_are_enforced() {
        let path = temp_path("partial");
        save_protection_settings(
            &path,
            Some(&["critical-app".to_string()]),
            Some(&["heavy-app".to_string()]),
            None,
        )
        .unwrap();
        // Saving only survival keeps managed process levels untouched.
        let survival = sample_survival();
        assert!(save_protection_settings(&path, None, None, Some(&survival)).is_ok());
        assert_eq!(load_managed_processes(&path), vec!["critical-app"]);
        assert_eq!(load_managed_throttle_processes(&path), vec!["heavy-app"]);
        // Saving only throttle keeps critical list untouched.
        save_protection_settings(&path, None, Some(&["other".to_string()]), None).unwrap();
        assert_eq!(load_managed_processes(&path), vec!["critical-app"]);
        assert_eq!(load_managed_throttle_processes(&path), vec!["other"]);
        // Same pattern in both levels is rejected without corrupting the file,
        // including partial updates that would collide with existing entries.
        let err = save_protection_settings(
            &path,
            Some(&["same".to_string()]),
            Some(&["same".to_string()]),
            None,
        )
        .unwrap_err();
        assert!(err.contains("不能同时"));
        let err = save_protection_settings(&path, None, Some(&["critical-app".to_string()]), None)
            .unwrap_err();
        assert!(err.contains("不能同时"));
        let err =
            save_protection_settings(&path, Some(&["other".to_string()]), None, None).unwrap_err();
        assert!(err.contains("不能同时"));
        assert_eq!(load_managed_processes(&path), vec!["critical-app"]);
        assert_eq!(load_managed_throttle_processes(&path), vec!["other"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn process_rules_edit_preserves_other_content_and_non_bulk_rules() {
        let path = temp_path("rules");
        let original = "# top comment\n[monitor]\ninterval_ms = 1500\n\n[protection]\ncritical_processes = [\n  \"old\",\n]\n\n[[priority.rules]]\nclass = \"bulk\"\ncomm = [\"old-bulk\"]\n\n[[priority.rules]]\nclass = \"interactive\"\ncomm = [\"keep-me\"]\n\n[survival]\nmax_offenders = 4\n";
        fs::write(&path, original).unwrap();
        save_process_rules_in_file(
            &path,
            &["new-a".to_string(), "new-b".to_string()],
            &["heavy".to_string()],
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# top comment"));
        assert!(text.contains("interval_ms = 1500"));
        assert!(text.contains("max_offenders = 4"));
        assert!(text.contains("critical_processes = [\n  \"new-a\",\n  \"new-b\",\n]"));
        let rules = read_process_rules_from_path(&path).unwrap();
        assert_eq!(rules.critical_processes, vec!["new-a", "new-b"]);
        assert_eq!(rules.throttle_processes, vec!["heavy"]);
        // Non-bulk rules remain, previous bulk rule is replaced.
        assert!(text.contains("keep-me"));
        assert!(!text.contains("old-bulk"));
        let parsed = crate::config::Config::load_files(std::slice::from_ref(&path)).unwrap();
        assert!(
            parsed
                .priority
                .rules
                .iter()
                .any(|r| r.class == "interactive" && r.comm == vec!["keep-me".to_string()])
        );
        assert!(
            parsed
                .priority
                .rules
                .iter()
                .any(|r| r.class == "bulk" && r.comm == vec!["heavy".to_string()])
        );

        // Clearing bulk rules removes only bulk entries; saving from scratch works too.
        save_process_rules_in_file(&path, &[], &[]).unwrap();
        let rules = read_process_rules_from_path(&path).unwrap();
        assert!(rules.critical_processes.is_empty());
        assert!(rules.throttle_processes.is_empty());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("keep-me"));

        // Conflict is rejected and the file is left unchanged.
        let before = fs::read_to_string(&path).unwrap();
        let err = save_process_rules_in_file(&path, &["same".to_string()], &["same".to_string()])
            .unwrap_err();
        assert!(err.contains("不能同时"));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let fresh = temp_path("rules-new");
        let _ = fs::remove_file(&fresh);
        assert!(
            read_process_rules_from_path(&fresh)
                .unwrap()
                .critical_processes
                .is_empty()
        );
        save_process_rules_in_file(&fresh, &["app".to_string()], &[]).unwrap();
        let parsed = crate::config::Config::load_files(std::slice::from_ref(&fresh)).unwrap();
        assert_eq!(parsed.protection.critical_processes, vec!["app"]);
        let _ = fs::remove_file(&fresh);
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
