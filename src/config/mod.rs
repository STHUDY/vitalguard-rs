//! 配置模型：TOML 加载、默认值、完整校验；`[survival]` 配置见 `survival.rs`。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::error::ConfigError;
use crate::core::model::DeviceId;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/vitalguard-rs/config.toml";
pub const DEFAULT_CONFIG_DIR: &str = "/etc/vitalguard-rs";
pub const DEFAULT_SOCKET_PATH: &str = "/run/vitalguard-rs.sock";
pub const DEFAULT_STATE_DIR: &str = "/run/vitalguard-rs";
pub const DEFAULT_GUI_CONFIG_PATH: &str = "/etc/vitalguard-rs/50-gui.toml";

pub const MIB: u64 = 1024 * 1024;

/// Built-in priority classes: `(name, rank)`. Lower rank = higher priority.
pub const BUILTIN_CLASSES: [(&str, u16); 4] = [
    ("critical", 0),
    ("interactive", 1),
    ("normal", 2),
    ("bulk", 3),
];

mod survival;
pub use survival::SurvivalConfig;

/// A rate/IOPS limit value: a non-negative integer or `"max"` (unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// 单个限流维度的取值：非负整数或 `"max"`（不限）。
pub enum LimitValue {
    Max,
    Limited(u64),
}

impl LimitValue {
    pub fn limited(self) -> Option<u64> {
        match self {
            Self::Max => None,
            Self::Limited(v) => Some(v),
        }
    }
}

impl fmt::Display for LimitValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Max => f.write_str("max"),
            Self::Limited(v) => write!(f, "{v}"),
        }
    }
}

impl Serialize for LimitValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Max => serializer.serialize_str("max"),
            Self::Limited(v) => serializer.serialize_u64(*v),
        }
    }
}

impl<'de> Deserialize<'de> for LimitValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LimitVisitor;

        impl<'de> serde::de::Visitor<'de> for LimitVisitor {
            type Value = LimitValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a non-negative integer or \"max\"")
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(LimitValue::Limited(v))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                if v < 0 {
                    return Err(E::custom("limit must be a non-negative integer or \"max\""));
                }
                Ok(LimitValue::Limited(v as u64))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v.eq_ignore_ascii_case("max") || v.eq_ignore_ascii_case("unlimited") {
                    Ok(LimitValue::Max)
                } else {
                    Err(E::custom(format!(
                        "invalid limit value `{v}` (expected non-negative integer or \"max\")"
                    )))
                }
            }
        }

        deserializer.deserialize_any(LimitVisitor)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// 顶层配置：对应 TOML 的各个 `[section]`，`#[serde(default)]` 提供全部默认值，未知字段报错。
pub struct Config {
    pub general: GeneralConfig,
    pub monitor: MonitorConfig,
    pub protection: ProtectionConfig,
    pub priority: PriorityConfig,
    pub policy: PolicyConfig,
    pub limits: LimitsConfig,
    pub isolation: IsolationConfig,
    pub systemd: SystemdConfig,
    pub experimental: ExperimentalConfig,
    /// Multi-resource keepalive ("survival guard") for critical services.
    pub survival: SurvivalConfig,
}

impl Config {
    /// Load `path` if it exists, otherwise return built-in defaults.
    pub fn load_optional(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_files(&[path.to_path_buf()])
    }

    /// Load `path`; a missing file is an error.
    pub fn load_required(path: &Path) -> Result<Self, ConfigError> {
        Self::load_files(&[path.to_path_buf()])
    }

    /// 将 `-c` 路径参数展开为实际配置文件列表。
    ///
    /// 每个路径可以是文件，也可以是目录：目录会被展开为其中所有 `*.toml` 文件
    /// （**非递归**，按文件名升序排序；`README.md` 等其他文件被忽略）。
    /// 路径不存在返回 `NotFound`；目录中没有任何 `.toml` 文件返回 `Invalid`。
    pub fn expand_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, ConfigError> {
        let mut files = Vec::new();
        for path in paths {
            if !path.exists() {
                return Err(ConfigError::NotFound { path: path.clone() });
            }
            if path.is_dir() {
                let entries = fs::read_dir(path).map_err(|source| ConfigError::Read {
                    path: path.clone(),
                    source,
                })?;
                let mut dir_files: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|ext| ext.to_str())
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
                    })
                    .collect();
                dir_files.sort();
                if dir_files.is_empty() {
                    return Err(ConfigError::Invalid(format!(
                        "configuration directory {} contains no .toml files",
                        path.display()
                    )));
                }
                files.extend(dir_files);
            } else if path.is_file() {
                files.push(path.clone());
            } else {
                return Err(ConfigError::Invalid(format!(
                    "configuration path {} is neither a regular file nor a directory",
                    path.display()
                )));
            }
        }
        Ok(files)
    }

    /// 加载并合并多个 TOML 配置文件（按数组顺序，后者覆盖/追加前者）。
    ///
    /// 路径规则：每个元素可为文件或目录；目录展开为其中 `*.toml`（按文件名升序，
    /// 非递归），再按展开后的顺序加载合并。
    ///
    /// 合并规则：
    /// - 表（table）递归合并（例如不同文件的 `[survival]` / `[priority.classes.*]` 合并）；
    /// - 数组按顺序拼接（append）（例如 `critical_processes`、`protected_cgroups`、`[[priority.rules]]`
    ///   可分散在多个文件中）；因此后面的文件无法删除前面文件中的列表项；
    /// - 标量由后面的文件覆盖（last wins）。
    ///
    /// 所有路径都必须存在；合并后再反序列化并执行 `validate()`。
    pub fn load_files(paths: &[PathBuf]) -> Result<Self, ConfigError> {
        if paths.is_empty() {
            return Ok(Self::default());
        }
        let files = Self::expand_paths(paths)?;
        let mut merged = toml::Value::Table(toml::Table::new());
        for path in &files {
            let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
                path: path.clone(),
                source,
            })?;
            let value: toml::Value =
                toml::from_str(&text).map_err(|source| ConfigError::Parse {
                    path: path.clone(),
                    source,
                })?;
            if !value.is_table() {
                return Err(ConfigError::Invalid(format!(
                    "configuration file {} must contain a TOML table",
                    path.display()
                )));
            }
            merge_value(&mut merged, value);
        }
        let loaded = files
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let cfg: Config =
            merged
                .try_into()
                .map_err(|e: toml::de::Error| ConfigError::MergedParse {
                    files: loaded.clone(),
                    message: e.to_string(),
                })?;
        cfg.validate().map_err(ConfigError::Invalid)?;
        Ok(cfg)
    }

    /// Effective class ranks (built-ins merged with `[priority.classes]`).
    pub fn resolved_class_ranks(&self) -> BTreeMap<String, u16> {
        let mut ranks: BTreeMap<String, u16> = BUILTIN_CLASSES
            .iter()
            .map(|(name, rank)| ((*name).to_string(), *rank))
            .collect();
        for (name, class) in &self.priority.classes {
            let rank = class
                .rank
                .or_else(|| {
                    BUILTIN_CLASSES
                        .iter()
                        .find(|(builtin, _)| *builtin == name)
                        .map(|(_, rank)| *rank)
                })
                .unwrap_or(u16::MAX);
            ranks.insert(name.clone(), rank);
        }
        ranks
    }

    /// 基础采样间隔（`monitor.interval_ms`）。
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.monitor.interval_ms)
    }

    /// Effective daemon tick interval. When the survival guard is enabled, its
    /// faster `sample_ms` is used so memory headroom collapse is caught early.
    pub fn tick_interval(&self) -> Duration {
        let ms = if self.survival.enabled {
            self.monitor.interval_ms.min(self.survival.sample_ms)
        } else {
            self.monitor.interval_ms
        };
        Duration::from_millis(ms)
    }

    /// 全量校验配置；任何不合法项返回可读错误信息（CLI 退出码 2）。
    pub fn validate(&self) -> Result<(), String> {
        self.validate_general()?;
        self.validate_monitor()?;
        self.validate_protection()?;
        self.validate_priority()?;
        self.validate_policy()?;
        self.validate_limits()?;
        self.validate_survival()?;
        Ok(())
    }

    fn validate_survival(&self) -> Result<(), String> {
        let s = &self.survival;
        if !(200..=5000).contains(&s.sample_ms) {
            return Err(format!(
                "survival.sample_ms must be in 200..=5000, got {}",
                s.sample_ms
            ));
        }
        for (name, value) in [
            ("mem_available_min_ratio", s.mem_available_min_ratio),
            ("release_mem_margin_ratio", s.release_mem_margin_ratio),
            ("release_pressure_ratio", s.release_pressure_ratio),
            ("aggregate_swap_cap_ratio", s.aggregate_swap_cap_ratio),
            ("mem_pressure_high", s.mem_pressure_high),
            ("cpu_pressure_high", s.cpu_pressure_high),
            ("io_pressure_high", s.io_pressure_high),
            ("offender_memory_ratio", s.offender_memory_ratio),
            ("memory_trigger_ratio", s.memory_trigger_ratio),
            ("protected_high_cpu_ratio", s.protected_high_cpu_ratio),
            ("protected_cap_cpu_ratio", s.protected_cap_cpu_ratio),
            ("protected_high_memory_ratio", s.protected_high_memory_ratio),
            ("protected_memory_cap_ratio", s.protected_memory_cap_ratio),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("survival.{name} must be a non-negative number"));
            }
        }
        if s.mem_available_min_ratio > 1.0 {
            return Err("survival.mem_available_min_ratio must be within 0..=1".to_string());
        }
        if s.release_mem_margin_ratio > 0.25 {
            return Err("survival.release_mem_margin_ratio must be within 0..=0.25".to_string());
        }
        if !(0.0..=1.0).contains(&s.release_pressure_ratio) {
            return Err("survival.release_pressure_ratio must be within 0..=1".to_string());
        }
        if !(0.0..=1.0).contains(&s.aggregate_swap_cap_ratio) {
            return Err("survival.aggregate_swap_cap_ratio must be within 0..=1".to_string());
        }
        if s.memory_trigger_ratio > 1.0 {
            return Err("survival.memory_trigger_ratio must be within 0..=1".to_string());
        }
        for (name, value) in [
            ("protected_high_cpu_ratio", s.protected_high_cpu_ratio),
            ("protected_cap_cpu_ratio", s.protected_cap_cpu_ratio),
            ("protected_high_memory_ratio", s.protected_high_memory_ratio),
            ("protected_memory_cap_ratio", s.protected_memory_cap_ratio),
        ] {
            if !(0.0..=1.0).contains(&value) {
                return Err(format!("survival.{name} must be within 0..=1"));
            }
        }
        if s.protected_cap_cpu_ratio > 0.0
            && s.protected_high_cpu_ratio > 0.0
            && s.protected_cap_cpu_ratio >= s.protected_high_cpu_ratio
        {
            return Err(
                "survival.protected_cap_cpu_ratio must be less than protected_high_cpu_ratio"
                    .to_string(),
            );
        }
        if s.protected_memory_cap_ratio > 0.0
            && s.protected_high_memory_ratio > 0.0
            && s.protected_memory_cap_ratio >= s.protected_high_memory_ratio
        {
            return Err(
                "survival.protected_memory_cap_ratio must be less than protected_high_memory_ratio"
                    .to_string(),
            );
        }
        if s.protected_high_io_bps == 0 {
            return Err("survival.protected_high_io_bps must be >= 1".to_string());
        }
        for (name, value) in [
            ("mem_pressure_high", s.mem_pressure_high),
            ("cpu_pressure_high", s.cpu_pressure_high),
            ("io_pressure_high", s.io_pressure_high),
        ] {
            if value > 100.0 {
                return Err(format!("survival.{name} must be within 0..=100"));
            }
        }
        if !(0.0 < s.offender_memory_ratio && s.offender_memory_ratio <= 1.0) {
            return Err("survival.offender_memory_ratio must be in (0, 1]".to_string());
        }
        if s.trigger_samples == 0 || s.release_samples == 0 {
            return Err("survival trigger_samples and release_samples must be >= 1".to_string());
        }
        if s.max_offenders == 0 {
            return Err("survival.max_offenders must be >= 1".to_string());
        }
        if !s.reserve_cpus.is_finite() || s.reserve_cpus < 0.0 {
            return Err("survival.reserve_cpus must be >= 0".to_string());
        }
        if !(1..=10_000).contains(&s.critical_cpu_weight) {
            return Err("survival.critical_cpu_weight must be in 1..=10000".to_string());
        }
        for (name, value) in [
            ("offender_io_read_bps", s.offender_io_read_bps),
            ("offender_io_write_bps", s.offender_io_write_bps),
            ("offender_io_read_iops", s.offender_io_read_iops),
            ("offender_io_write_iops", s.offender_io_write_iops),
        ] {
            if value == 0 {
                return Err(format!("survival.{name} must be >= 1"));
            }
        }
        if s.enable_memory_max && s.memory_max_ratio < 1.0 {
            return Err(
                "survival.memory_max_ratio must be >= 1.0 when enable_memory_max is true"
                    .to_string(),
            );
        }
        for list_name in ["protected_cgroups", "exclude_cgroups"] {
            let list = if list_name == "protected_cgroups" {
                &s.protected_cgroups
            } else {
                &s.exclude_cgroups
            };
            for path in list {
                validate_cgroup_path(&format!("survival.{list_name} entry"), path)?;
            }
        }
        Ok(())
    }

    fn validate_general(&self) -> Result<(), String> {
        let level = self.general.log_level.to_ascii_lowercase();
        if !matches!(
            level.as_str(),
            "error" | "warn" | "info" | "debug" | "trace"
        ) {
            return Err(format!(
                "general.log_level must be one of error|warn|info|debug|trace, got `{}`",
                self.general.log_level
            ));
        }
        let language = self.general.language.trim();
        if language.is_empty()
            || !language
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "general.language must be \"auto\" or a locale code like en / zh-CN, got `{}`",
                self.general.language
            ));
        }
        Ok(())
    }

    fn validate_monitor(&self) -> Result<(), String> {
        let interval = self.monitor.interval_ms;
        if !(250..=5000).contains(&interval) {
            return Err(format!(
                "monitor.interval_ms must be in 250..=5000, got {interval}"
            ));
        }
        if self.monitor.devices.is_empty() {
            return Err("monitor.devices must not be empty".to_string());
        }
        for dev in &self.monitor.devices {
            if dev == "auto" {
                continue;
            }
            dev.parse::<DeviceId>()
                .map_err(|e| format!("monitor.devices: {e}"))?;
        }
        Ok(())
    }

    fn validate_protection(&self) -> Result<(), String> {
        for pattern in &self.protection.critical_processes {
            validate_process_pattern(pattern)
                .map_err(|e| format!("protection.critical_processes: {e}"))?;
        }
        for path in &self.protection.protected_cgroups {
            validate_cgroup_path("protection.protected_cgroups entry", path)?;
        }
        Ok(())
    }

    fn validate_priority(&self) -> Result<(), String> {
        let ranks = self.resolved_class_ranks();

        for (name, class) in &self.priority.classes {
            if class.rank.is_none() && !BUILTIN_CLASSES.iter().any(|(b, _)| b == name) {
                return Err(format!(
                    "priority.classes.{name}.rank is required for custom classes"
                ));
            }
            validate_class_limits(name, class, &self.limits)?;
        }

        let mut seen_ranks = BTreeSet::new();
        for (name, rank) in &ranks {
            if !seen_ranks.insert(*rank) {
                return Err(format!(
                    "priority classes must have unique ranks (duplicate rank {rank} on class `{name}`)"
                ));
            }
        }

        if !ranks.contains_key(&self.priority.default_class) {
            return Err(format!(
                "priority.default_class `{}` is not a defined class",
                self.priority.default_class
            ));
        }
        if !ranks.contains_key(&self.priority.protect_class) {
            return Err(format!(
                "priority.protect_class `{}` is not a defined class",
                self.priority.protect_class
            ));
        }

        for (idx, rule) in self.priority.rules.iter().enumerate() {
            let ctx = format!("priority.rules[{idx}]");
            if !ranks.contains_key(&rule.class) {
                return Err(format!(
                    "{ctx}.class `{}` is not a defined class",
                    rule.class
                ));
            }
            let has_matcher = !rule.comm.is_empty()
                || !rule.exe.is_empty()
                || rule.cgroup_prefix.is_some()
                || rule.uid.is_some();
            if !has_matcher {
                return Err(format!(
                    "{ctx} must specify at least one of comm, exe, cgroup_prefix, uid"
                ));
            }
            validate_string_list(&ctx, "comm", &rule.comm)?;
            validate_string_list(&ctx, "exe", &rule.exe)?;
            for exe in &rule.exe {
                if !exe.starts_with('/') {
                    return Err(format!("{ctx}.exe entry `{exe}` must be an absolute path"));
                }
            }
            if let Some(prefix) = &rule.cgroup_prefix {
                validate_cgroup_path(&format!("{ctx}.cgroup_prefix"), prefix)?;
            }
        }
        Ok(())
    }

    fn validate_policy(&self) -> Result<(), String> {
        let p = &self.policy;
        for (name, value) in [
            ("psi_high", p.psi_high),
            ("psi_low", p.psi_low),
            ("psi_full_high", p.psi_full_high),
        ] {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return Err(format!("policy.{name} must be within 0..=100, got {value}"));
            }
        }
        if p.psi_low >= p.psi_high {
            return Err(format!(
                "policy.psi_low ({}) must be less than policy.psi_high ({})",
                p.psi_low, p.psi_high
            ));
        }
        for (name, value) in [
            ("enter_samples", p.enter_samples),
            ("release_samples", p.release_samples),
            ("tighten_after_samples", p.tighten_after_samples),
            ("max_tighten_steps", p.max_tighten_steps),
        ] {
            if value == 0 {
                return Err(format!("policy.{name} must be >= 1"));
            }
        }
        if !(0.0 < p.tighten_factor && p.tighten_factor < 1.0) {
            return Err(format!(
                "policy.tighten_factor must be in (0, 1), got {}",
                p.tighten_factor
            ));
        }
        if p.max_throttled == 0 {
            return Err("policy.max_throttled must be >= 1".to_string());
        }
        if p.offender_min_bps == 0 {
            return Err("policy.offender_min_bps must be >= 1".to_string());
        }
        Ok(())
    }

    fn validate_limits(&self) -> Result<(), String> {
        let l = &self.limits;
        validate_pair(
            "limits.read_bps/floor_read_bps",
            l.read_bps,
            l.floor_read_bps,
        )?;
        validate_pair(
            "limits.read_iops/floor_read_iops",
            l.read_iops,
            l.floor_read_iops,
        )?;
        validate_pair(
            "limits.write_bps/floor_write_bps",
            l.write_bps,
            l.floor_write_bps,
        )?;
        validate_pair(
            "limits.write_iops/floor_write_iops",
            l.write_iops,
            l.floor_write_iops,
        )?;

        for (key, overrides) in &l.devices {
            key.parse::<DeviceId>()
                .map_err(|e| format!("limits.devices: {e}"))?;
            validate_pair(
                &format!("limits.devices.{key}.read_bps/floor_read_bps"),
                overrides.read_bps.or(l.read_bps),
                overrides.floor_read_bps.or(l.floor_read_bps),
            )?;
            validate_pair(
                &format!("limits.devices.{key}.read_iops/floor_read_iops"),
                overrides.read_iops.or(l.read_iops),
                overrides.floor_read_iops.or(l.floor_read_iops),
            )?;
            validate_pair(
                &format!("limits.devices.{key}.write_bps/floor_write_bps"),
                overrides.write_bps.or(l.write_bps),
                overrides.floor_write_bps.or(l.floor_write_bps),
            )?;
            validate_pair(
                &format!("limits.devices.{key}.write_iops/floor_write_iops"),
                overrides.write_iops.or(l.write_iops),
                overrides.floor_write_iops.or(l.floor_write_iops),
            )?;
        }
        Ok(())
    }
}

/// 深度合并两个 TOML 值：表递归合并、数组拼接（append）、标量后者覆盖。
fn merge_value(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_table), toml::Value::Table(overlay_table)) => {
            for (key, value) in overlay_table {
                match base_table.get_mut(&key) {
                    Some(existing) => merge_value(existing, value),
                    None => {
                        base_table.insert(key, value);
                    }
                }
            }
        }
        (toml::Value::Array(base_array), toml::Value::Array(overlay_array)) => {
            base_array.extend(overlay_array);
        }
        (base_value, overlay_value) => {
            *base_value = overlay_value;
        }
    }
}

/// Validate an absolute cgroup path and reject `.`/`..`/empty segments so
/// configuration cannot escape `/sys/fs/cgroup` through path traversal.
/// Validate a protected-process matching pattern (comm/exe glob).
///
/// Rejects empty/overlong patterns, control characters, and patterns made only
/// of wildcards or path separators (for example `*`, `?`, `/*`). Such patterns
/// would match every process and silently disable the survival guard's ability
/// to select any offender.
pub fn validate_process_pattern(pattern: &str) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("protected process pattern must not be empty".to_string());
    }
    if pattern.chars().count() > 200 {
        return Err("protected process pattern is too long (max 200 characters)".to_string());
    }
    if pattern.chars().any(|c| c.is_control()) {
        return Err("protected process pattern must not contain control characters".to_string());
    }
    if !pattern.chars().any(|c| c.is_alphanumeric()) {
        return Err(
            "protected process pattern must contain at least one literal process-name character (wildcards or path separators alone are not allowed)"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_cgroup_path(context: &str, path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err(format!(
            "{context} `{path}` must be an absolute cgroup path"
        ));
    }
    if path == "/" {
        return Ok(());
    }
    for segment in path.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "{context} `{path}` contains an invalid path segment (empty, `.` or `..`)"
            ));
        }
    }
    Ok(())
}

fn validate_string_list(ctx: &str, field: &str, values: &[String]) -> Result<(), String> {
    for value in values {
        if value.trim().is_empty() {
            return Err(format!("{ctx}.{field} entries must be non-empty strings"));
        }
    }
    Ok(())
}

fn validate_pair(
    context: &str,
    initial: Option<LimitValue>,
    floor: Option<LimitValue>,
) -> Result<(), String> {
    match (initial, floor) {
        (Some(LimitValue::Limited(i)), Some(LimitValue::Limited(f))) => {
            if f > i {
                return Err(format!(
                    "{context}: floor ({f}) must not exceed initial limit ({i})"
                ));
            }
        }
        (Some(LimitValue::Max) | None, Some(LimitValue::Limited(f))) if f > 0 => {
            return Err(format!(
                "{context}: floor ({f}) is set while the dimension is unbounded (max/unset)"
            ));
        }
        _ => {}
    }
    Ok(())
}

fn validate_class_limits(
    name: &str,
    class: &ClassConfig,
    global: &LimitsConfig,
) -> Result<(), String> {
    for (field, value) in [
        ("ceiling_read_bps", class.ceiling_read_bps),
        ("ceiling_read_iops", class.ceiling_read_iops),
        ("ceiling_write_bps", class.ceiling_write_bps),
        ("ceiling_write_iops", class.ceiling_write_iops),
    ] {
        if let Some(LimitValue::Limited(v)) = value
            && v == 0
        {
            return Err(format!("priority.classes.{name}.{field} must be > 0"));
        }
    }

    for (dim, ceiling, floor) in [
        (
            "read_bps",
            class.ceiling_read_bps,
            class.floor_read_bps.or(global.floor_read_bps),
        ),
        (
            "read_iops",
            class.ceiling_read_iops,
            class.floor_read_iops.or(global.floor_read_iops),
        ),
        (
            "write_bps",
            class.ceiling_write_bps,
            class.floor_write_bps.or(global.floor_write_bps),
        ),
        (
            "write_iops",
            class.ceiling_write_iops,
            class.floor_write_iops.or(global.floor_write_iops),
        ),
    ] {
        if let (Some(LimitValue::Limited(c)), Some(LimitValue::Limited(f))) = (ceiling, floor)
            && f > c
        {
            return Err(format!(
                "priority.classes.{name}: floor_{dim} ({f}) must not exceed ceiling_{dim} ({c})"
            ));
        }
    }

    for (key, device) in &class.devices {
        key.parse::<DeviceId>()
            .map_err(|e| format!("priority.classes.{name}.devices: {e}"))?;
        for (dim, ceiling, floor) in [
            (
                "read_bps",
                device.ceiling_read_bps.or(class.ceiling_read_bps),
                device.floor_read_bps.or(class.floor_read_bps),
            ),
            (
                "read_iops",
                device.ceiling_read_iops.or(class.ceiling_read_iops),
                device.floor_read_iops.or(class.floor_read_iops),
            ),
            (
                "write_bps",
                device.ceiling_write_bps.or(class.ceiling_write_bps),
                device.floor_write_bps.or(class.floor_write_bps),
            ),
            (
                "write_iops",
                device.ceiling_write_iops.or(class.ceiling_write_iops),
                device.floor_write_iops.or(class.floor_write_iops),
            ),
        ] {
            if let (Some(LimitValue::Limited(c)), Some(LimitValue::Limited(f))) = (ceiling, floor)
                && f > c
            {
                return Err(format!(
                    "priority.classes.{name}.devices.{key}: floor_{dim} ({f}) must not exceed ceiling_{dim} ({c})"
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[general]`：日志级别、IPC socket、运行状态目录、dry-run。
pub struct GeneralConfig {
    pub log_level: String,
    /// 用户界面输出语言：`"auto"`（按 LC_ALL/LC_MESSAGES/LANG 检测）或语言包代码（如 `en`、`zh-CN`）。
    pub language: String,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    /// Dedicated config file written by vitalguard-rs on behalf of vitalguard-rs-gui.
    pub gui_config_path: PathBuf,
    pub dry_run: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            language: "auto".to_string(),
            socket: PathBuf::from(DEFAULT_SOCKET_PATH),
            state_dir: PathBuf::from(DEFAULT_STATE_DIR),
            gui_config_path: PathBuf::from(DEFAULT_GUI_CONFIG_PATH),
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[monitor]`：采样周期、受管设备列表、是否读取 `io.stat`。
pub struct MonitorConfig {
    pub interval_ms: u64,
    pub devices: Vec<String>,
    pub collect_io_stat: bool,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            interval_ms: 1000,
            devices: vec!["auto".to_string()],
            collect_io_stat: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[protection]`：关键进程模式与显式保护的 cgroup 路径。
pub struct ProtectionConfig {
    /// 关键进程匹配模式（精确 comm 或简单 glob）；**没有代码内置默认值**，必须来自配置文件。
    pub critical_processes: Vec<String>,
    pub protected_cgroups: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PriorityConfig {
    pub default_class: String,
    pub protect_class: String,
    pub classes: BTreeMap<String, ClassConfig>,
    pub rules: Vec<PriorityRule>,
}

impl Default for PriorityConfig {
    fn default() -> Self {
        Self {
            default_class: "normal".to_string(),
            protect_class: "critical".to_string(),
            classes: BTreeMap::new(),
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[[priority.rules]]`：按 comm/exe/cgroup_prefix/uid 匹配进程并赋予优先级类；同规则条件为 AND，先声明先命中。
pub struct PriorityRule {
    pub class: String,
    pub comm: Vec<String>,
    pub exe: Vec<String>,
    pub cgroup_prefix: Option<String>,
    pub uid: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[priority.classes.<name>]`：优先级类的 rank、ceiling/floor 上限与按设备覆盖。
pub struct ClassConfig {
    pub rank: Option<u16>,
    pub ceiling_read_bps: Option<LimitValue>,
    pub ceiling_read_iops: Option<LimitValue>,
    pub ceiling_write_bps: Option<LimitValue>,
    pub ceiling_write_iops: Option<LimitValue>,
    pub floor_read_bps: Option<LimitValue>,
    pub floor_read_iops: Option<LimitValue>,
    pub floor_write_bps: Option<LimitValue>,
    pub floor_write_iops: Option<LimitValue>,
    pub weight: Option<u32>,
    pub devices: BTreeMap<String, ClassDeviceLimits>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClassDeviceLimits {
    pub ceiling_read_bps: Option<LimitValue>,
    pub ceiling_read_iops: Option<LimitValue>,
    pub ceiling_write_bps: Option<LimitValue>,
    pub ceiling_write_iops: Option<LimitValue>,
    pub floor_read_bps: Option<LimitValue>,
    pub floor_read_iops: Option<LimitValue>,
    pub floor_write_bps: Option<LimitValue>,
    pub floor_write_iops: Option<LimitValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[policy]`：I/O 拥塞反馈状态机阈值、优先级抢占参数。
pub struct PolicyConfig {
    pub psi_high: f64,
    pub psi_low: f64,
    pub psi_full_high: f64,
    pub enter_samples: u32,
    pub release_samples: u32,
    pub tighten_after_samples: u32,
    pub tighten_factor: f64,
    pub max_tighten_steps: u32,
    pub cooldown_secs: u64,
    pub min_active_secs: u64,
    pub max_throttled: usize,
    pub offender_metric: OffenderMetric,
    pub offender_min_bps: u64,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            psi_high: 15.0,
            psi_low: 5.0,
            psi_full_high: 10.0,
            enter_samples: 2,
            release_samples: 5,
            tighten_after_samples: 3,
            tighten_factor: 0.5,
            max_tighten_steps: 3,
            cooldown_secs: 10,
            min_active_secs: 3,
            max_throttled: 4,
            offender_metric: OffenderMetric::Total,
            offender_min_bps: 2 * MIB,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OffenderMetric {
    #[default]
    Total,
    Read,
    Write,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[limits]`：默认动态限流上限/保底以及按设备覆盖。
pub struct LimitsConfig {
    pub read_bps: Option<LimitValue>,
    pub read_iops: Option<LimitValue>,
    pub floor_read_bps: Option<LimitValue>,
    pub floor_read_iops: Option<LimitValue>,
    pub write_bps: Option<LimitValue>,
    pub write_iops: Option<LimitValue>,
    pub floor_write_bps: Option<LimitValue>,
    pub floor_write_iops: Option<LimitValue>,
    pub devices: BTreeMap<String, LimitOverrides>,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            read_bps: Some(LimitValue::Limited(40 * MIB)),
            read_iops: Some(LimitValue::Limited(4000)),
            floor_read_bps: Some(LimitValue::Limited(8 * MIB)),
            floor_read_iops: Some(LimitValue::Limited(500)),
            write_bps: Some(LimitValue::Limited(20 * MIB)),
            write_iops: Some(LimitValue::Limited(2000)),
            floor_write_bps: Some(LimitValue::Limited(4 * MIB)),
            floor_write_iops: Some(LimitValue::Limited(300)),
            devices: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitOverrides {
    pub read_bps: Option<LimitValue>,
    pub read_iops: Option<LimitValue>,
    pub write_bps: Option<LimitValue>,
    pub write_iops: Option<LimitValue>,
    pub floor_read_bps: Option<LimitValue>,
    pub floor_read_iops: Option<LimitValue>,
    pub floor_write_bps: Option<LimitValue>,
    pub floor_write_iops: Option<LimitValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[isolation]`：整组限流 / PID 级隔离模式（M4 生效）。
pub struct IsolationConfig {
    pub mode: IsolationMode,
    pub return_on_release: bool,
}

impl Default for IsolationConfig {
    fn default() -> Self {
        Self {
            mode: IsolationMode::Auto,
            return_on_release: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IsolationMode {
    Group,
    Process,
    #[default]
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[systemd]`：systemd 临时 scope 开关与命名前缀（M4 生效）。
pub struct SystemdConfig {
    pub enabled: bool,
    pub scope_prefix: String,
}

impl Default for SystemdConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scope_prefix: "vitalguard-rs-throttle-".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// `[experimental]`：默认关闭的实验特性（io.latency、vm.dirty_* 调优）。
pub struct ExperimentalConfig {
    pub io_latency_enabled: bool,
    pub io_latency_target_ms: u64,
    pub dirty_tuning_enabled: bool,
    pub dirty_background_bytes: u64,
    pub dirty_bytes: u64,
}

impl Default for ExperimentalConfig {
    fn default() -> Self {
        Self {
            io_latency_enabled: false,
            io_latency_target_ms: 25,
            dirty_tuning_enabled: false,
            dirty_background_bytes: 64 * MIB,
            dirty_bytes: 256 * MIB,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cfg(text: &str) -> Result<Config, String> {
        let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.validate()?;
        Ok(cfg)
    }

    #[test]
    fn default_config_is_valid() {
        let cfg = Config::default();
        cfg.validate().expect("defaults must be valid");
        let ranks = cfg.resolved_class_ranks();
        assert_eq!(ranks["critical"], 0);
        assert_eq!(ranks["interactive"], 1);
        assert_eq!(ranks["normal"], 2);
        assert_eq!(ranks["bulk"], 3);
        assert_eq!(cfg.policy.offender_metric, OffenderMetric::Total);
        assert_eq!(cfg.monitor.interval_ms, 1000);
    }

    #[test]
    fn parses_empty_document_with_defaults() {
        let cfg = parse_cfg("").expect("empty config");
        assert_eq!(cfg.general.log_level, "info");
        assert_eq!(cfg.limits.write_bps, Some(LimitValue::Limited(20 * MIB)));
    }

    #[test]
    fn parses_max_limit_values() {
        let cfg = parse_cfg(
            r#"
[limits]
read_bps = "max"
floor_read_bps = "max"
"#,
        )
        .expect("max values should parse");
        assert_eq!(cfg.limits.read_bps, Some(LimitValue::Max));
        assert_eq!(cfg.limits.floor_read_bps, Some(LimitValue::Max));
    }

    #[test]
    fn rejects_floor_above_initial() {
        let err = parse_cfg(
            r#"
[limits]
write_bps = 100
floor_write_bps = 200
"#,
        )
        .unwrap_err();
        assert!(err.contains("floor"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_floor_with_unbounded_initial() {
        let err = parse_cfg(
            r#"
[limits]
write_bps = "max"
floor_write_bps = 200
"#,
        )
        .unwrap_err();
        assert!(err.contains("unbounded"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_unknown_fields() {
        let err = parse_cfg(
            r#"
[policy]
psi_hgih = 20.0
"#,
        )
        .unwrap_err();
        assert!(err.contains("unknown field"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_invalid_psi_thresholds() {
        let err = parse_cfg(
            r#"
[policy]
psi_high = 5.0
psi_low = 10.0
"#,
        )
        .unwrap_err();
        assert!(err.contains("psi_low"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_broad_or_malformed_protected_process_patterns() {
        for bad in ["*", "?", "**", "/*", "*/", "?", "*.*", "foo\nbar"] {
            let mut cfg = Config::default();
            cfg.protection.critical_processes = vec![bad.to_string()];
            assert!(
                cfg.validate().is_err(),
                "pattern `{bad}` should be rejected"
            );
        }
        for ok in [
            "kwin_*",
            "/usr/bin/my-app",
            "sshd-session",
            "org_kde_powerdevil",
        ] {
            validate_process_pattern(ok).unwrap();
        }
    }

    #[test]
    fn rejects_invalid_interval_and_factor() {
        assert!(parse_cfg("[monitor]\ninterval_ms = 100\n").is_err());
        assert!(parse_cfg("[policy]\ntighten_factor = 1.5\n").is_err());
        assert!(parse_cfg("[policy]\ntighten_factor = 0.0\n").is_err());
        assert!(parse_cfg("[policy]\nenter_samples = 0\n").is_err());
    }

    #[test]
    fn parses_priority_classes_and_rules() {
        let cfg = parse_cfg(
            r#"
[priority]
default_class = "normal"
protect_class = "critical"

[priority.classes.critical]
rank = 0
ceiling_write_bps = 419430400
ceiling_write_iops = 30000

[priority.classes.bulk]
rank = 3

[[priority.rules]]
class = "bulk"
comm = ["cargo", "rustc"]

[[priority.rules]]
class = "bulk"
exe = ["/usr/bin/rsync"]
cgroup_prefix = "/system.slice/backup.service"
uid = 1000
"#,
        )
        .expect("priority config should parse");
        let ranks = cfg.resolved_class_ranks();
        assert_eq!(ranks["critical"], 0);
        assert_eq!(ranks["bulk"], 3);
        assert_eq!(cfg.priority.rules.len(), 2);
        assert_eq!(
            cfg.priority.classes["critical"].ceiling_write_bps,
            Some(LimitValue::Limited(419_430_400))
        );
    }

    #[test]
    fn rejects_priority_errors() {
        // Unknown class referenced by rule.
        assert!(
            parse_cfg("[[priority.rules]]\nclass = \"nope\"\ncomm = [\"x\"]\n")
                .unwrap_err()
                .contains("not a defined class")
        );
        // Rule without matcher.
        assert!(parse_cfg("[[priority.rules]]\nclass = \"bulk\"\n").is_err());
        // Relative exe.
        assert!(
            parse_cfg("[[priority.rules]]\nclass = \"bulk\"\nexe = [\"rsync\"]\n")
                .unwrap_err()
                .contains("absolute")
        );
        // Duplicate rank.
        assert!(
            parse_cfg("[priority.classes.bulk]\nrank = 0\n")
                .unwrap_err()
                .contains("unique ranks")
        );
        // Custom class without rank.
        assert!(
            parse_cfg("[priority.classes.db]\n")
                .unwrap_err()
                .contains("rank is required")
        );
        // Unknown default class.
        assert!(
            parse_cfg("[priority]\ndefault_class = \"missing\"\n")
                .unwrap_err()
                .contains("default_class")
        );
        // Floor above class ceiling.
        let err =
            parse_cfg("[priority.classes.bulk]\nfloor_write_bps = 500\nceiling_write_bps = 100\n")
                .unwrap_err();
        assert!(err.contains("floor_write_bps"), "unexpected error: {err}");
    }

    #[test]
    fn accepts_custom_class_and_device_overrides() {
        let cfg = parse_cfg(
            r#"
[priority.classes.db]
rank = 4
ceiling_write_bps = 10000000
[priority.classes.db.devices."253:0"]
ceiling_write_bps = 20000000
[limits.devices."253:0"]
write_bps = 10000000
"#,
        )
        .expect("custom class should parse");
        assert_eq!(cfg.resolved_class_ranks()["db"], 4);
        assert_eq!(
            cfg.limits.devices["253:0"].write_bps,
            Some(LimitValue::Limited(10_000_000))
        );
    }

    #[test]
    fn rejects_invalid_device_and_cgroup_paths() {
        assert!(parse_cfg("[monitor]\ndevices = [\"nvme0n1\"]\n").is_err());
        assert!(parse_cfg("[protection]\nprotected_cgroups = [\"relative/path\"]\n").is_err());
        assert!(parse_cfg("[limits.devices.\"bad\"]\nwrite_bps = 10\n").is_err());
        // Path traversal or malformed segments must be rejected.
        assert!(
            parse_cfg("[survival]\nprotected_cgroups = [\"/system.slice/../../../etc\"]\n")
                .is_err()
        );
        assert!(parse_cfg("[survival]\nexclude_cgroups = [\"/system.slice/./x\"]\n").is_err());
        assert!(parse_cfg("[protection]\nprotected_cgroups = [\"/a//b\"]\n").is_err());
        assert!(
            parse_cfg("[[priority.rules]]\nclass = \"bulk\"\ncgroup_prefix = \"/a/../b\"\n")
                .is_err()
        );
    }

    #[test]
    fn device_override_floor_validation_uses_effective_initial() {
        assert!(parse_cfg("[limits.devices.\"253:0\"]\nfloor_write_bps = 30000000\n").is_err());
        assert!(
            parse_cfg(
                "[limits.devices.\"253:0\"]\nwrite_bps = 40000000\nfloor_write_bps = 30000000\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn load_optional_missing_uses_defaults() {
        let cfg = Config::load_optional(Path::new("/nonexistent/vitalguard-rs/config.toml"))
            .expect("missing optional config should use defaults");
        assert_eq!(cfg.monitor.interval_ms, 1000);
    }

    #[test]
    fn load_required_missing_is_error() {
        let err =
            Config::load_required(Path::new("/nonexistent/vitalguard-rs/config.toml")).unwrap_err();
        assert!(matches!(err, ConfigError::NotFound { .. }));
    }

    #[test]
    fn general_language_validation() {
        assert_eq!(Config::default().general.language, "auto");
        assert!(parse_cfg("[general]\nlanguage = \"zh-CN\"\n").is_ok());
        assert!(parse_cfg("[general]\nlanguage = \"en\"\n").is_ok());
        assert!(parse_cfg("[general]\nlanguage = \"bad lang\"\n").is_err());
        assert!(parse_cfg("[general]\nlanguage = \"\"\n").is_err());
    }

    #[test]
    fn default_config_has_no_hardcoded_processes() {
        let cfg = Config::default();
        assert!(cfg.protection.critical_processes.is_empty());
        assert!(cfg.survival.protected_cgroups.is_empty());
        assert!(cfg.survival.exclude_cgroups.is_empty());
    }

    #[test]
    fn loads_multiple_files_with_append_arrays_and_scalar_override() {
        let dir = std::env::temp_dir().join(format!("vitalguard-rs-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.toml");
        let b = dir.join("b.toml");
        std::fs::write(
            &a,
            r#"
[protection]
critical_processes = ["alpha", "shared"]
[survival]
protected_cgroups = ["/a"]
[monitor]
interval_ms = 1500
[policy]
psi_high = 25.0
[priority.classes.critical]
ceiling_write_bps = 10485760
"#,
        )
        .unwrap();
        std::fs::write(
            &b,
            r#"
[protection]
critical_processes = ["beta", "shared"]
[survival]
protected_cgroups = ["/b"]
[monitor]
interval_ms = 750
[priority.classes.critical]
ceiling_read_bps = 20971520
[[priority.rules]]
class = "bulk"
comm = ["cargo"]
"#,
        )
        .unwrap();
        let cfg = Config::load_files(&[a.clone(), b.clone()]).expect("merged config");
        let _ = std::fs::remove_dir_all(&dir);

        // 数组按顺序拼接（append）。
        assert_eq!(
            cfg.protection.critical_processes,
            vec!["alpha", "shared", "beta", "shared"]
        );
        assert_eq!(cfg.survival.protected_cgroups, vec!["/a", "/b"]);
        assert_eq!(cfg.priority.rules.len(), 1);
        // 标量后者覆盖前者。
        assert_eq!(cfg.monitor.interval_ms, 750);
        // 前一份文件独有的标量保留。
        assert_eq!(cfg.policy.psi_high, 25.0);
        // 表递归合并（同一 class 的不同字段都保留）。
        let critical = &cfg.priority.classes["critical"];
        assert_eq!(
            critical.ceiling_write_bps,
            Some(LimitValue::Limited(10_485_760))
        );
        assert_eq!(
            critical.ceiling_read_bps,
            Some(LimitValue::Limited(20_971_520))
        );
    }

    #[test]
    fn load_files_missing_or_invalid_file_is_error() {
        let dir =
            std::env::temp_dir().join(format!("vitalguard-rs-merge-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.toml");
        let bad = dir.join("bad.toml");
        std::fs::write(&good, "[monitor]\ninterval_ms = 800\n").unwrap();
        std::fs::write(&bad, "[policy]\npsi_high = 1.0\npsi_low = 5.0\n").unwrap();

        let missing = dir.join("missing.toml");
        let err = Config::load_files(&[good.clone(), missing]).unwrap_err();
        assert!(matches!(err, ConfigError::NotFound { .. }));

        let err = Config::load_files(&[good.clone(), bad]).unwrap_err();
        assert!(
            err.to_string().contains("psi_low"),
            "unexpected error: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shipped_config_files_load_and_contribute_lists() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cfg = Config::load_files(&[
            root.join("config/10-system.toml"),
            root.join("config/20-desktop.toml"),
        ])
        .expect("shipped config files should load");
        assert!(
            cfg.protection
                .critical_processes
                .iter()
                .any(|p| p == "sshd")
        );
        assert!(
            cfg.protection
                .critical_processes
                .iter()
                .any(|p| p == "kwin_wayland")
        );
        assert!(
            cfg.survival
                .protected_cgroups
                .iter()
                .any(|p| p == "/system.slice/ssh.service")
        );
    }

    #[test]
    fn loads_directory_non_recursive_sorted_and_ignores_non_toml() {
        let dir = std::env::temp_dir().join(format!("vitalguard-rs-dir-{}", std::process::id()));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            dir.join("10-a.toml"),
            "[monitor]\ninterval_ms = 1500\n[protection]\ncritical_processes = [\"alpha\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("20-b.toml"),
            "[protection]\ncritical_processes = [\"beta\"]\n",
        )
        .unwrap();
        std::fs::write(dir.join("README.md"), "not toml at all [[[").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
        // 子目录中的 toml 不应被递归加载（其 interval_ms 若被加载会覆盖为 200）。
        std::fs::write(sub.join("30-c.toml"), "[monitor]\ninterval_ms = 200\n").unwrap();
        let extra = dir
            .parent()
            .unwrap()
            .join(format!("vitalguard-rs-extra-{}.toml", std::process::id()));
        std::fs::write(
            &extra,
            "[monitor]\ninterval_ms = 900\n[protection]\ncritical_processes = [\"gamma\"]\n",
        )
        .unwrap();

        let cfg = Config::load_files(std::slice::from_ref(&dir)).expect("directory config");
        assert_eq!(cfg.monitor.interval_ms, 1500);
        assert_eq!(cfg.protection.critical_processes, vec!["alpha", "beta"]);

        // 混合：目录 + 文件，目录展开为排序后的文件，之后继续加载跟随的文件。
        let cfg = Config::load_files(&[dir.clone(), extra.clone()]).expect("dir + file");
        assert_eq!(cfg.monitor.interval_ms, 900);
        assert_eq!(
            cfg.protection.critical_processes,
            vec!["alpha", "beta", "gamma"]
        );

        // 单独的 extra.toml 之外，目录展开结果顺序应为 10-a.toml、20-b.toml。
        let files = Config::expand_paths(&[dir.clone(), extra.clone()]).unwrap();
        assert_eq!(files.len(), 3);
        assert!(files[0].ends_with("10-a.toml"));
        assert!(files[1].ends_with("20-b.toml"));
        assert_eq!(files[2], extra);

        let _ = std::fs::remove_file(&extra);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directory_without_toml_files_is_error() {
        let dir = std::env::temp_dir().join(format!("vitalguard-rs-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "docs").unwrap();
        let err = Config::load_files(std::slice::from_ref(&dir)).unwrap_err();
        assert!(
            err.to_string().contains("no .toml files"),
            "unexpected: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shipped_config_directory_loads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cfg = Config::load_files(&[root.join("config")]).expect("config dir should load");
        assert!(
            cfg.protection
                .critical_processes
                .iter()
                .any(|p| p == "sshd")
        );
        assert!(
            cfg.survival
                .protected_cgroups
                .iter()
                .any(|p| p == "/system.slice/ssh.service")
        );
    }
}
