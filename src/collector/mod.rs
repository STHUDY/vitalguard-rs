//! 只读采集器：编排 PSI、`/proc`、cgroup、设备、vmstat、meminfo，计算读写速率、CPU% 与内存占用。

pub mod cgroup;
pub mod disk;
pub mod meminfo;
pub mod procfs;
pub mod psi;
pub mod vmstat;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use thiserror::Error;

use crate::core::model::{CgroupPath, ProcessKey, ProcessSample, PsiStats, Snapshot};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct ParseError(pub String);

#[derive(Debug, Error)]
pub enum CollectError {
    #[error("failed to read /proc/pressure/io: {0}")]
    PsiIo(#[source] std::io::Error),

    #[error("failed to parse /proc/pressure/io: {0}")]
    PsiParse(String),

    #[error("failed to read /proc: {0}")]
    Proc(#[source] std::io::Error),

    #[error("failed to resolve devices: {0}")]
    Devices(String),
}

fn read_optional_pressure(path: &str) -> Option<PsiStats> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| psi::parse_psi(&text).ok())
}

/// Stateful read-only collector. Keeps the previous sample so that per-process
/// read/write rates can be computed from cumulative `/proc/<pid>/io` counters.
pub struct Collector {
    interval: Duration,
    device_specs: Vec<String>,
    prev_tick: Option<Instant>,
    prev_io: HashMap<ProcessKey, (u64, u64)>,
    prev_cgroup_cpu: HashMap<CgroupPath, u64>,
}

/// 有状态采集器：保存上一 tick 的进程 I/O 与 cgroup CPU 累计值以计算速率。
impl Collector {
    /// 创建采集器；首轮采样仅建立基线，速率为 0/None。
    pub fn new(interval: Duration, device_specs: Vec<String>) -> Self {
        Self {
            interval,
            device_specs,
            prev_tick: None,
            prev_io: HashMap::new(),
            prev_cgroup_cpu: HashMap::new(),
        }
    }

    /// 执行一次只读采集：PSI（io/cpu/memory）、meminfo、vmstat、设备、进程与 cgroup 聚合。
    /// 单个进程在读取中途退出会被跳过；采样间隔超过 5×interval（休眠/挂起）时重置速率基线。
    pub fn collect(&mut self, now: Instant) -> Result<Snapshot, CollectError> {
        let psi_text = fs::read_to_string("/proc/pressure/io").map_err(CollectError::PsiIo)?;
        let psi = psi::parse_psi(&psi_text).map_err(|e| CollectError::PsiParse(e.0))?;
        let cpu_pressure = read_optional_pressure("/proc/pressure/cpu");
        let memory_pressure = read_optional_pressure("/proc/pressure/memory");
        let memory = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|text| meminfo::parse_meminfo(&text).ok());

        let writeback = fs::read_to_string("/proc/vmstat")
            .ok()
            .and_then(|text| vmstat::parse_vmstat(&text).ok());

        let devices =
            disk::resolve_devices(&self.device_specs).map_err(|e| CollectError::Devices(e.0))?;

        let elapsed = self
            .prev_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f64());
        // Reset rate baselines on first sample, non-positive elapsed time, or
        // after suspend/resume-style gaps (> 5x interval).
        let max_gap = self.interval.as_secs_f64() * 5.0;
        let reset = !matches!(elapsed, Some(e) if e > 0.0 && e <= max_gap);
        let secs = elapsed.unwrap_or(0.0);

        let mut pids: Vec<u32> = Vec::new();
        let proc_dir = fs::read_dir("/proc").map_err(CollectError::Proc)?;
        for entry in proc_dir.flatten() {
            if let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            {
                pids.push(pid);
            }
        }
        pids.sort_unstable();

        let mut processes = Vec::new();
        let mut current_io: HashMap<ProcessKey, (u64, u64)> = HashMap::new();

        for pid in pids {
            // A process may exit between reading /proc and reading its files;
            // any failure here simply skips that process for this tick.
            let Ok(stat) = procfs::read_stat(pid) else {
                continue;
            };
            let Ok(io) = procfs::read_io(pid) else {
                continue;
            };
            let Ok(cgroup) = procfs::read_cgroup(pid) else {
                continue;
            };

            let key = ProcessKey {
                pid,
                starttime: stat.starttime,
            };
            let (read_bps, write_bps) = if reset {
                (0, 0)
            } else {
                match self.prev_io.get(&key) {
                    Some(&(prev_read, prev_write)) => {
                        let read_delta = io.read_bytes.saturating_sub(prev_read);
                        let write_delta = io.write_bytes.saturating_sub(prev_write);
                        (
                            (read_delta as f64 / secs).round() as u64,
                            (write_delta as f64 / secs).round() as u64,
                        )
                    }
                    None => (0, 0),
                }
            };
            current_io.insert(key, (io.read_bytes, io.write_bytes));

            let exe = fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .map(|path| path.to_string_lossy().into_owned());
            let cmdline = procfs::read_cmdline(pid);
            let uid = fs::metadata(format!("/proc/{pid}"))
                .map(|meta| meta.uid())
                .unwrap_or(0);
            let is_kernel_thread = cmdline.is_empty() && exe.is_none();

            processes.push(ProcessSample {
                key,
                comm: stat.comm,
                state: stat.state.to_string(),
                uid,
                cgroup,
                read_bps,
                write_bps,
                read_bytes_total: io.read_bytes,
                write_bytes_total: io.write_bytes,
                exe,
                cmdline,
                is_kernel_thread,
            });
        }

        processes.sort_by_key(|p| (p.key.pid, p.key.starttime));
        let mut cgroups = cgroup::aggregate_cgroups(&processes);
        self.prev_cgroup_cpu = cgroup::fill_cgroup_resources(
            &mut cgroups,
            &self.prev_cgroup_cpu,
            if reset { None } else { Some(secs) },
        );

        self.prev_tick = Some(now);
        self.prev_io = current_io;

        let collected_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        Ok(Snapshot {
            collected_at_unix_ms,
            interval_ms: self.interval.as_millis() as u64,
            psi,
            cpu_pressure,
            memory_pressure,
            memory,
            writeback,
            devices,
            processes,
            cgroups,
        })
    }
}
