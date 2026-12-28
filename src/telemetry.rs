//! Read-only telemetry data structures shared with GUI clients over IPC.
//!
//! The daemon serves these structures via a Unix domain socket (`ipc` module)
//! and keeps recent history in an in-memory ring buffer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const STATUS_SCHEMA_VERSION: u32 = 1;
pub const HISTORY_SAMPLE_INTERVAL: Duration = Duration::from_secs(10);

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeStatus {
    pub schema_version: u32,
    pub updated_at_unix_ms: u64,
    pub daemon: DaemonStatus,
    pub system: SystemStatus,
    pub survival: SurvivalStatus,
    pub protected_cgroups: Vec<String>,
    pub protection: Vec<ProtectionStatus>,
    pub protected_limits: Vec<ProtectedLimitStatus>,
    pub offenders: Vec<OffenderStatus>,
    pub applied_limits: Vec<AppliedLimitStatus>,
    /// Effective merged protected patterns from all loaded config files.
    pub configured_processes: Vec<String>,
    /// Protected patterns managed by the GUI config file.
    pub managed_processes: Vec<String>,
    /// "优先限制" patterns managed by the GUI config file (priority rule class bulk).
    #[serde(default)]
    pub managed_throttle_processes: Vec<String>,
    /// Effective survival/protection parameters shown and edited by the GUI.
    #[serde(default)]
    pub survival_settings: SurvivalSettingsStatus,
}

/// Effective `[survival]` parameters exposed to the GUI protection-settings page.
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
    /// Only-memory-triggered offenders must hold at least this fraction of MemTotal.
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonStatus {
    pub pid: u32,
    pub started_at_unix_ms: u64,
    pub dry_run: bool,
    pub interval_ms: u64,
    pub socket: String,
    pub gui_config_path: String,
    pub config_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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
    pub devices: Vec<DeviceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceStatus {
    pub id: String,
    pub name: Option<String>,
    pub mountpoints: Vec<String>,
    pub rotational: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurvivalStatus {
    pub state: String,
    pub reasons: Vec<String>,
    pub active_since_unix_ms: Option<u64>,
    pub rearm_remaining_secs: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IoLimitStatus {
    pub read_bps: u64,
    pub write_bps: u64,
    pub read_iops: u64,
    pub write_iops: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProtectionStatus {
    pub cgroup: String,
    pub cpu_weight: u32,
    pub memory_low_bytes: u64,
    #[serde(default)]
    pub memory_min_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProtectedLimitStatus {
    pub cgroup: String,
    pub cpu_max: Option<CpuMaxStatus>,
    pub memory_high_bytes: Option<u64>,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuMaxStatus {
    pub quota_usec: u64,
    pub period_usec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessInfoStatus {
    pub pid: u32,
    pub comm: String,
    pub exe: Option<String>,
    pub uid: u32,
    pub cgroup: String,
    pub kind: String,
    /// Priority class assigned by the classifier (critical/interactive/normal/bulk...).
    #[serde(default)]
    pub priority_class: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppliedLimitStatus {
    pub cgroup: String,
    pub file: String,
    pub current: String,
    pub original: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryRecord {
    Event {
        ts: u64,
        event: String,
        state: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasons: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        offenders: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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
    pub fn event(
        event: impl Into<String>,
        state: impl Into<String>,
        reasons: Vec<String>,
        offenders: Vec<String>,
        message: Option<String>,
    ) -> Self {
        Self::Event {
            ts: now_unix_ms(),
            event: event.into(),
            state: state.into(),
            reasons,
            offenders,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_records_roundtrip_json() {
        let event = HistoryRecord::event(
            "engaged",
            "active",
            vec!["psi_cpu_some=45.5%".to_string()],
            vec!["/system.slice/job.service".to_string()],
            None,
        );
        let json = serde_json::to_string(&event).unwrap();
        let parsed: HistoryRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, event);

        let sample = HistoryRecord::Sample {
            ts: 123,
            state: "active".to_string(),
            cpu_psi_some_avg10: Some(55.0),
            memory_psi_some_avg10: Some(1.0),
            io_psi_some_avg10: 0.0,
            mem_available_kb: 1234,
            mem_total_kb: 5678,
            protected_cgroups: 4,
            offenders: 1,
            applied_limits: 2,
        };
        let json = serde_json::to_string(&sample).unwrap();
        let parsed: HistoryRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, sample);
    }
}
