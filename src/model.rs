#![allow(dead_code)]

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeStatus {
    pub updated_at_unix_ms: u64,
    pub daemon: DaemonStatus,
    pub system: SystemStatus,
    pub survival: SurvivalStatus,
    pub protected_cgroups: Vec<String>,
    pub protection: Vec<ProtectionStatus>,
    pub protected_limits: Vec<ProtectedLimitStatus>,
    pub offenders: Vec<OffenderStatus>,
    pub applied_limits: Vec<AppliedLimitStatus>,
    #[serde(default)]
    pub configured_processes: Vec<String>,
    #[serde(default)]
    pub managed_processes: Vec<String>,
    #[serde(default)]
    pub managed_throttle_processes: Vec<String>,
    #[serde(default)]
    pub survival_settings: SurvivalSettingsStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SurvivalSettingsStatus {
    pub sample_ms: u64,
    pub mem_available_min_ratio: f64,
    pub mem_available_min_bytes: u64,
    pub cpu_pressure_high: f64,
    pub trigger_samples: u32,
    pub release_samples: u32,
    pub cooldown_secs: u64,
    pub rearm_secs: u64,
    pub release_mem_margin_ratio: f64,
    pub release_pressure_ratio: f64,
    pub max_offenders: usize,
    #[serde(default = "default_true")]
    pub dynamic_max_offenders: bool,
    pub reserve_cpus: f64,
    pub apply_io_limits: bool,
    pub offender_io_read_bps: u64,
    pub offender_io_write_bps: u64,
    pub offender_io_read_iops: u64,
    pub offender_io_write_iops: u64,
    pub enable_memory_max: bool,
    #[serde(default = "default_memory_trigger_ratio")]
    pub memory_trigger_ratio: f64,
    #[serde(default = "default_true")]
    pub enable_aggregate_budget: bool,
    #[serde(default = "default_aggregate_swap_cap_ratio")]
    pub aggregate_swap_cap_ratio: f64,
}

fn default_memory_trigger_ratio() -> f64 {
    0.05
}
fn default_true() -> bool {
    true
}
fn default_aggregate_swap_cap_ratio() -> f64 {
    0.15
}

impl Default for SurvivalSettingsStatus {
    fn default() -> Self {
        Self {
            sample_ms: 1000,
            mem_available_min_ratio: 0.10,
            mem_available_min_bytes: 128 * 1024 * 1024,
            cpu_pressure_high: 40.0,
            trigger_samples: 2,
            release_samples: 8,
            cooldown_secs: 5,
            rearm_secs: 10,
            release_mem_margin_ratio: 0.015,
            release_pressure_ratio: 0.75,
            max_offenders: 3,
            dynamic_max_offenders: true,
            reserve_cpus: 1.0,
            apply_io_limits: true,
            offender_io_read_bps: 50 * 1024 * 1024,
            offender_io_write_bps: 20 * 1024 * 1024,
            offender_io_read_iops: 2000,
            offender_io_write_iops: 1000,
            enable_memory_max: false,
            memory_trigger_ratio: 0.05,
            enable_aggregate_budget: true,
            aggregate_swap_cap_ratio: 0.15,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub started_at_unix_ms: u64,
    pub dry_run: bool,
    pub interval_ms: u64,
    pub socket: String,
    #[serde(default)]
    pub gui_config_path: String,
    #[serde(default)]
    pub config_files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SystemStatus {
    pub mem_total_kb: u64,
    pub mem_available_kb: u64,
    pub mem_free_kb: u64,
    pub dirty_kb: u64,
    pub writeback_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub io_psi_some_avg10: f64,
    pub io_psi_full_avg10: f64,
    pub cpu_psi_some_avg10: Option<f64>,
    pub cpu_psi_full_avg10: Option<f64>,
    pub memory_psi_some_avg10: Option<f64>,
    pub memory_psi_full_avg10: Option<f64>,
    #[serde(default)]
    pub devices: Vec<DeviceStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceStatus {
    pub id: String,
    pub name: Option<String>,
    #[serde(default)]
    pub mountpoints: Vec<String>,
    pub rotational: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SurvivalStatus {
    pub state: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    pub active_since_unix_ms: Option<u64>,
    pub rearm_remaining_secs: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IoLimitStatus {
    pub read_bps: u64,
    pub write_bps: u64,
    pub read_iops: u64,
    pub write_iops: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProtectionStatus {
    pub cgroup: String,
    pub cpu_weight: u32,
    pub memory_low_bytes: u64,
    #[serde(default)]
    pub memory_min_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CpuMaxStatus {
    pub quota_usec: u64,
    pub period_usec: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProtectedLimitStatus {
    pub cgroup: String,
    pub cpu_max: Option<CpuMaxStatus>,
    pub memory_high_bytes: Option<u64>,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OffenderStatus {
    pub cgroup: String,
    pub cpu_quota_usec: u64,
    pub cpu_period_usec: u64,
    #[serde(default)]
    pub cpu_weight: u32,
    pub memory_high_bytes: u64,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppliedLimitStatus {
    pub cgroup: String,
    pub file: String,
    pub current: String,
    pub original: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileProcessRules {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub critical_processes: Vec<String>,
    #[serde(default)]
    pub throttle_processes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProcessInfoStatus {
    pub pid: u32,
    pub comm: String,
    pub exe: Option<String>,
    pub uid: u32,
    pub cgroup: String,
    pub kind: String,
    #[serde(default)]
    pub priority_class: String,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryRecord {
    Event {
        ts: u64,
        event: String,
        state: String,
        #[serde(default)]
        reasons: Vec<String>,
        #[serde(default)]
        offenders: Vec<String>,
        #[serde(default)]
        message: Option<String>,
    },
    Sample {
        ts: u64,
        state: String,
        cpu_psi_some_avg10: Option<f64>,
        memory_psi_some_avg10: Option<f64>,
        io_psi_some_avg10: f64,
        mem_available_kb: u64,
        mem_total_kb: u64,
        protected_cgroups: usize,
        offenders: usize,
        applied_limits: usize,
    },
}

impl HistoryRecord {
    pub fn ts(&self) -> u64 {
        match self {
            HistoryRecord::Event { ts, .. } | HistoryRecord::Sample { ts, .. } => *ts,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistorySample {
    pub ts: u64,
    pub state: String,
    pub cpu_psi_some_avg10: Option<f64>,
    pub memory_psi_some_avg10: Option<f64>,
    pub io_psi_some_avg10: f64,
    pub mem_available_kb: u64,
    pub mem_total_kb: u64,
    pub protected_cgroups: usize,
    pub offenders: usize,
    pub applied_limits: usize,
}
