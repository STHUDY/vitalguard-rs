//! 核心数据模型（纯数据结构与格式化辅助，无 I/O）。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Human-readable byte size (used by CLI/status output).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Snapshot of host memory availability and writeback state (`/proc/meminfo`, kB).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryStats {
    pub total_kb: u64,
    pub available_kb: u64,
    pub free_kb: u64,
    pub dirty_kb: u64,
    pub writeback_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
}

/// Human-readable byte rate (used by CLI/status output).
pub fn format_rate(bytes_per_sec: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes_per_sec as f64;
    if b >= GIB {
        format!("{:.2} GiB/s", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB/s", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB/s", b / KIB)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

/// Stable process identity: `(pid, starttime)` guards against PID reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProcessKey {
    pub pid: u32,
    pub starttime: u64,
}

impl fmt::Display for ProcessKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.pid, self.starttime)
    }
}

/// Absolute cgroup v2 path, e.g. `/system.slice/backup.service`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CgroupPath(String);

impl CgroupPath {
    pub fn new(path: impl Into<String>) -> Self {
        let mut s = path.into();
        // Normalize trailing slash except for the root itself.
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        if s.is_empty() {
            s.push('/');
        }
        Self(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parent cgroup path, or `None` for the root.
    pub fn parent(&self) -> Option<CgroupPath> {
        if self.0 == "/" {
            return None;
        }
        match self.0.rfind('/') {
            Some(0) => Some(CgroupPath::new("/")),
            Some(pos) => Some(CgroupPath::new(&self.0[..pos])),
            None => None,
        }
    }

    /// Returns this path and all ancestors, excluding `/`.
    pub fn ancestors_excluding_root(&self) -> Vec<CgroupPath> {
        let mut out = Vec::new();
        let mut cur = self.clone();
        while cur.as_str() != "/" {
            out.push(cur.clone());
            match cur.parent() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
        out
    }

    /// True if `self` is `prefix` itself or lies underneath `prefix`.
    pub fn is_same_or_descendant_of(&self, prefix: &CgroupPath) -> bool {
        if self == prefix {
            return true;
        }
        if prefix.as_str() == "/" {
            return self.0.starts_with('/');
        }
        self.0
            .strip_prefix(prefix.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// Block device identity `major:minor`, serialized as `"253:0"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId {
    pub major: u32,
    pub minor: u32,
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.major, self.minor)
    }
}

impl FromStr for DeviceId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (major, minor) = s
            .split_once(':')
            .ok_or_else(|| format!("invalid device id `{s}` (expected MAJ:MIN)"))?;
        let major = major
            .parse::<u32>()
            .map_err(|_| format!("invalid major number in device id `{s}`"))?;
        let minor = minor
            .parse::<u32>()
            .map_err(|_| format!("invalid minor number in device id `{s}`"))?;
        Ok(Self { major, minor })
    }
}

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        DeviceId::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// One line of `/proc/pressure/io` (`some` or `full`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
/// `/proc/pressure/*` 单行指标（some 或 full），avg 为百分比，total 为累计停顿微秒数。
pub struct PsiLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
/// 一组 PSI 指标：`some`（至少一个任务停顿）与 `full`（所有非空闲任务停顿）。
pub struct PsiStats {
    pub some: PsiLine,
    pub full: PsiLine,
}

/// Writeback telemetry parsed from `/proc/vmstat`.
///
/// `nr_dirty` / `nr_writeback` are kernel page counters (pages, not bytes);
/// thresholds are included when the kernel exposes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WritebackStats {
    pub nr_dirty: u64,
    pub nr_writeback: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_dirty_threshold: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_dirty_background_threshold: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 单个进程的采样结果（身份、cgroup、状态与最近一个采样间隔的读写速率）。
pub struct ProcessSample {
    pub key: ProcessKey,
    pub comm: String,
    /// Process state character from `/proc/<pid>/stat` (field 3).
    pub state: String,
    pub uid: u32,
    pub cgroup: CgroupPath,
    pub read_bps: u64,
    pub write_bps: u64,
    pub read_bytes_total: u64,
    pub write_bytes_total: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cmdline: Vec<String>,
    pub is_kernel_thread: bool,
}

impl ProcessSample {
    pub fn total_bps(&self) -> u64 {
        self.read_bps.saturating_add(self.write_bps)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CgroupSample {
    pub path: CgroupPath,
    pub read_bps: u64,
    pub write_bps: u64,
    pub members: Vec<ProcessKey>,
    /// CPU usage of this cgroup over the last interval (percent; 100 = one full core).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<f64>,
    /// Current memory usage from cgroup v2 `memory.current` (bytes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_current: Option<u64>,
}

impl CgroupSample {
    pub fn total_bps(&self) -> u64 {
        self.read_bps.saturating_add(self.write_bps)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 受管块设备引用；`id` 已归一化为整盘设备号（`io.max` 只接受整盘设备）。
pub struct DeviceRef {
    pub id: DeviceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub mountpoints: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotational: Option<bool>,
}

/// Complete read-only observation for one tick.
#[derive(Debug, Clone, Serialize, Deserialize)]
/// 一次完整只读采样的结果，是所有策略/决策模块的输入。
pub struct Snapshot {
    pub collected_at_unix_ms: u64,
    pub interval_ms: u64,
    /// Global I/O PSI (`/proc/pressure/io`).
    pub psi: PsiStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_pressure: Option<PsiStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_pressure: Option<PsiStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writeback: Option<WritebackStats>,
    pub devices: Vec<DeviceRef>,
    pub processes: Vec<ProcessSample>,
    pub cgroups: Vec<CgroupSample>,
}

/// How a process may be treated by the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    /// Protected class (`critical` / `protect_class`): never dynamically tightened.
    Critical,
    /// Leaf cgroup contains no protected process: may be limited as a group.
    ThrottleGroup,
    /// Inside a protected cgroup but not protected itself: only PID isolation (M4).
    IsolatePid,
    /// Kernel thread, PID 1, zombie, or the daemon itself.
    Skip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 单个进程的分类结果：优先级类、类别（关键/整组/隔离/跳过）与所在 cgroup 是否受保护。
pub struct ProcessClassification {
    pub key: ProcessKey,
    pub comm: String,
    pub cgroup: CgroupPath,
    pub priority_class: String,
    pub priority_rank: u16,
    pub kind: ProcessKind,
    pub cgroup_protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 叶子 cgroup 的汇总分类：有效优先级取组内最高优先级成员、是否受保护、成员数。
pub struct CgroupClassification {
    pub cgroup: CgroupPath,
    pub effective_class: String,
    pub effective_rank: u16,
    pub protected: bool,
    pub member_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 一次分类的完整输出（进程列表、cgroup 列表与受保护 cgroup 列表）。
pub struct Classification {
    pub processes: Vec<ProcessClassification>,
    pub cgroups: Vec<CgroupClassification>,
    pub protected_cgroups: Vec<CgroupPath>,
}

impl Classification {
    pub fn process(&self, key: &ProcessKey) -> Option<&ProcessClassification> {
        self.processes.iter().find(|p| &p.key == key)
    }

    pub fn cgroup(&self, path: &CgroupPath) -> Option<&CgroupClassification> {
        self.cgroups.iter().find(|c| &c.cgroup == path)
    }

    /// Counts of processes by kind: `(critical, throttle_group, isolate_pid, skip)`.
    pub fn kind_counts(&self) -> (usize, usize, usize, usize) {
        let mut critical = 0;
        let mut group = 0;
        let mut isolate = 0;
        let mut skip = 0;
        for p in &self.processes {
            match p.kind {
                ProcessKind::Critical => critical += 1,
                ProcessKind::ThrottleGroup => group += 1,
                ProcessKind::IsolatePid => isolate += 1,
                ProcessKind::Skip => skip += 1,
            }
        }
        (critical, group, isolate, skip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_path_normalization_and_parents() {
        let p = CgroupPath::new("/user.slice/user-1000.slice/");
        assert_eq!(p.as_str(), "/user.slice/user-1000.slice");
        assert_eq!(p.parent().unwrap().as_str(), "/user.slice");
        assert_eq!(CgroupPath::new("/a").parent().unwrap().as_str(), "/");
        assert!(CgroupPath::new("/").parent().is_none());
        assert_eq!(CgroupPath::new("").as_str(), "/");
        assert_eq!(
            CgroupPath::new("/a/b/c").ancestors_excluding_root(),
            vec![
                CgroupPath::new("/a/b/c"),
                CgroupPath::new("/a/b"),
                CgroupPath::new("/a"),
            ]
        );
    }

    #[test]
    fn cgroup_descendant_checks_respect_boundaries() {
        let prefix = CgroupPath::new("/system.slice/backup.slice");
        assert!(CgroupPath::new("/system.slice/backup.slice").is_same_or_descendant_of(&prefix));
        assert!(
            CgroupPath::new("/system.slice/backup.slice/job.scope")
                .is_same_or_descendant_of(&prefix)
        );
        assert!(
            !CgroupPath::new("/system.slice/backup.slice2/job.scope")
                .is_same_or_descendant_of(&prefix)
        );
        assert!(CgroupPath::new("/anything").is_same_or_descendant_of(&CgroupPath::new("/")));
    }

    #[test]
    fn device_id_roundtrip_and_serde() {
        let id: DeviceId = "253:0".parse().unwrap();
        assert_eq!(id.to_string(), "253:0");
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"253:0\"");
        let parsed: DeviceId = serde_json::from_str("\"8:17\"").unwrap();
        assert_eq!(parsed.major, 8);
        assert_eq!(parsed.minor, 17);
        assert!("253".parse::<DeviceId>().is_err());
        assert!("a:0".parse::<DeviceId>().is_err());
        assert!("1:2:3".parse::<DeviceId>().is_err());
    }

    #[test]
    fn formats_rates() {
        assert_eq!(format_rate(0), "0 B/s");
        assert_eq!(format_rate(512), "512 B/s");
        assert_eq!(format_rate(2048), "2.0 KiB/s");
        assert_eq!(format_rate(2 * 1024 * 1024), "2.00 MiB/s");
        assert_eq!(format_rate(3 * 1024 * 1024 * 1024), "3.00 GiB/s");
    }
}
