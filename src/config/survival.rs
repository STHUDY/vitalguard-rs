//! `[survival]` 多资源保活配置（阈值、保护/排除 cgroup、CPU/内存/IO 上限默认值）。

use serde::{Deserialize, Serialize};

use super::MIB;

/// Multi-resource keepalive configuration ("survival guard").
///
/// Under CPU/memory/I/O pressure it protects critical service cgroups
/// (CPU weight, memory.low) and caps the heaviest non-critical cgroups
/// (cpu.max, memory.high/optional memory.max, io.max).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SurvivalConfig {
    pub enabled: bool,
    pub sample_ms: u64,
    pub mem_available_min_ratio: f64,
    pub mem_available_min_bytes: u64,
    pub mem_pressure_high: f64,
    pub cpu_pressure_high: f64,
    pub io_pressure_high: f64,
    pub trigger_samples: u32,
    pub release_samples: u32,
    pub cooldown_secs: u64,
    /// Minimum time after a release before the guard may engage again
    /// (lets PSI moving averages decay and avoids engage/release flapping).
    pub rearm_secs: u64,
    /// Extra free-memory headroom required before an Active guard counts a
    /// sample as "calm", expressed as a fraction of MemTotal. Together with
    /// `release_pressure_ratio` this implements release hysteresis so pressure
    /// hovering near the trigger threshold does not cause rapid flapping.
    pub release_mem_margin_ratio: f64,
    /// PSI release threshold as a fraction of the engage threshold
    /// (`cpu_pressure_high` / fallback `mem_pressure_high`). Default 0.75 makes
    /// the guard release only after pressure falls clearly below the trigger.
    pub release_pressure_ratio: f64,
    /// Enable the hierarchical aggregate budget on systemd `app.slice` (all
    /// user applications share one growth-ceiling memory.high/swap.max
    /// envelope (kept above live usage so it does not force synchronous
    /// reclaim), in addition to stable per-cgroup caps).
    pub enable_aggregate_budget: bool,
    /// Aggregate swap.max cap as a fraction of MemTotal (clamped to
    /// available swap and a 256 MiB floor) when aggregate budgets are active.
    pub aggregate_swap_cap_ratio: f64,
    pub protected_cgroups: Vec<String>,
    pub exclude_cgroups: Vec<String>,
    pub reserve_cpus: f64,
    /// Fixed maximum offender count when `dynamic_max_offenders = false`; in
    /// dynamic mode it is the minimum ceiling (see `dynamic_max_offenders`).
    pub max_offenders: usize,
    /// Dynamically grow the offender cohort from CPU cores (cap `max(
    /// max_offenders, clamp(cores/2, 2, 8))`): start with one heavy
    /// non-protected cgroup and add one more every 5s while pressure persists,
    /// keeping existing members instead of rotating the set.
    pub dynamic_max_offenders: bool,
    pub offender_min_memory_bytes: u64,
    /// A cgroup triggered only by memory pressure must hold at least this
    /// fraction of MemTotal to be considered a memory offender.
    pub memory_trigger_ratio: f64,
    pub offender_min_cpu_pct: f64,
    pub offender_min_io_bps: u64,
    pub offender_memory_ratio: f64,
    pub offender_memory_min_bytes: u64,
    pub critical_memory_low_bytes: u64,
    pub critical_cpu_weight: u32,
    /// A protected cgroup using more than this fraction of total CPU capacity
    /// (cores × 100%) is considered an extreme consumer and gets a cpu.max cap.
    pub protected_high_cpu_ratio: f64,
    /// cpu.max cap applied to an extreme protected cgroup (fraction of cores).
    pub protected_cap_cpu_ratio: f64,
    /// Protected cgroup memory.current >= ratio × MemTotal while memory pressure
    /// is active triggers a memory.high cap.
    pub protected_high_memory_ratio: f64,
    /// memory.high cap applied to an extreme protected memory consumer.
    pub protected_memory_cap_ratio: f64,
    /// Protected cgroup read+write >= this rate triggers an io.max cap.
    pub protected_high_io_bps: u64,
    pub offender_io_read_bps: u64,
    pub offender_io_write_bps: u64,
    pub offender_io_read_iops: u64,
    pub offender_io_write_iops: u64,
    pub apply_io_limits: bool,
    pub enable_memory_max: bool,
    pub memory_max_ratio: f64,
}

impl Default for SurvivalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            // 1000ms balances fast memory-headroom reaction with low idle CPU;
            // lower it (e.g. 500ms) if you need ~1s trigger latency instead of ~2s.
            sample_ms: 1000,
            mem_available_min_ratio: 0.10,
            mem_available_min_bytes: 128 * MIB,
            mem_pressure_high: 10.0,
            cpu_pressure_high: 40.0,
            io_pressure_high: 30.0,
            trigger_samples: 2,
            release_samples: 8,
            cooldown_secs: 5,
            rearm_secs: 10,
            release_mem_margin_ratio: 0.015,
            release_pressure_ratio: 0.75,
            enable_aggregate_budget: true,
            aggregate_swap_cap_ratio: 0.15,
            // 不在代码中写死任何默认进程/cgroup 名单；由配置文件（config/*.toml）提供。
            protected_cgroups: Vec::new(),
            exclude_cgroups: Vec::new(),
            reserve_cpus: 1.0,
            max_offenders: 3,
            dynamic_max_offenders: true,
            offender_min_memory_bytes: 16 * MIB,
            // 5% of MemTotal: on a 32 GiB desktop this lets ~1.6 GiB memory
            // hogs qualify under memory pressure (20% = 6.4 GiB was far too high).
            memory_trigger_ratio: 0.05,
            offender_min_cpu_pct: 25.0,
            offender_min_io_bps: 10 * MIB,
            offender_memory_ratio: 0.35,
            offender_memory_min_bytes: 64 * MIB,
            critical_memory_low_bytes: 16 * MIB,
            critical_cpu_weight: 10_000,
            protected_high_cpu_ratio: 0.8,
            protected_cap_cpu_ratio: 0.5,
            protected_high_memory_ratio: 0.5,
            protected_memory_cap_ratio: 0.4,
            protected_high_io_bps: 100 * MIB,
            offender_io_read_bps: 50 * MIB,
            offender_io_write_bps: 20 * MIB,
            offender_io_read_iops: 2_000,
            offender_io_write_iops: 1_000,
            apply_io_limits: true,
            enable_memory_max: false,
            memory_max_ratio: 1.5,
        }
    }
}
