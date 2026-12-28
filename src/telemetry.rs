//! Read-only telemetry export for GUI clients.
//!
//! The root daemon writes:
//! - `<state_dir>/status.json` atomically on every tick;
//! - `<history_dir>/history.jsonl` as append-only JSON lines (events + samples),
//!   rotated at a bounded size.
//!
//! Regular users can read both files without root. No control commands are
//! exposed through this module.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const STATUS_SCHEMA_VERSION: u32 = 1;
pub const HISTORY_SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
pub const HISTORY_MAX_BYTES: u64 = 5 * 1024 * 1024;
pub const STATUS_FILE_NAME: &str = "status.json";
pub const HISTORY_FILE_NAME: &str = "history.jsonl";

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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonStatus {
    pub pid: u32,
    pub started_at_unix_ms: u64,
    pub dry_run: bool,
    pub interval_ms: u64,
    pub state_dir: String,
    pub history_path: String,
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
    pub memory_high_bytes: u64,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitStatus>,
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

/// Daemon-side writer for `status.json` and `history.jsonl`.
pub struct TelemetryWriter {
    status_path: PathBuf,
    history_path: PathBuf,
    max_history_bytes: u64,
    sample_interval: Duration,
    last_sample: Option<Instant>,
}

impl TelemetryWriter {
    pub fn new(state_dir: &Path, history_dir: &Path) -> Self {
        Self::with_limits(
            state_dir,
            history_dir,
            HISTORY_MAX_BYTES,
            HISTORY_SAMPLE_INTERVAL,
        )
    }

    pub fn with_limits(
        state_dir: &Path,
        history_dir: &Path,
        max_history_bytes: u64,
        sample_interval: Duration,
    ) -> Self {
        Self {
            status_path: state_dir.join(STATUS_FILE_NAME),
            history_path: history_dir.join(HISTORY_FILE_NAME),
            max_history_bytes,
            sample_interval,
            last_sample: None,
        }
    }

    pub fn status_path(&self) -> &Path {
        &self.status_path
    }

    pub fn history_path(&self) -> &Path {
        &self.history_path
    }

    /// Atomically replace `status.json` with mode 0644.
    pub fn write_status(&self, status: &RuntimeStatus) -> io::Result<()> {
        if let Some(parent) = self.status_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(status)
            .map_err(|e| io::Error::other(format!("serialize runtime status: {e}")))?;
        let tmp = self.status_path.with_extension("json.tmp");
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o644)
                .open(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all().ok();
        }
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        fs::rename(&tmp, &self.status_path)?;
        Ok(())
    }

    /// Remove status file on clean daemon exit so GUI can show "not running".
    pub fn remove_status(&self) {
        let _ = fs::remove_file(&self.status_path);
    }

    /// Append one JSONL history record, rotating old history at the size limit.
    pub fn append_history(&self, record: &HistoryRecord) -> io::Result<()> {
        if let Some(parent) = self.history_path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.rotate_if_needed()?;
        let line = serde_json::to_string(record)
            .map_err(|e| io::Error::other(format!("serialize history record: {e}")))?;
        let existed = self.history_path.exists();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o644)
            .open(&self.history_path)?;
        writeln!(file, "{line}")?;
        if !existed {
            let _ = fs::set_permissions(&self.history_path, fs::Permissions::from_mode(0o644));
        }
        Ok(())
    }

    /// True once per `sample_interval` (the first call is always due).
    pub fn sample_due(&mut self, now: Instant) -> bool {
        let due = self
            .last_sample
            .map(|last| now.saturating_duration_since(last) >= self.sample_interval)
            .unwrap_or(true);
        if due {
            self.last_sample = Some(now);
        }
        due
    }

    fn rotate_if_needed(&self) -> io::Result<()> {
        let Ok(meta) = fs::metadata(&self.history_path) else {
            return Ok(());
        };
        if meta.len() < self.max_history_bytes {
            return Ok(());
        }
        let rotated = self.history_path.with_extension("jsonl.1");
        let _ = fs::remove_file(&rotated);
        fs::rename(&self.history_path, &rotated)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "vitalguard-rs-telemetry-{label}-{}-{id}",
            std::process::id()
        ))
    }

    fn sample_status() -> RuntimeStatus {
        RuntimeStatus {
            schema_version: STATUS_SCHEMA_VERSION,
            updated_at_unix_ms: 123,
            daemon: DaemonStatus {
                pid: 42,
                started_at_unix_ms: 100,
                dry_run: false,
                interval_ms: 1000,
                state_dir: "/run/vitalguard-rs".to_string(),
                history_path: "/var/lib/vitalguard-rs/history.jsonl".to_string(),
                config_files: vec!["/etc/vitalguard-rs/10-system.toml".to_string()],
            },
            system: SystemStatus {
                mem_total_kb: 1000,
                mem_available_kb: 500,
                mem_free_kb: 300,
                dirty_kb: 1,
                writeback_kb: 0,
                swap_total_kb: 0,
                swap_free_kb: 0,
                io_psi_some_avg10: 0.1,
                io_psi_full_avg10: 0.0,
                cpu_psi_some_avg10: Some(2.0),
                cpu_psi_full_avg10: Some(0.0),
                memory_psi_some_avg10: Some(0.0),
                memory_psi_full_avg10: Some(0.0),
                devices: vec![],
            },
            survival: SurvivalStatus {
                state: "idle".to_string(),
                reasons: vec![],
                active_since_unix_ms: None,
                rearm_remaining_secs: 0,
                enabled: true,
            },
            protected_cgroups: vec!["/system.slice/ssh.service".to_string()],
            protection: vec![],
            protected_limits: vec![],
            offenders: vec![],
            applied_limits: vec![AppliedLimitStatus {
                cgroup: "/system.slice/job.service".to_string(),
                file: "cpu.max".to_string(),
                current: "50000 100000".to_string(),
                original: "max 100000".to_string(),
            }],
        }
    }

    #[test]
    fn writes_and_reads_runtime_status_atomically() {
        let dir = temp_dir("status");
        let writer = TelemetryWriter::new(&dir, &dir);
        let status = sample_status();
        writer.write_status(&status).expect("write status");
        let text = fs::read_to_string(writer.status_path()).expect("read status");
        let parsed: RuntimeStatus = serde_json::from_str(&text).expect("parse status");
        assert_eq!(parsed, status);
        assert_eq!(
            fs::metadata(writer.status_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        writer.remove_status();
        assert!(!writer.status_path().exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_history_events_and_samples() {
        let dir = temp_dir("history");
        let writer = TelemetryWriter::new(&dir, &dir);
        writer
            .append_history(&HistoryRecord::event(
                "engaged",
                "active",
                vec!["psi_cpu_some=50%".to_string()],
                vec!["/system.slice/job.service".to_string()],
                None,
            ))
            .expect("append event");
        writer
            .append_history(&HistoryRecord::Sample {
                ts: 200,
                state: "active".to_string(),
                cpu_psi_some_avg10: Some(55.0),
                memory_psi_some_avg10: Some(1.0),
                io_psi_some_avg10: 0.0,
                mem_available_kb: 1234,
                mem_total_kb: 5678,
                protected_cgroups: 4,
                offenders: 1,
                applied_limits: 2,
            })
            .expect("append sample");
        let text = fs::read_to_string(writer.history_path()).expect("read history");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let event: HistoryRecord = serde_json::from_str(lines[0]).expect("event json");
        assert!(matches!(event, HistoryRecord::Event { .. }));
        let sample: HistoryRecord = serde_json::from_str(lines[1]).expect("sample json");
        assert!(matches!(sample, HistoryRecord::Sample { .. }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_history_when_size_limit_reached() {
        let dir = temp_dir("rotate");
        let writer = TelemetryWriter::with_limits(&dir, &dir, 250, Duration::from_secs(10));
        for i in 0..10 {
            writer
                .append_history(&HistoryRecord::event(
                    format!("event-{i}"),
                    "idle",
                    vec![],
                    vec![],
                    None,
                ))
                .expect("append");
        }
        assert!(writer.history_path().exists());
        assert!(dir.join("history.jsonl.1").exists());
        let current = fs::read_to_string(writer.history_path()).unwrap();
        assert!(current.lines().count() < 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_interval_gates_samples() {
        let dir = temp_dir("sample");
        let mut writer =
            TelemetryWriter::with_limits(&dir, &dir, HISTORY_MAX_BYTES, Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(writer.sample_due(t0));
        assert!(!writer.sample_due(t0 + Duration::from_secs(5)));
        assert!(writer.sample_due(t0 + Duration::from_secs(10)));
    }
}
