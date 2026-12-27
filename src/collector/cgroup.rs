//! 叶子 cgroup 聚合与 cgroupfs 资源读取（`memory.current`、`cpu.stat`）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use crate::core::model::{CgroupPath, CgroupSample, ProcessKey, ProcessSample};

/// Aggregate per-process read/write rates into leaf cgroups.
pub fn aggregate_cgroups(processes: &[ProcessSample]) -> Vec<CgroupSample> {
    struct Acc {
        read_bps: u64,
        write_bps: u64,
        members: Vec<ProcessKey>,
    }

    let mut map: BTreeMap<CgroupPath, Acc> = BTreeMap::new();
    for proc in processes {
        let acc = map.entry(proc.cgroup.clone()).or_insert_with(|| Acc {
            read_bps: 0,
            write_bps: 0,
            members: Vec::new(),
        });
        acc.read_bps = acc.read_bps.saturating_add(proc.read_bps);
        acc.write_bps = acc.write_bps.saturating_add(proc.write_bps);
        acc.members.push(proc.key);
    }

    map.into_iter()
        .map(|(path, mut acc)| {
            acc.members.sort();
            acc.members.dedup();
            CgroupSample {
                path,
                read_bps: acc.read_bps,
                write_bps: acc.write_bps,
                members: acc.members,
                cpu_pct: None,
                memory_current: None,
            }
        })
        .collect()
}

/// Filesystem path for a cgroup v2 path under `/sys/fs/cgroup`.
pub fn cgroup_fs_path(path: &CgroupPath) -> PathBuf {
    if path.as_str() == "/" {
        PathBuf::from("/sys/fs/cgroup")
    } else {
        PathBuf::from("/sys/fs/cgroup").join(path.as_str().trim_start_matches('/'))
    }
}

/// Parse `usage_usec` from a cgroup v2 `cpu.stat` file.
pub fn parse_cpu_stat_usage(text: &str) -> Option<u64> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("usage_usec") {
            return parts.next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    None
}

/// Fill per-cgroup `memory.current` and CPU% from cgroupfs.
///
/// Returns the current cumulative CPU usage map for the next interval.
/// Missing files (e.g. controller not enabled for a cgroup) leave fields as `None`.
pub fn fill_cgroup_resources(
    cgroups: &mut [CgroupSample],
    prev_cpu: &HashMap<CgroupPath, u64>,
    elapsed_secs: Option<f64>,
) -> HashMap<CgroupPath, u64> {
    let mut current = HashMap::new();
    for cg in cgroups.iter_mut() {
        if cg.path.as_str() == "/" {
            continue;
        }
        let base = cgroup_fs_path(&cg.path);
        if let Ok(text) = fs::read_to_string(base.join("memory.current"))
            && let Ok(bytes) = text.trim().parse::<u64>()
        {
            cg.memory_current = Some(bytes);
        }
        if let Ok(text) = fs::read_to_string(base.join("cpu.stat"))
            && let Some(usage) = parse_cpu_stat_usage(&text)
        {
            current.insert(cg.path.clone(), usage);
            if let (Some(prev), Some(secs)) = (prev_cpu.get(&cg.path), elapsed_secs)
                && secs > 0.0
                && usage >= *prev
            {
                cg.cpu_pct = Some((usage - *prev) as f64 / 1_000_000.0 / secs * 100.0);
            }
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::ProcessSample;

    fn sample(pid: u32, cgroup: &str, read_bps: u64, write_bps: u64) -> ProcessSample {
        ProcessSample {
            key: ProcessKey { pid, starttime: 1 },
            comm: format!("p{pid}"),
            state: "R".to_string(),
            uid: 1000,
            cgroup: CgroupPath::new(cgroup),
            read_bps,
            write_bps,
            read_bytes_total: 0,
            write_bytes_total: 0,
            exe: None,
            cmdline: Vec::new(),
            is_kernel_thread: false,
        }
    }

    #[test]
    fn aggregates_rates_by_cgroup() {
        let procs = vec![
            sample(10, "/system.slice/a.service", 100, 200),
            sample(11, "/system.slice/a.service", 50, 25),
            sample(12, "/system.slice/b.service", 0, 1000),
        ];
        let groups = aggregate_cgroups(&procs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].path.as_str(), "/system.slice/a.service");
        assert_eq!(groups[0].read_bps, 150);
        assert_eq!(groups[0].write_bps, 225);
        assert_eq!(groups[0].members.len(), 2);
        assert_eq!(groups[1].path.as_str(), "/system.slice/b.service");
        assert_eq!(groups[1].write_bps, 1000);
    }

    #[test]
    fn empty_input_produces_no_groups() {
        assert!(aggregate_cgroups(&[]).is_empty());
    }
}
