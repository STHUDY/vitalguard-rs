//! Multi-resource keepalive ("survival guard").
//!
//! Triggered by fast memory-headroom exhaustion or CPU/memory/I/O pressure, it
//! protects critical service cgroups (CPU weight, memory.low) and caps the
//! heaviest non-critical cgroups (cpu.max, memory.high / optional memory.max,
//! io.max). All cgroup files modified are journaled write-ahead and restored
//! on release, exit, or next startup.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::SurvivalConfig;
use crate::core::model::{CgroupPath, DeviceRef, Snapshot};

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SurvivalState {
    Idle,
    Active,
}

impl fmt::Display for SurvivalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Active => f.write_str("active"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionSpec {
    pub cgroup: CgroupPath,
    pub cpu_weight: u32,
    pub memory_low_bytes: u64,
    pub memory_min_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoLimitSpec {
    pub read_bps: u64,
    pub write_bps: u64,
    pub read_iops: u64,
    pub write_iops: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffenderSpec {
    pub cgroup: CgroupPath,
    pub cpu_quota_usec: u64,
    pub cpu_period_usec: u64,
    pub memory_high_bytes: u64,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitSpec>,
    /// Distinct process names (comm) running in this cgroup, most frequent first.
    /// Used to make user-facing notifications readable instead of showing raw cgroup paths.
    pub process_names: Vec<String>,
    /// Total number of matched processes in this cgroup.
    pub process_count: usize,
    /// Last observed memory.current for this cgroup (used for fair budget shares).
    pub memory_current_bytes: u64,
}

/// Aggregate cgroup budget (e.g. systemd `app.slice`): one memory envelope for
/// all user applications, adjusted by the controller while pressure persists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupBudgetSpec {
    pub cgroup: CgroupPath,
    pub memory_high_bytes: Option<u64>,
    pub memory_max_bytes: Option<u64>,
    pub memory_swap_max_bytes: Option<u64>,
}

impl fmt::Display for OffenderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} cpu.max={}/{} mem.high={}MiB",
            self.cgroup.as_str(),
            self.cpu_quota_usec,
            self.cpu_period_usec,
            self.memory_high_bytes / (1024 * 1024)
        )
    }
}

/// Hard ceiling applied to a protected cgroup when it becomes an extreme
/// consumer itself. Only the triggered dimensions are set; protections
/// (cpu.weight / memory.low) remain in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedLimitSpec {
    pub cgroup: CgroupPath,
    pub cpu_max: Option<(u64, u64)>,
    pub memory_high_bytes: Option<u64>,
    pub memory_max_bytes: Option<u64>,
    pub io: Option<IoLimitSpec>,
}

impl fmt::Display for ProtectedLimitSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = vec![format!("{} protected-ceiling", self.cgroup.as_str())];
        if let Some((q, p)) = self.cpu_max {
            parts.push(format!("cpu.max={q}/{p}"));
        }
        if let Some(m) = self.memory_high_bytes {
            parts.push(format!("mem.high={}MiB", m / (1024 * 1024)));
        }
        if self.io.is_some() {
            parts.push("io.max".to_string());
        }
        write!(f, "{}", parts.join(" "))
    }
}

#[derive(Debug, Clone)]
pub struct SurvivalStep {
    pub state: SurvivalState,
    pub reasons: Vec<String>,
    pub newly_engaged: bool,
    pub released: bool,
    pub protection: Vec<ProtectionSpec>,
    /// Extreme-consumption protected cgroups that receive hard ceilings.
    pub protected_limits: Vec<ProtectedLimitSpec>,
    pub offenders: Vec<OffenderSpec>,
    /// Hierarchical aggregate budgets (for example systemd `app.slice`).
    pub budgets: Vec<CgroupBudgetSpec>,
    /// 0 = full Active limits, 1 = offender caps released, 2 = only
    /// protections still applied. Non-zero means the guard is progressively
    /// relaxing limits after pressure cleared (release hysteresis + staged exit).
    pub recovery_stage: u8,
}

/// Maximum exponent applied to the calm-dwell requirement after repeated rapid
/// release -> re-engage cycles (1x, 2x, 4x).
const MAX_FLAP_BACKOFF: u32 = 2;
/// Minimum window used to detect flapping between release and re-engage.
const FLAP_WINDOW_MIN_SECS: u64 = 60;
/// Minimum time an offender set is kept before membership may churn again.
const OFFENDER_MIN_HOLD: Duration = Duration::from_secs(5);
/// Dynamic offender cohort: start with this many offenders, then add one more
/// non-protected heavy candidate at this interval while pressure persists.
const OFFENDER_RAMP_INITIAL: usize = 1;
const OFFENDER_RAMP_INTERVAL: Duration = Duration::from_secs(5);
/// Severe-pressure thresholds that switch the ramp from one-at-a-time to
/// immediately adding every qualified non-protected candidate.
const SEVERE_MEM_PSI: f64 = 50.0;
const SEVERE_CPU_PSI: f64 = 80.0;
const SEVERE_IO_PSI: f64 = 60.0;
/// Aggregate budget controller: keep a small headroom above the *current*
/// aggregate usage so app.slice memory.high caps future growth without forcing
/// synchronous reclaim (which froze every desktop window when the budget was
/// driven far below live usage). When usage falls, the budget tracks down.
const BUDGET_ADJUST_INTERVAL: Duration = Duration::from_secs(2);
const BUDGET_HEADROOM_MIN_BYTES: u64 = 64 * 1024 * 1024;
const BUDGET_HEADROOM_RATIO: f64 = 0.01;
const BUDGET_FLOOR_MIN_BYTES: u64 = 256 * 1024 * 1024;
const BUDGET_FLOOR_RATIO: f64 = 0.10;
const BUDGET_SWAP_MIN_BYTES: u64 = 256 * 1024 * 1024;
/// Protected cgroup memory hardening: memory.low covers the live working set
/// plus headroom (soft reclaim protection); memory.min reserves a bounded hard
/// floor, with a global budget so protected lists cannot lock all RAM.
const PROTECTED_LOW_HEADROOM_MIN_BYTES: u64 = 32 * 1024 * 1024;
const PROTECTED_LOW_HEADROOM_RATIO: f64 = 0.25;
const PROTECTED_LOW_MAX_RATIO: f64 = 0.25;
const PROTECTED_MIN_PER_CGROUP_MAX_BYTES: u64 = 256 * 1024 * 1024;
const PROTECTED_MIN_TOTAL_RATIO: f64 = 0.10;

/// Pure survival-guard state machine (testable without cgroupfs).
pub struct SurvivalPolicy {
    state: SurvivalState,
    high_count: u32,
    /// Leaky-bucket calm credit while Active (incremented on calm samples,
    /// decremented in the hysteresis deadband, reset on fresh pressure).
    low_count: u32,
    active_since: Option<Instant>,
    last_release: Option<Instant>,
    protection: Vec<ProtectionSpec>,
    protected_limits: Vec<ProtectedLimitSpec>,
    offenders: Vec<OffenderSpec>,
    /// 0 = full Active limits; 1 = offender caps relaxed; 2 = also protected
    /// limits relaxed (only protections remain).
    recovery_stage: u8,
    /// Calm credit for advancing the current recovery stage.
    stage_calm: u32,
    /// Number of recent release -> re-engage flaps (exponential backoff).
    flap_count: u32,
    /// Aggregate slice budgets active for this Active period.
    budgets: Vec<CgroupBudgetSpec>,
    last_budget_adjust: Option<Instant>,
    /// Time when the current offender set was established (debounce churn).
    last_offender_change: Option<Instant>,
}

impl SurvivalPolicy {
    pub fn new() -> Self {
        Self {
            state: SurvivalState::Idle,
            high_count: 0,
            low_count: 0,
            active_since: None,
            last_release: None,
            protection: Vec::new(),
            protected_limits: Vec::new(),
            offenders: Vec::new(),
            recovery_stage: 0,
            stage_calm: 0,
            flap_count: 0,
            budgets: Vec::new(),
            last_budget_adjust: None,
            last_offender_change: None,
        }
    }

    pub fn state(&self) -> SurvivalState {
        self.state
    }

    /// When the current Active period began (None while Idle).
    pub fn active_since(&self) -> Option<Instant> {
        self.active_since
    }

    /// When the guard last released (used for rearm countdown display).
    pub fn last_release(&self) -> Option<Instant> {
        self.last_release
    }

    /// Number of consecutive pressure samples accumulated while Idle.
    pub fn high_count(&self) -> u32 {
        self.high_count
    }

    /// Clear a partially accumulated trigger when a high-frequency probe shows
    /// that pressure is no longer present. Only meaningful while Idle.
    pub fn clear_pending_trigger(&mut self) {
        if self.state == SurvivalState::Idle {
            self.high_count = 0;
        }
    }

    /// True while an Active guard is progressively relaxing its limits.
    pub fn is_recovering(&self) -> bool {
        self.state == SurvivalState::Active && self.recovery_stage > 0
    }

    /// Current recovery stage (0 = full limits, 1/2 = staged relaxation).
    pub fn recovery_stage(&self) -> u8 {
        self.recovery_stage
    }

    /// 推进保活状态机并返回本次决策（纯逻辑，不触碰 cgroupfs）。
    ///
    /// * `Idle`：连续 `trigger_samples` 次压力成立且能选出 offender 时进入 Active；
    ///   若只有压力但没有可限制对象则保持 Idle，避免无意义保护。
    /// * `Active`：压力持续时保持/重选保护与上限；压力回落后采用双阈值迟滞
    ///   （`release_mem_margin_ratio` / `release_pressure_ratio`）和漏桶 calm 信用，
    ///   连续 `release_samples` 次确认 calm 且持续超过 `cooldown_secs` 后先进入
    ///   分级释放（先撤销 offender 上限，再撤销保护性上限，最后撤销保护并回到
    ///   Idle）。释放完成时记录 `last_release`，短时间内再次触发会按指数退避
    ///   延长下一次的 calm 确认时长，避免在阈值附近来回抖动。
    pub fn step(
        &mut self,
        snapshot: &Snapshot,
        cfg: &SurvivalConfig,
        now: Instant,
        cores: usize,
    ) -> SurvivalStep {
        self.step_with_protected(snapshot, cfg, now, cores, &[])
    }

    /// Like [`step`], but also treats `extra_protected` cgroups (for example
    /// classifier-derived critical-process cgroups) as protected and never
    /// selects them as offenders.
    pub fn step_with_protected(
        &mut self,
        snapshot: &Snapshot,
        cfg: &SurvivalConfig,
        now: Instant,
        cores: usize,
        extra_protected: &[CgroupPath],
    ) -> SurvivalStep {
        self.step_with_context(snapshot, cfg, now, cores, extra_protected, &[])
    }

    /// Like [`step_with_protected`], but accepts `preferred_offenders`
    /// (classifier `bulk` cgroups) which are capped ahead of other candidates
    /// under pressure, implementing the per-program "优先限制" level.
    pub fn step_with_context(
        &mut self,
        snapshot: &Snapshot,
        cfg: &SurvivalConfig,
        now: Instant,
        cores: usize,
        extra_protected: &[CgroupPath],
        preferred_offenders: &[CgroupPath],
    ) -> SurvivalStep {
        match self.state {
            SurvivalState::Idle => {
                let rearm = self
                    .last_release
                    .map(|t| now.saturating_duration_since(t).as_secs() < cfg.rearm_secs)
                    .unwrap_or(false);
                let (reasons, memory_pressure) = pressure_reasons(snapshot, cfg);
                if rearm {
                    self.high_count = 0;
                    return Self::step_result(self, false, false, Vec::new());
                }
                if reasons.is_empty() {
                    self.high_count = 0;
                    Self::step_result(self, false, false, reasons)
                } else {
                    self.high_count = self.high_count.saturating_add(1);
                    if self.high_count >= cfg.trigger_samples {
                        let initial_limit = if cfg.dynamic_max_offenders {
                            if severe_pressure(snapshot, cfg) {
                                usize::MAX
                            } else {
                                OFFENDER_RAMP_INITIAL
                            }
                        } else {
                            cfg.max_offenders.max(1)
                        };
                        let offenders = select_offenders_limited(
                            snapshot,
                            cfg,
                            cores,
                            memory_pressure,
                            extra_protected,
                            preferred_offenders,
                            initial_limit,
                        );
                        if offenders.is_empty() {
                            // Pressure exists but nothing safe to cap (e.g. baseline
                            // headroom is low with no heavy cgroup): do not engage
                            // and do not leave protections applied indefinitely.
                            self.high_count = 0;
                            return Self::step_result(self, false, false, reasons);
                        }
                        if let Some(prev_release) = self.last_release {
                            let window = Duration::from_secs(flap_window_secs(cfg));
                            if now.saturating_duration_since(prev_release) < window {
                                self.flap_count =
                                    self.flap_count.saturating_add(1).min(MAX_FLAP_BACKOFF);
                            } else {
                                self.flap_count = 0;
                            }
                        } else {
                            self.flap_count = 0;
                        }
                        self.state = SurvivalState::Active;
                        self.active_since = Some(now);
                        self.high_count = 0;
                        self.low_count = 0;
                        self.recovery_stage = 0;
                        self.stage_calm = 0;
                        self.last_offender_change = Some(now);
                        self.budgets.clear();
                        self.last_budget_adjust = None;
                        self.protection = build_protection(snapshot, cfg, extra_protected);
                        self.protected_limits = select_protected_limits(
                            snapshot,
                            cfg,
                            cores,
                            memory_pressure,
                            extra_protected,
                        );
                        self.offenders = offenders;
                        if cfg.enable_aggregate_budget {
                            self.ensure_budgets(snapshot, cfg, memory_pressure, now);
                            self.apply_budget_shares(cfg);
                        }
                        Self::step_result(self, true, false, reasons)
                    } else {
                        Self::step_result(self, false, false, reasons)
                    }
                }
            }
            SurvivalState::Active => {
                // Fast attack: any engage-threshold pressure immediately resets
                // the calm/recovery progress and re-tightens full limits.
                let (mut reasons, memory_pressure) = pressure_reasons(snapshot, cfg);
                // Our own cpu.max quotas can keep CPU PSI high while most CPU
                // capacity is actually idle. Ignore CPU PSI for Active
                // re-tightening/calm decisions when measured utilization is low.
                if cpu_pressure_is_self_throttled(snapshot, cores) {
                    reasons.retain(|reason| !reason.starts_with("psi_cpu_some="));
                }
                if !reasons.is_empty() {
                    self.high_count = self.high_count.saturating_add(1);
                    self.low_count = 0;
                    self.recovery_stage = 0;
                    self.stage_calm = 0;
                    // Re-evaluate targets while pressure persists so a new heavy
                    // cgroup replaces an old offender that has gone idle, but
                    // debounce membership changes to avoid thrashing the cohort.
                    self.protection = build_protection(snapshot, cfg, extra_protected);
                    self.protected_limits = select_protected_limits(
                        snapshot,
                        cfg,
                        cores,
                        memory_pressure,
                        extra_protected,
                    );
                    if cfg.dynamic_max_offenders {
                        // Gradual ramp: keep existing non-protected members and
                        // add one more heavy candidate every ramp interval while
                        // pressure persists, up to the dynamic cap. Members are
                        // not swapped out while their cgroup still exists.
                        self.offenders = self.ramp_offenders(
                            snapshot,
                            cfg,
                            cores,
                            memory_pressure,
                            extra_protected,
                            preferred_offenders,
                            now,
                        );
                    } else {
                        let new_offenders = select_offenders_limited(
                            snapshot,
                            cfg,
                            cores,
                            memory_pressure,
                            extra_protected,
                            preferred_offenders,
                            cfg.max_offenders.max(1),
                        );
                        let changed = sorted_cgroup_names(&self.offenders)
                            != sorted_cgroup_names(&new_offenders);
                        let old_present = self
                            .offenders
                            .iter()
                            .all(|o| snapshot.cgroups.iter().any(|cg| cg.path == o.cgroup));
                        let hold_elapsed = self
                            .last_offender_change
                            .map(|t| now.saturating_duration_since(t) >= OFFENDER_MIN_HOLD)
                            .unwrap_or(true);
                        if changed && (self.offenders.is_empty() || hold_elapsed || !old_present) {
                            self.offenders = new_offenders;
                            self.last_offender_change = Some(now);
                        } else if !changed {
                            self.offenders = new_offenders;
                        }
                    }
                    if cfg.enable_aggregate_budget {
                        self.ensure_budgets(snapshot, cfg, memory_pressure, now);
                        self.tighten_budgets(snapshot, cfg, now);
                        self.apply_budget_shares(cfg);
                    }
                    return Self::step_result(self, false, false, reasons);
                }

                // Deadband / hysteresis zone: pressure is below engage level but
                // not yet calm enough to release. Hold current limits, leak calm
                // credit slowly instead of resetting it abruptly.
                if !release_blocking_reasons(snapshot, cfg, cores).is_empty() {
                    self.high_count = 0;
                    self.low_count = self.low_count.saturating_sub(1);
                    self.stage_calm = self.stage_calm.saturating_sub(1);
                    if cfg.enable_aggregate_budget {
                        self.ensure_budgets(snapshot, cfg, false, now);
                        self.tighten_budgets(snapshot, cfg, now);
                        self.apply_budget_shares(cfg);
                    }
                    return Self::step_result(self, false, false, Vec::new());
                }

                // Calm: accumulate credit, then relax limits in stages so exit
                // is gradual and can be aborted instantly on re-pressure.
                self.high_count = 0;
                let elapsed = self
                    .active_since
                    .map(|t| now.saturating_duration_since(t).as_secs())
                    .unwrap_or(0);
                if self.recovery_stage == 0 {
                    self.low_count = self.low_count.saturating_add(1);
                    let needed = calm_samples_required(cfg, self.flap_count);
                    if self.low_count >= needed && elapsed >= cfg.cooldown_secs {
                        self.low_count = 0;
                        self.stage_calm = 0;
                        self.recovery_stage = 1;
                    }
                } else {
                    self.stage_calm = self.stage_calm.saturating_add(1);
                    let stage_needed = stage_calm_samples_required(cfg, self.flap_count);
                    if self.stage_calm >= stage_needed {
                        self.stage_calm = 0;
                        if self.recovery_stage == 1 {
                            self.recovery_stage = 2;
                        } else {
                            self.state = SurvivalState::Idle;
                            self.protection.clear();
                            self.protected_limits.clear();
                            self.offenders.clear();
                            self.budgets.clear();
                            self.last_budget_adjust = None;
                            self.last_offender_change = None;
                            self.active_since = None;
                            self.last_release = Some(now);
                            self.low_count = 0;
                            self.high_count = 0;
                            self.recovery_stage = 0;
                            self.stage_calm = 0;
                            return Self::step_result(self, false, true, Vec::new());
                        }
                    }
                }
                Self::step_result(self, false, false, Vec::new())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ramp_offenders(
        &mut self,
        snapshot: &Snapshot,
        cfg: &SurvivalConfig,
        cores: usize,
        memory_pressure: bool,
        extra_protected: &[CgroupPath],
        preferred_offenders: &[CgroupPath],
        now: Instant,
    ) -> Vec<OffenderSpec> {
        let protected = protected_prefixes(cfg, extra_protected);
        let excluded: Vec<CgroupPath> = cfg
            .exclude_cgroups
            .iter()
            .map(|p| CgroupPath::new(p.as_str()))
            .collect();
        let still_allowed = |path: &CgroupPath| -> bool {
            path.as_str() != "/"
                && !protected
                    .iter()
                    .any(|prefix| path.is_same_or_descendant_of(prefix))
                && !excluded
                    .iter()
                    .any(|prefix| path.is_same_or_descendant_of(prefix))
                && snapshot.cgroups.iter().any(|cg| cg.path == *path)
        };
        let mut names: Vec<CgroupPath> = Vec::new();
        for offender in &self.offenders {
            if still_allowed(&offender.cgroup) && !names.contains(&offender.cgroup) {
                names.push(offender.cgroup.clone());
            }
        }
        let removed = names.len() != self.offenders.len();
        let severe = severe_pressure(snapshot, cfg);
        let due = self
            .last_offender_change
            .map(|t| now.saturating_duration_since(t) >= OFFENDER_RAMP_INTERVAL)
            .unwrap_or(true);
        let mut added = 0usize;
        if severe || names.is_empty() || removed || due {
            let ranked = rank_offender_candidates(
                snapshot,
                cfg,
                memory_pressure,
                extra_protected,
                preferred_offenders,
            );
            let add_target = if severe || names.is_empty() {
                usize::MAX
            } else {
                1
            };
            for cand in ranked {
                if added >= add_target {
                    break;
                }
                if !names.contains(&cand.cg.path) {
                    names.push(cand.cg.path.clone());
                    added += 1;
                }
            }
        }
        if removed || added > 0 {
            self.last_offender_change = Some(now);
        }
        let members: Vec<&crate::core::model::CgroupSample> = names
            .iter()
            .filter_map(|path| snapshot.cgroups.iter().find(|cg| cg.path == *path))
            .collect();
        build_offender_specs(snapshot, cfg, cores, &members)
    }

    fn ensure_budgets(
        &mut self,
        snapshot: &Snapshot,
        cfg: &SurvivalConfig,
        memory_pressure: bool,
        now: Instant,
    ) {
        if !cfg.enable_aggregate_budget {
            return;
        }
        let total_bytes = snapshot
            .memory
            .map(|m| m.total_kb.saturating_mul(1024))
            .unwrap_or(0);
        if total_bytes == 0 {
            return;
        }
        let floor = ((total_bytes as f64 * BUDGET_FLOOR_RATIO) as u64).max(BUDGET_FLOOR_MIN_BYTES);
        let swap_budget = snapshot.memory.and_then(|m| {
            let swap_total = m.swap_total_kb.saturating_mul(1024);
            if swap_total == 0 {
                None
            } else {
                Some(
                    ((total_bytes as f64 * cfg.aggregate_swap_cap_ratio) as u64)
                        .max(BUDGET_SWAP_MIN_BYTES)
                        .min(swap_total),
                )
            }
        });
        let mut groups: Vec<CgroupPath> = self
            .offenders
            .iter()
            .filter(|_| memory_pressure || !self.budgets.is_empty())
            .filter_map(|o| aggregate_budget_group(&o.cgroup))
            .collect();
        groups.sort();
        groups.dedup();
        for group in groups {
            if self.budgets.iter().any(|b| b.cgroup == group) {
                continue;
            }
            let group_mem = group_memory_current_bytes(snapshot, &group);
            if group_mem == 0 {
                continue;
            }
            // Ceiling for growth: current app.slice usage plus small headroom.
            // Never start below live usage; leaf offender caps do the actual
            // reclaim while this aggregate limit prevents further growth.
            let headroom = budget_headroom_bytes(total_bytes);
            let initial = group_mem.saturating_add(headroom).max(floor);
            self.budgets.push(CgroupBudgetSpec {
                cgroup: group,
                memory_high_bytes: Some(initial),
                memory_max_bytes: None,
                memory_swap_max_bytes: swap_budget,
            });
        }
        if self.last_budget_adjust.is_none() && !self.budgets.is_empty() {
            self.last_budget_adjust = Some(now);
        }
    }

    fn tighten_budgets(&mut self, snapshot: &Snapshot, cfg: &SurvivalConfig, now: Instant) {
        if !cfg.enable_aggregate_budget || self.budgets.is_empty() {
            return;
        }
        let due = self
            .last_budget_adjust
            .map(|t| now.saturating_duration_since(t) >= BUDGET_ADJUST_INTERVAL)
            .unwrap_or(true);
        if !due {
            return;
        }
        let total_bytes = snapshot
            .memory
            .map(|m| m.total_kb.saturating_mul(1024))
            .unwrap_or(0);
        let floor = ((total_bytes as f64 * BUDGET_FLOOR_RATIO) as u64).max(BUDGET_FLOOR_MIN_BYTES);
        let headroom = budget_headroom_bytes(total_bytes);
        let mut changed = false;
        for budget in &mut self.budgets {
            let Some(high) = budget.memory_high_bytes else {
                continue;
            };
            let current = group_memory_current_bytes(snapshot, &budget.cgroup);
            if current == 0 {
                continue;
            }
            // Follow usage downward, but never lower the ceiling below live
            // usage + headroom; and never raise it (that would defeat the cap
            // on further growth).
            let target = current.saturating_add(headroom).max(floor);
            let new_high = high.min(target);
            if new_high < high {
                budget.memory_high_bytes = Some(new_high);
                changed = true;
            }
        }
        if changed {
            self.last_budget_adjust = Some(now);
        }
    }

    fn apply_budget_shares(&mut self, cfg: &SurvivalConfig) {
        for budget in &self.budgets {
            let Some(budget_bytes) = budget.memory_high_bytes else {
                continue;
            };
            let members: Vec<usize> = self
                .offenders
                .iter()
                .enumerate()
                .filter(|(_, o)| aggregate_budget_group(&o.cgroup).as_ref() == Some(&budget.cgroup))
                .map(|(i, _)| i)
                .collect();
            if members.is_empty() {
                continue;
            }
            let sum_current: u64 = members
                .iter()
                .map(|&i| self.offenders[i].memory_current_bytes)
                .fold(0u64, u64::saturating_add);
            let leaf_floor = (64 * 1024 * 1024).min(budget_bytes / members.len().max(1) as u64);
            for &idx in &members {
                let share = if sum_current > 0 {
                    let current = self.offenders[idx].memory_current_bytes;
                    ((budget_bytes as u128 * current as u128) / sum_current as u128) as u64
                } else {
                    budget_bytes / members.len() as u64
                };
                let share_high = share.max(leaf_floor).min(budget_bytes).max(1);
                // Keep the stricter of the fair share and the leaf cap already
                // computed from current availability (otherwise a growth-only
                // aggregate budget would loosen/overwrite the real offender cap).
                let existing_cap = self.offenders[idx].memory_high_bytes.max(1);
                let high = share_high.min(existing_cap);
                self.offenders[idx].memory_high_bytes = high;
                self.offenders[idx].memory_max_bytes = if cfg.enable_memory_max {
                    Some((high as f64 * cfg.memory_max_ratio) as u64)
                } else {
                    None
                };
            }
        }
    }

    fn step_result(
        policy: &SurvivalPolicy,
        newly_engaged: bool,
        released: bool,
        reasons: Vec<String>,
    ) -> SurvivalStep {
        let budgets = if policy.state == SurvivalState::Idle {
            Vec::new()
        } else {
            policy.budgets.clone()
        };
        let (protection, protected_limits, offenders) = if policy.state == SurvivalState::Idle {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            match policy.recovery_stage {
                0 => (
                    policy.protection.clone(),
                    policy.protected_limits.clone(),
                    policy.offenders.clone(),
                ),
                1 => (
                    policy.protection.clone(),
                    policy.protected_limits.clone(),
                    Vec::new(),
                ),
                _ => (policy.protection.clone(), Vec::new(), Vec::new()),
            }
        };
        SurvivalStep {
            state: policy.state,
            reasons,
            newly_engaged,
            released,
            protection,
            protected_limits,
            offenders,
            budgets,
            recovery_stage: policy.recovery_stage,
        }
    }
}

impl Default for SurvivalPolicy {
    fn default() -> Self {
        Self::new()
    }
}

fn memory_available_limit_bytes(total_kb: u64, cfg: &SurvivalConfig) -> u64 {
    let total_bytes = total_kb.saturating_mul(1024);
    let ratio_min = (total_bytes as f64 * cfg.mem_available_min_ratio) as u64;
    cfg.mem_available_min_bytes.max(ratio_min)
}

/// Return the systemd user-application aggregate slice (`.../app.slice`) that
/// contains `path`, if any. This lets the controller cap all user applications
/// with one hierarchical memory budget instead of only a Top-K leaf list.
fn budget_headroom_bytes(total_bytes: u64) -> u64 {
    BUDGET_HEADROOM_MIN_BYTES.max((total_bytes as f64 * BUDGET_HEADROOM_RATIO) as u64)
}

fn group_memory_current_bytes(snapshot: &Snapshot, group: &CgroupPath) -> u64 {
    snapshot
        .cgroups
        .iter()
        .filter(|cg| cg.path.is_same_or_descendant_of(group))
        .filter_map(|cg| cg.memory_current)
        .fold(0u64, u64::saturating_add)
}

fn aggregate_budget_group(path: &CgroupPath) -> Option<CgroupPath> {
    let parts: Vec<&str> = path
        .as_str()
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let idx = parts.iter().rposition(|part| *part == "app.slice")?;
    Some(CgroupPath::new(format!("/{}", parts[..=idx].join("/"))))
}

fn sorted_cgroup_names(offenders: &[OffenderSpec]) -> Vec<String> {
    let mut names: Vec<String> = offenders
        .iter()
        .map(|o| o.cgroup.as_str().to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Extra free-memory headroom above the engage threshold required for an
/// Active guard to count a sample as calm (hysteresis band).
fn release_memory_limit_bytes(total_kb: u64, cfg: &SurvivalConfig) -> u64 {
    let engage = memory_available_limit_bytes(total_kb, cfg);
    let total_bytes = total_kb.saturating_mul(1024);
    let margin = (total_bytes as f64 * cfg.release_mem_margin_ratio) as u64;
    engage.saturating_add(margin)
}

/// Fraction of total CPU capacity below which CPU PSI is considered an
/// artifact of our own offender cpu.max throttling rather than real CPU
/// contention. A 20-core host with <10 cores actually busy cannot be genuinely
/// CPU-starved; high PSI there comes from tasks waiting in throttled cgroups.
const CPU_UTILIZATION_SELF_THROTTLE_MAX: f64 = 0.50;

fn total_cpu_utilization(snapshot: &Snapshot, cores: usize) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut any = false;
    for cg in &snapshot.cgroups {
        if let Some(cpu) = cg.cpu_pct {
            any = true;
            sum += cpu.max(0.0);
        }
    }
    if !any {
        return None;
    }
    Some(sum / (cores.max(1) as f64 * 100.0))
}

/// True when CPU PSI is likely inflated by our own cgroup CPU caps: measured
/// CPU usage across samples is well below total capacity.
fn cpu_pressure_is_self_throttled(snapshot: &Snapshot, cores: usize) -> bool {
    total_cpu_utilization(snapshot, cores)
        .is_some_and(|utilization| utilization < CPU_UTILIZATION_SELF_THROTTLE_MAX)
}

/// Reasons that keep an Active guard from considering the system calm.
/// Uses lower pressure thresholds than `pressure_reasons` (hysteresis).
fn release_blocking_reasons(
    snapshot: &Snapshot,
    cfg: &SurvivalConfig,
    cores: usize,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(mem) = &snapshot.memory {
        let avail = mem.available_kb.saturating_mul(1024);
        let release = release_memory_limit_bytes(mem.total_kb, cfg);
        if avail < release {
            reasons.push(format!(
                "mem_available={}MiB<release={}MiB",
                avail / (1024 * 1024),
                release / (1024 * 1024)
            ));
        }
    }
    if snapshot.memory.is_none()
        && let Some(p) = &snapshot.memory_pressure
        && cfg.mem_pressure_high > 0.0
    {
        let release = cfg.mem_pressure_high * cfg.release_pressure_ratio;
        if p.some.avg10 >= release {
            reasons.push(format!("psi_mem_some={:.2}%>=release", p.some.avg10));
        }
    }
    if let Some(p) = &snapshot.cpu_pressure
        && cfg.cpu_pressure_high > 0.0
    {
        let release = cfg.cpu_pressure_high * cfg.release_pressure_ratio;
        if p.some.avg10 >= release && !cpu_pressure_is_self_throttled(snapshot, cores) {
            reasons.push(format!("psi_cpu_some={:.2}%>=release", p.some.avg10));
        }
    }
    reasons
}

fn flap_window_secs(cfg: &SurvivalConfig) -> u64 {
    cfg.rearm_secs.saturating_mul(6).max(FLAP_WINDOW_MIN_SECS)
}

fn backoff_multiplier(flap_count: u32) -> u32 {
    1u32 << flap_count.min(MAX_FLAP_BACKOFF)
}

fn calm_samples_required(cfg: &SurvivalConfig, flap_count: u32) -> u32 {
    cfg.release_samples
        .saturating_mul(backoff_multiplier(flap_count))
}

fn stage_calm_samples_required(cfg: &SurvivalConfig, flap_count: u32) -> u32 {
    (cfg.release_samples / 4)
        .max(1)
        .saturating_mul(backoff_multiplier(flap_count))
}

/// Fast boolean check of the same pressure conditions used by
/// [`pressure_reasons`]. Used by the daemon's high-frequency system probe to
/// avoid a full `/proc` scan while the system is idle.
pub fn pressure_detected(
    memory: Option<&crate::core::model::MemoryStats>,
    memory_pressure: Option<&crate::core::model::PsiStats>,
    cpu_pressure: Option<&crate::core::model::PsiStats>,
    cfg: &SurvivalConfig,
) -> bool {
    if let Some(mem) = memory {
        let avail = mem.available_kb.saturating_mul(1024);
        let min = memory_available_limit_bytes(mem.total_kb, cfg);
        if avail < min {
            return true;
        }
    }
    if memory.is_none()
        && let Some(p) = memory_pressure
        && cfg.mem_pressure_high > 0.0
        && p.some.avg10 >= cfg.mem_pressure_high
    {
        return true;
    }
    if let Some(p) = cpu_pressure
        && cfg.cpu_pressure_high > 0.0
        && p.some.avg10 >= cfg.cpu_pressure_high
    {
        return true;
    }
    false
}

/// Evaluate pressure signals. Returns `(reasons, memory_triggered)`.
///
/// Memory is driven by `MemAvailable` headroom (fast and not self-inflated by
/// memory.high throttling). Global memory PSI is used only as a fallback when
/// `/proc/meminfo` is unavailable. I/O PSI is intentionally not a trigger for
/// the survival guard: tasks throttled by `io.max` keep global I/O PSI high.
fn pressure_reasons(snapshot: &Snapshot, cfg: &SurvivalConfig) -> (Vec<String>, bool) {
    let mut reasons = Vec::new();
    let mut memory_triggered = false;

    if let Some(mem) = &snapshot.memory {
        let avail = mem.available_kb.saturating_mul(1024);
        let min = memory_available_limit_bytes(mem.total_kb, cfg);
        if avail < min {
            memory_triggered = true;
            reasons.push(format!(
                "mem_available={}MiB<{}MiB",
                avail / (1024 * 1024),
                min / (1024 * 1024)
            ));
        }
    }
    if snapshot.memory.is_none()
        && let Some(p) = &snapshot.memory_pressure
        && cfg.mem_pressure_high > 0.0
        && p.some.avg10 >= cfg.mem_pressure_high
    {
        memory_triggered = true;
        reasons.push(format!("psi_mem_some={:.2}%", p.some.avg10));
    }
    if let Some(p) = &snapshot.cpu_pressure
        && cfg.cpu_pressure_high > 0.0
        && p.some.avg10 >= cfg.cpu_pressure_high
    {
        reasons.push(format!("psi_cpu_some={:.2}%", p.some.avg10));
    }
    (reasons, memory_triggered)
}

/// 根据 `protected_cgroups` 配置与分类器额外保护 cgroup 生成保护规格
/// （去重；不判断 cgroup 是否存在，由执行器跳过缺失项）。
fn build_protection(
    snapshot: &Snapshot,
    cfg: &SurvivalConfig,
    extra_protected: &[CgroupPath],
) -> Vec<ProtectionSpec> {
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    let configured = cfg
        .protected_cgroups
        .iter()
        .map(|raw| CgroupPath::new(raw.as_str()));
    for path in configured.chain(extra_protected.iter().cloned()) {
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    let total_bytes = snapshot
        .memory
        .map(|m| m.total_kb.saturating_mul(1024))
        .unwrap_or(0);
    let low_cap = if total_bytes > 0 {
        ((total_bytes as f64 * PROTECTED_LOW_MAX_RATIO) as u64).max(cfg.critical_memory_low_bytes)
    } else {
        u64::MAX
    };
    let mut desired_min: Vec<u64> = Vec::with_capacity(paths.len());
    let mut specs: Vec<ProtectionSpec> = Vec::with_capacity(paths.len());
    for path in paths {
        let current = group_memory_current_bytes(snapshot, &path);
        let headroom = ((current as f64 * PROTECTED_LOW_HEADROOM_RATIO) as u64)
            .max(PROTECTED_LOW_HEADROOM_MIN_BYTES);
        let memory_low = current
            .saturating_add(headroom)
            .max(cfg.critical_memory_low_bytes)
            .min(low_cap)
            .max(cfg.critical_memory_low_bytes);
        let min = current.min(PROTECTED_MIN_PER_CGROUP_MAX_BYTES);
        desired_min.push(min);
        specs.push(ProtectionSpec {
            cgroup: path,
            cpu_weight: cfg.critical_cpu_weight,
            memory_low_bytes: memory_low,
            memory_min_bytes: min,
        });
    }
    // Bound the total hard reservation to PROTECTED_MIN_TOTAL_RATIO of RAM.
    let sum_min: u64 = desired_min.iter().copied().fold(0u64, u64::saturating_add);
    let total_min_budget = (total_bytes as f64 * PROTECTED_MIN_TOTAL_RATIO) as u64;
    if total_bytes > 0 && sum_min > total_min_budget && sum_min > 0 {
        for (spec, desired) in specs.iter_mut().zip(desired_min) {
            spec.memory_min_bytes =
                ((desired as u128 * total_min_budget as u128) / sum_min as u128) as u64;
        }
    }
    specs
}

/// Effective protected prefix set: configured `[survival].protected_cgroups`
/// plus classifier-derived protected cgroups (critical processes and their
/// ancestor closure present in the snapshot).
fn protected_prefixes(cfg: &SurvivalConfig, extra_protected: &[CgroupPath]) -> Vec<CgroupPath> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in cfg
        .protected_cgroups
        .iter()
        .map(|raw| CgroupPath::new(raw.as_str()))
        .chain(extra_protected.iter().cloned())
    {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// Protected cgroups are normally never capped, but a protected service that
/// itself becomes an extreme CPU / memory / I/O consumer gets a hard ceiling
/// on the triggered dimension(s) so it cannot take down the whole host.
fn select_protected_limits(
    snapshot: &Snapshot,
    cfg: &SurvivalConfig,
    cores: usize,
    memory_triggered: bool,
    extra_protected: &[CgroupPath],
) -> Vec<ProtectedLimitSpec> {
    let protected = protected_prefixes(cfg, extra_protected);
    if protected.is_empty() {
        return Vec::new();
    }
    let cores_f = cores.max(1) as f64;
    let total_mem = snapshot
        .memory
        .map(|m| m.total_kb.saturating_mul(1024))
        .unwrap_or(0);
    let cpu_cap_quota =
        ((cores_f * cfg.protected_cap_cpu_ratio).clamp(0.1, cores_f) * 100_000.0).round() as u64;
    let memory_cap = if total_mem > 0 {
        ((total_mem as f64 * cfg.protected_memory_cap_ratio) as u64)
            .max(cfg.critical_memory_low_bytes)
    } else {
        cfg.critical_memory_low_bytes.saturating_mul(2)
    };

    let mut out = Vec::new();
    for cg in &snapshot.cgroups {
        if cg.path.as_str() == "/" {
            continue;
        }
        if !protected
            .iter()
            .any(|prefix| cg.path.is_same_or_descendant_of(prefix))
        {
            continue;
        }
        let cpu = cg.cpu_pct.unwrap_or(0.0);
        let mem = cg.memory_current.unwrap_or(0);
        let io_bps = cg.read_bps.saturating_add(cg.write_bps) as f64;

        let high_cpu = cfg.protected_high_cpu_ratio > 0.0
            && cpu > cores_f * 100.0 * cfg.protected_high_cpu_ratio;
        let high_mem = memory_triggered
            && cfg.protected_high_memory_ratio > 0.0
            && total_mem > 0
            && (mem as f64) >= total_mem as f64 * cfg.protected_high_memory_ratio;
        let high_io = io_bps >= cfg.protected_high_io_bps as f64;
        if !high_cpu && !high_mem && !high_io {
            continue;
        }

        let cpu_max = if high_cpu {
            Some((cpu_cap_quota, 100_000))
        } else {
            None
        };
        let memory_high_bytes = if high_mem { Some(memory_cap) } else { None };
        let memory_max_bytes = if high_mem && cfg.enable_memory_max {
            Some((memory_cap as f64 * cfg.memory_max_ratio) as u64)
        } else {
            None
        };
        let io = if high_io && cfg.apply_io_limits {
            Some(IoLimitSpec {
                read_bps: cfg.offender_io_read_bps,
                write_bps: cfg.offender_io_write_bps,
                read_iops: cfg.offender_io_read_iops,
                write_iops: cfg.offender_io_write_iops,
            })
        } else {
            None
        };
        out.push(ProtectedLimitSpec {
            cgroup: cg.path.clone(),
            cpu_max,
            memory_high_bytes,
            memory_max_bytes,
            io,
        });
    }
    out
}

/// Collect readable process names for a cgroup so notifications can show
/// process names instead of long, systemd-generated cgroup paths.
fn cgroup_process_info(
    snapshot: &Snapshot,
    cg: &crate::core::model::CgroupSample,
) -> (Vec<String>, usize) {
    let members: BTreeSet<_> = cg.members.iter().copied().collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0usize;
    for proc in &snapshot.processes {
        if proc.cgroup != cg.path && !members.contains(&proc.key) {
            continue;
        }
        let comm = proc.comm.trim();
        if comm.is_empty() {
            continue;
        }
        total += 1;
        *counts.entry(comm.to_string()).or_insert(0) += 1;
    }
    let mut ordered: Vec<(String, usize)> = counts.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let names = ordered.into_iter().map(|(name, _)| name).collect();
    (names, total)
}

/// Detect a sharp/severe pressure spike: any PSI some avg10 above the severe
/// threshold, or MemAvailable below half of the engage threshold. Under severe
/// pressure the ramp adds every qualified non-protected candidate immediately
/// instead of waiting one per interval.
fn severe_pressure(snapshot: &Snapshot, cfg: &SurvivalConfig) -> bool {
    let mem_psi = snapshot
        .memory_pressure
        .map(|p| p.some.avg10)
        .unwrap_or(0.0);
    let cpu_psi = snapshot.cpu_pressure.map(|p| p.some.avg10).unwrap_or(0.0);
    let io_psi = snapshot.psi.some.avg10;
    let severe_avail = snapshot.memory.as_ref().is_some_and(|m| {
        let engage = memory_available_limit_bytes(m.total_kb, cfg);
        m.available_kb.saturating_mul(1024) < engage / 2
    });
    mem_psi >= SEVERE_MEM_PSI
        || cpu_psi >= SEVERE_CPU_PSI
        || io_psi >= SEVERE_IO_PSI
        || severe_avail
}

/// A ranked non-protected heavy cgroup candidate.
struct OffenderCandidate<'a> {
    cg: &'a crate::core::model::CgroupSample,
    score: f64,
    memory: u64,
    preferred: bool,
}

/// Rank eligible non-protected heavy cgroups. Candidate condition (any):
/// CPU% above threshold, read+write above threshold, or (under memory
/// pressure) memory.current above threshold. Ordering: "优先限制" (bulk)
/// cgroups first, then memory footprint (memory pressure) or composite score
/// (CPU/IO pressure), then the other key and cgroup path as deterministic tie-break.
fn rank_offender_candidates<'a>(
    snapshot: &'a Snapshot,
    cfg: &SurvivalConfig,
    memory_triggered: bool,
    extra_protected: &[CgroupPath],
    preferred_offenders: &[CgroupPath],
) -> Vec<OffenderCandidate<'a>> {
    let protected = protected_prefixes(cfg, extra_protected);
    let excluded: Vec<CgroupPath> = cfg
        .exclude_cgroups
        .iter()
        .map(|p| CgroupPath::new(p.as_str()))
        .collect();
    let total_mem = snapshot
        .memory
        .map(|m| m.total_kb.saturating_mul(1024))
        .unwrap_or(0);
    let memory_offender_threshold = cfg
        .offender_min_memory_bytes
        .max((total_mem as f64 * cfg.memory_trigger_ratio) as u64);

    let mut candidates: Vec<OffenderCandidate<'a>> = Vec::new();
    for cg in &snapshot.cgroups {
        let path = &cg.path;
        if path.as_str() == "/" {
            continue;
        }
        if protected
            .iter()
            .any(|prefix| path.is_same_or_descendant_of(prefix))
            || excluded
                .iter()
                .any(|prefix| path.is_same_or_descendant_of(prefix))
        {
            continue;
        }
        let cpu = cg.cpu_pct.unwrap_or(0.0);
        let io_bps = cg.read_bps.saturating_add(cg.write_bps) as f64;
        let mem_bytes = cg.memory_current.unwrap_or(0) as f64;
        let active = cpu >= cfg.offender_min_cpu_pct
            || io_bps >= cfg.offender_min_io_bps as f64
            || (memory_triggered && mem_bytes >= memory_offender_threshold as f64);
        if !active {
            continue;
        }
        let score = cpu / 100.0 + io_bps / (50.0 * MIB) + mem_bytes / (256.0 * MIB);
        let preferred = preferred_offenders
            .iter()
            .any(|prefix| path.is_same_or_descendant_of(prefix));
        candidates.push(OffenderCandidate {
            cg,
            score,
            memory: cg.memory_current.unwrap_or(0),
            preferred,
        });
    }
    candidates.sort_by(|a, b| {
        b.preferred
            .cmp(&a.preferred)
            .then_with(|| {
                if memory_triggered {
                    b.memory.cmp(&a.memory)
                } else {
                    b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal)
                }
            })
            .then_with(|| {
                if memory_triggered {
                    b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal)
                } else {
                    b.memory.cmp(&a.memory)
                }
            })
            .then_with(|| a.cg.path.cmp(&b.cg.path))
    });
    candidates
}

/// Compute CPU/内存/IO caps for the chosen offender members. CPU quota keeps
/// `reserve_cpus` for the system and is shared equally among members; memory
/// caps are water-filled from current memory within available headroom and
/// `offender_memory_ratio`.
fn build_offender_specs(
    snapshot: &Snapshot,
    cfg: &SurvivalConfig,
    cores: usize,
    members: &[&crate::core::model::CgroupSample],
) -> Vec<OffenderSpec> {
    let count = members.len();
    if count == 0 {
        return Vec::new();
    }
    let total_mem = snapshot
        .memory
        .map(|m| m.total_kb.saturating_mul(1024))
        .unwrap_or(0);
    let cores_f = cores.max(1) as f64;
    let allowed_total = (cores_f - cfg.reserve_cpus).max(cores_f * 0.5).min(cores_f);

    // CPU quota is shared proportionally to each offender's current CPU load
    // (with a small per-offender floor). Equal splitting across many offenders
    // would starve a heavy app (e.g. 25 offenders -> 0.76 core each); weighted
    // sharing keeps the total CPU budget while letting heavy apps retain a
    // proportionate share.
    let cpu_usages: Vec<f64> = members
        .iter()
        .map(|cg| cg.cpu_pct.unwrap_or(0.0).max(0.0))
        .collect();
    let sum_cpu: f64 = cpu_usages.iter().sum();
    let quotas: Vec<u64> = cpu_usages
        .iter()
        .map(|&cpu| {
            let share = if sum_cpu > 0.0 {
                allowed_total * (cpu / sum_cpu)
            } else {
                allowed_total / count as f64
            };
            let effective = share.clamp(0.1, cores_f);
            ((effective * 100_000.0).round() as u64).clamp(10_000, (cores_f * 100_000.0) as u64)
        })
        .collect();

    // Memory caps are growth ceilings above each offender's live usage, never
    // below it: setting memory.high under live usage forces synchronous
    // reclaim and freezes that application (especially with swap full).
    // The aggregate app.slice budget separately bounds total desktop growth.
    let ratio_budget = (total_mem as f64 * cfg.offender_memory_ratio) as u64;
    let memory_highs: Vec<u64> = members
        .iter()
        .map(|cg| {
            let current = cg.memory_current.unwrap_or(0);
            let headroom = (current / 20).max(16 * 1024 * 1024);
            let target = current
                .saturating_add(headroom)
                .max(cfg.offender_memory_min_bytes);
            target.min(ratio_budget.max(current))
        })
        .collect();

    let io = if cfg.apply_io_limits {
        Some(IoLimitSpec {
            read_bps: cfg.offender_io_read_bps,
            write_bps: cfg.offender_io_write_bps,
            read_iops: cfg.offender_io_read_iops,
            write_iops: cfg.offender_io_write_iops,
        })
    } else {
        None
    };

    members
        .iter()
        .zip(quotas)
        .zip(memory_highs)
        .map(|((&cg, quota), memory_high)| {
            let memory_max = if cfg.enable_memory_max {
                Some((memory_high as f64 * cfg.memory_max_ratio) as u64)
            } else {
                None
            };
            let (process_names, process_count) = cgroup_process_info(snapshot, cg);
            OffenderSpec {
                cgroup: cg.path.clone(),
                cpu_quota_usec: quota,
                cpu_period_usec: 100_000,
                memory_high_bytes: memory_high,
                memory_max_bytes: memory_max,
                io: io.clone(),
                process_names,
                process_count,
                memory_current_bytes: cg.memory_current.unwrap_or(0),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn select_offenders_limited(
    snapshot: &Snapshot,
    cfg: &SurvivalConfig,
    cores: usize,
    memory_triggered: bool,
    extra_protected: &[CgroupPath],
    preferred_offenders: &[CgroupPath],
    limit: usize,
) -> Vec<OffenderSpec> {
    let ranked = rank_offender_candidates(
        snapshot,
        cfg,
        memory_triggered,
        extra_protected,
        preferred_offenders,
    );
    let members: Vec<&crate::core::model::CgroupSample> = ranked
        .into_iter()
        .take(limit.max(1))
        .map(|c| c.cg)
        .collect();
    build_offender_specs(snapshot, cfg, cores, &members)
}

// ---------------------------------------------------------------------------
// Actuator: cgroupfs writes + write-ahead journal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// journal 中的单条 cgroup 文件修改记录（保存原始内容用于还原）。
/// `devices` 记录 `io.max` 涉及的设备号，原文件为空时用于写回 `max` 重置行。
struct JournalEntry {
    cgroup: String,
    file: String,
    original: String,
    /// Last value successfully written by this daemon (for telemetry display).
    #[serde(default)]
    current: String,
    #[serde(default)]
    devices: Vec<String>,
}

/// Read-only view of one cgroup file currently modified by the actuator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedLimitInfo {
    pub cgroup: String,
    pub file: String,
    pub current: String,
    pub original: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// 被我们修改过的祖先 `cgroup.subtree_control` 原值记录。
struct SubtreeEntry {
    cgroup: String,
    original: String,
    /// Controllers explicitly added by us (empty for legacy journals).
    #[serde(default)]
    added: Vec<String>,
}

#[derive(Debug, Clone)]
struct SubtreeRecord {
    original: String,
    added: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// 写入 `/run/vitalguard-rs/survival-journal.json` 的完整 journal 结构。
struct JournalFile {
    version: u32,
    entries: Vec<JournalEntry>,
    subtree: Vec<SubtreeEntry>,
}

/// 保活执行器：管理 write-ahead journal，对 cgroupfs 写入保护值/上限并可完整回滚。
pub struct SurvivalActuator {
    journal_path: PathBuf,
    entries: BTreeMap<(String, String), JournalEntry>,
    subtree: BTreeMap<String, SubtreeRecord>,
    /// If recovery failed, do not let Drop/persist delete the damaged journal.
    protect_journal: bool,
    /// Last applied target plan; identical plans are skipped unless the retry
    /// interval elapses, avoiding repeated cgroupfs reads/writes every tick.
    last_applied: Option<(Instant, AppliedSignature)>,
    /// Last journal JSON written to disk, used to skip unchanged writes.
    last_persisted_json: Option<String>,
}

/// Limit-relevant subset of an Active `SurvivalStep` (ignores process names in
/// offender metadata so notification-only changes do not trigger re-applies).
type IoSig = Option<(u64, u64, u64, u64)>;
type BudgetSig = (String, Option<u64>, Option<u64>, Option<u64>);
type ProtectedLimitSig = (String, Option<(u64, u64)>, Option<u64>, Option<u64>, IoSig);
type OffenderSig = (String, u64, u64, u64, Option<u64>, IoSig);

#[derive(Debug, Clone, PartialEq, Eq)]
struct AppliedSignature {
    protection: Vec<(String, u32, u64, u64)>,
    protected_limits: Vec<ProtectedLimitSig>,
    offenders: Vec<OffenderSig>,
    budgets: Vec<BudgetSig>,
    devices: Vec<String>,
}

impl AppliedSignature {
    fn from_step(step: &SurvivalStep, devices: &[DeviceRef]) -> Self {
        let io_sig = |io: &Option<IoLimitSpec>| {
            io.as_ref()
                .map(|io| (io.read_bps, io.write_bps, io.read_iops, io.write_iops))
        };
        let mut protection: Vec<(String, u32, u64, u64)> = step
            .protection
            .iter()
            .map(|p| {
                (
                    p.cgroup.as_str().to_string(),
                    p.cpu_weight,
                    p.memory_low_bytes,
                    p.memory_min_bytes,
                )
            })
            .collect();
        protection.sort_by(|a, b| a.0.cmp(&b.0));
        let mut protected_limits: Vec<ProtectedLimitSig> = step
            .protected_limits
            .iter()
            .map(|p| {
                (
                    p.cgroup.as_str().to_string(),
                    p.cpu_max,
                    p.memory_high_bytes,
                    p.memory_max_bytes,
                    io_sig(&p.io),
                )
            })
            .collect();
        protected_limits.sort_by(|a, b| a.0.cmp(&b.0));
        let mut offenders: Vec<OffenderSig> = step
            .offenders
            .iter()
            .map(|o| {
                (
                    o.cgroup.as_str().to_string(),
                    o.cpu_quota_usec,
                    o.cpu_period_usec,
                    o.memory_high_bytes,
                    o.memory_max_bytes,
                    io_sig(&o.io),
                )
            })
            .collect();
        offenders.sort_by(|a, b| a.0.cmp(&b.0));
        let mut budgets: Vec<BudgetSig> = step
            .budgets
            .iter()
            .map(|b| {
                (
                    b.cgroup.as_str().to_string(),
                    b.memory_high_bytes,
                    b.memory_max_bytes,
                    b.memory_swap_max_bytes,
                )
            })
            .collect();
        budgets.sort_by(|a, b| a.0.cmp(&b.0));
        Self {
            protection,
            protected_limits,
            offenders,
            budgets,
            devices: devices.iter().map(|d| d.id.to_string()).collect(),
        }
    }
}

const ACTIVE_REAPPLY_INTERVAL: Duration = Duration::from_secs(5);

impl SurvivalActuator {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            journal_path: state_dir.join("survival-journal.json"),
            entries: BTreeMap::new(),
            subtree: BTreeMap::new(),
            protect_journal: false,
            last_applied: None,
            last_persisted_json: None,
        }
    }

    pub fn journal_path(&self) -> &Path {
        &self.journal_path
    }

    /// True if any cgroup change is still pending restoration.
    pub fn has_pending(&self) -> bool {
        !self.entries.is_empty() || !self.subtree.is_empty()
    }

    /// Restore any limits left by a previous crashed daemon.
    ///
    /// A corrupt or unreadable journal is copied to `<journal>.corrupt` and
    /// returned as an error; the caller must not continue writing cgroupfs
    /// changes on top of unknown pending state.
    pub fn recover(&mut self) -> io::Result<()> {
        if !self.journal_path.exists() {
            return Ok(());
        }
        let text = match fs::read_to_string(&self.journal_path) {
            Ok(text) => text,
            Err(e) => {
                self.preserve_corrupt_journal();
                self.protect_journal = true;
                return Err(io::Error::new(
                    e.kind(),
                    format!("failed to read {}: {e}", self.journal_path.display()),
                ));
            }
        };
        let journal: JournalFile = match serde_json::from_str(&text) {
            Ok(journal) => journal,
            Err(e) => {
                self.preserve_corrupt_journal();
                self.protect_journal = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("corrupt {}: {e}", self.journal_path.display()),
                ));
            }
        };
        for entry in journal.entries {
            self.entries
                .insert((entry.cgroup.clone(), entry.file.clone()), entry);
        }
        for entry in journal.subtree {
            let mut added = BTreeSet::new();
            added.extend(entry.added);
            self.subtree.insert(
                entry.cgroup,
                SubtreeRecord {
                    original: entry.original,
                    added,
                },
            );
        }
        info!(
            entries = self.entries.len(),
            subtree = self.subtree.len(),
            "recovering survival-guard limits from previous run"
        );
        self.restore_all();
        Ok(())
    }

    fn preserve_corrupt_journal(&self) {
        let backup = self.journal_path.with_extension("json.corrupt");
        if let Err(e) = fs::copy(&self.journal_path, &backup) {
            warn!(error = %e, from = %self.journal_path.display(), to = %backup.display(), "failed to preserve corrupt survival journal");
        } else {
            warn!(backup = %backup.display(), "preserved corrupt survival journal");
        }
    }

    fn persist(&mut self) -> io::Result<()> {
        if self.entries.is_empty() && self.subtree.is_empty() {
            if self.journal_path.exists() {
                fs::remove_file(&self.journal_path)?;
            }
            self.last_persisted_json = Some(String::new());
            return Ok(());
        }
        if self.protect_journal {
            return Ok(());
        }
        if let Some(parent) = self.journal_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = JournalFile {
            version: 1,
            entries: self.entries.values().cloned().collect(),
            subtree: self
                .subtree
                .iter()
                .map(|(cgroup, record)| SubtreeEntry {
                    cgroup: cgroup.clone(),
                    original: record.original.clone(),
                    added: record.added.iter().cloned().collect(),
                })
                .collect(),
        };
        let json = serde_json::to_string_pretty(&file)
            .map_err(|e| io::Error::other(format!("serialize survival journal: {e}")))?;
        if self.last_persisted_json.as_deref() == Some(json.as_str()) && self.journal_path.exists()
        {
            return Ok(());
        }
        let tmp = self.journal_path.with_extension("json.tmp");
        fs::write(&tmp, &json)?;
        fs::rename(&tmp, &self.journal_path)?;
        self.last_persisted_json = Some(json);
        Ok(())
    }

    /// Apply protections and offender caps for an Active step, restoring any
    /// earlier Active targets that are no longer in the desired set.
    pub fn apply(&mut self, step: &SurvivalStep, devices: &[DeviceRef]) {
        let signature = AppliedSignature::from_step(step, devices);
        if let Some((applied_at, previous)) = &self.last_applied
            && *previous == signature
            && applied_at.elapsed() < ACTIVE_REAPPLY_INTERVAL
        {
            return;
        }
        for budget in &step.budgets {
            self.apply_budget(budget);
        }
        for spec in &step.protection {
            self.apply_protection(spec);
        }
        for limit in &step.protected_limits {
            self.apply_protected_limit(limit, devices);
        }
        for offender in &step.offenders {
            self.apply_offender(offender, devices);
        }
        let desired = desired_entry_keys(step, devices);
        self.restore_removed_entries(&desired);
        if let Err(e) = self.persist() {
            warn!(error = %e, "failed to persist survival journal");
        }
        self.last_applied = Some((Instant::now(), signature));
    }

    /// Restore journaled files that are no longer desired in the Active step
    /// (for example an offender that went idle while pressure persists).
    fn restore_removed_entries(&mut self, desired: &BTreeSet<(String, String)>) {
        let stale: Vec<(String, String)> = self
            .entries
            .keys()
            .filter(|key| !desired.contains(*key))
            .cloned()
            .collect();
        for key in stale {
            if let Some(entry) = self.entries.get(&key).cloned()
                && self.restore_entry(&entry)
            {
                self.entries.remove(&key);
            }
        }
    }

    /// Restore one journaled cgroup file. Returns true when the entry can be
    /// removed from the journal (including when the cgroup no longer exists).
    fn restore_entry(&mut self, entry: &JournalEntry) -> bool {
        let path = cg_path(&entry.cgroup).join(&entry.file);
        if !path.exists() {
            return true;
        }
        let restore_value = build_io_restore(entry);
        if restore_value.trim().is_empty() {
            return true;
        }
        match fs::write(&path, format!("{}\n", restore_value.trim())) {
            Ok(()) => true,
            Err(e) => {
                warn!(cgroup = entry.cgroup, file = entry.file, error = %e, "failed to restore cgroup file");
                false
            }
        }
    }

    /// Apply a hierarchical aggregate budget (for example `app.slice`) to bound
    /// the total memory/swap of all applications beneath it.
    fn apply_budget(&mut self, spec: &CgroupBudgetSpec) {
        let cg = spec.cgroup.as_str();
        if let Err(e) = self.ensure_controller(cg, "memory") {
            debug!(cgroup = cg, error = %e, "memory controller unavailable for aggregate budget");
        }
        for (file, value) in [
            ("memory.high", spec.memory_high_bytes),
            ("memory.max", spec.memory_max_bytes),
            ("memory.swap.max", spec.memory_swap_max_bytes),
        ] {
            let Some(bytes) = value else {
                continue;
            };
            match read_cg_file(cg, file) {
                Ok(original) => {
                    if let Some(desired) = cap_memory_value(&original, bytes)
                        && let Err(e) = self.apply_file(cg, file, &desired, &[])
                    {
                        warn!(cgroup = cg, file, error = %e, "failed to apply aggregate budget");
                    }
                }
                Err(e) => {
                    debug!(cgroup = cg, file, error = %e, "aggregate budget file not available; skipped")
                }
            }
        }
    }

    /// 对受保护 cgroup 只升不降地提高 `cpu.weight` 与 `memory.low`；必要时先启用 cpu 控制器。
    fn apply_protection(&mut self, spec: &ProtectionSpec) {
        let cg = spec.cgroup.as_str();
        // Ensure cpu controller files exist for services under slices where
        // systemd did not enable the cpu controller (e.g. system.slice).
        if let Err(e) = self.ensure_controller(cg, "cpu") {
            debug!(cgroup = cg, error = %e, "cpu controller unavailable for protection");
        }
        // cpu.weight: raise only.
        match read_cg_file(cg, "cpu.weight") {
            Ok(original) => {
                let orig_val = original.trim().parse::<u32>().unwrap_or(0);
                let desired = orig_val.max(spec.cpu_weight).min(10_000);
                if desired > orig_val {
                    if let Err(e) = self.apply_file(cg, "cpu.weight", &desired.to_string(), &[]) {
                        warn!(cgroup = cg, error = %e, "failed to raise cpu.weight");
                    } else {
                        debug!(cgroup = cg, cpu_weight = desired, "raised cpu.weight");
                    }
                }
            }
            Err(e) => debug!(cgroup = cg, error = %e, "cpu.weight not readable; skipped"),
        }
        // memory.low: raise only. Make sure the memory controller is enabled
        // along the ancestor chain, otherwise memory.low silently does not exist.
        if spec.memory_low_bytes > 0 {
            if let Err(e) = self.ensure_controller(cg, "memory") {
                debug!(cgroup = cg, error = %e, "memory controller unavailable for protection");
            }
            match read_cg_file(cg, "memory.low") {
                Ok(original) => {
                    let orig_val = original.trim().parse::<u64>().unwrap_or(0);
                    let desired = orig_val.max(spec.memory_low_bytes);
                    if desired > orig_val {
                        if let Err(e) = self.apply_file(cg, "memory.low", &desired.to_string(), &[])
                        {
                            warn!(cgroup = cg, error = %e, "failed to raise memory.low");
                        } else {
                            debug!(cgroup = cg, memory_low = desired, "raised memory.low");
                        }
                    }
                }
                Err(e) => debug!(cgroup = cg, error = %e, "memory.low not readable; skipped"),
            }
        }
        // memory.min: bounded hard floor so protected working sets are not
        // reclaimed/swapped under severe global pressure. Restored via journal.
        if spec.memory_min_bytes > 0 {
            if let Err(e) = self.ensure_controller(cg, "memory") {
                debug!(cgroup = cg, error = %e, "memory controller unavailable for protection");
            }
            match read_cg_file(cg, "memory.min") {
                Ok(original) => {
                    let orig_val = original.trim().parse::<u64>().unwrap_or(0);
                    let desired = orig_val.max(spec.memory_min_bytes);
                    if desired > orig_val {
                        if let Err(e) = self.apply_file(cg, "memory.min", &desired.to_string(), &[])
                        {
                            warn!(cgroup = cg, error = %e, "failed to raise memory.min");
                        } else {
                            debug!(cgroup = cg, memory_min = desired, "raised memory.min");
                        }
                    }
                }
                Err(e) => debug!(cgroup = cg, error = %e, "memory.min not readable; skipped"),
            }
        }
    }

    /// 对“自身超高占用”的受保护 cgroup 施加仅限触发维度的硬上限（cpu.max / memory.high/max / io.max）。
    fn apply_protected_limit(&mut self, spec: &ProtectedLimitSpec, devices: &[DeviceRef]) {
        let cg = spec.cgroup.as_str();
        if let Some((quota, period)) = spec.cpu_max {
            if let Err(e) = self.ensure_controller(cg, "cpu") {
                debug!(cgroup = cg, error = %e, "cpu controller unavailable for protected ceiling");
            } else {
                match read_cg_file(cg, "cpu.max") {
                    Ok(original) => {
                        if let Some(desired) = cap_cpu_max(&original, quota, period)
                            && let Err(e) = self.apply_file(cg, "cpu.max", &desired, &[])
                        {
                            warn!(cgroup = cg, error = %e, "failed to apply protected cpu.max ceiling");
                        }
                    }
                    Err(e) => debug!(cgroup = cg, error = %e, "cpu.max not readable; skipped"),
                }
            }
        }
        if spec.memory_high_bytes.is_some() || spec.memory_max_bytes.is_some() {
            if let Err(e) = self.ensure_controller(cg, "memory") {
                debug!(cgroup = cg, error = %e, "memory controller unavailable for protected ceiling");
            } else {
                if let Some(bytes) = spec.memory_high_bytes {
                    match read_cg_file(cg, "memory.high") {
                        Ok(original) => {
                            if let Some(desired) = cap_memory_value(&original, bytes)
                                && let Err(e) = self.apply_file(cg, "memory.high", &desired, &[])
                            {
                                warn!(cgroup = cg, error = %e, "failed to apply protected memory.high ceiling");
                            }
                        }
                        Err(e) => {
                            debug!(cgroup = cg, error = %e, "memory.high not readable; skipped")
                        }
                    }
                }
                if let Some(bytes) = spec.memory_max_bytes {
                    match read_cg_file(cg, "memory.max") {
                        Ok(original) => {
                            if let Some(desired) = cap_memory_value(&original, bytes)
                                && let Err(e) = self.apply_file(cg, "memory.max", &desired, &[])
                            {
                                warn!(cgroup = cg, error = %e, "failed to apply protected memory.max ceiling");
                            }
                        }
                        Err(e) => {
                            debug!(cgroup = cg, error = %e, "memory.max not readable; skipped")
                        }
                    }
                }
            }
        }
        if let Some(io) = &spec.io
            && !devices.is_empty()
        {
            if let Err(e) = self.ensure_controller(cg, "io") {
                debug!(cgroup = cg, error = %e, "io.max skipped for protected ceiling");
                return;
            }
            match read_cg_file(cg, "io.max") {
                Ok(original) => {
                    let desired = build_io_max(&original, devices, io);
                    let device_list: Vec<String> =
                        devices.iter().map(|d| d.id.to_string()).collect();
                    if !desired.trim().is_empty()
                        && desired.trim() != original.trim()
                        && let Err(e) = self.apply_file(cg, "io.max", &desired, &device_list)
                    {
                        warn!(cgroup = cg, error = %e, "failed to apply protected io.max ceiling");
                    }
                }
                Err(e) => debug!(cgroup = cg, error = %e, "io.max not readable; skipped"),
            }
        }
    }

    /// 对普通重负载 cgroup 施加 cpu.max、memory.high、可选 memory.max 与 io.max（保留更严格的已有上限）。
    fn apply_offender(&mut self, spec: &OffenderSpec, devices: &[DeviceRef]) {
        let cg = spec.cgroup.as_str();

        if let Err(e) = self.ensure_controller(cg, "cpu") {
            debug!(cgroup = cg, error = %e, "cpu controller unavailable for offender");
        }
        if let Err(e) = self.ensure_controller(cg, "memory") {
            debug!(cgroup = cg, error = %e, "memory controller unavailable for offender");
        }

        // cpu.max
        match read_cg_file(cg, "cpu.max") {
            Ok(original) => {
                if let Some(desired) =
                    cap_cpu_max(&original, spec.cpu_quota_usec, spec.cpu_period_usec)
                    && let Err(e) = self.apply_file(cg, "cpu.max", &desired, &[])
                {
                    warn!(cgroup = cg, error = %e, "failed to apply cpu.max");
                }
            }
            Err(e) => debug!(cgroup = cg, error = %e, "cpu.max not readable; skipped"),
        }

        // memory.high
        match read_cg_file(cg, "memory.high") {
            Ok(original) => {
                if let Some(desired) = cap_memory_value(&original, spec.memory_high_bytes)
                    && let Err(e) = self.apply_file(cg, "memory.high", &desired, &[])
                {
                    warn!(cgroup = cg, error = %e, "failed to apply memory.high");
                }
            }
            Err(e) => debug!(cgroup = cg, error = %e, "memory.high not readable; skipped"),
        }

        // optional memory.max
        if let Some(max_bytes) = spec.memory_max_bytes {
            match read_cg_file(cg, "memory.max") {
                Ok(original) => {
                    if let Some(desired) = cap_memory_value(&original, max_bytes)
                        && let Err(e) = self.apply_file(cg, "memory.max", &desired, &[])
                    {
                        warn!(cgroup = cg, error = %e, "failed to apply memory.max");
                    }
                }
                Err(e) => debug!(cgroup = cg, error = %e, "memory.max not readable; skipped"),
            }
        }

        // io.max (best effort: requires io controller along the ancestor chain)
        if let Some(io) = &spec.io
            && !devices.is_empty()
        {
            if let Err(e) = self.ensure_controller(cg, "io") {
                debug!(cgroup = cg, error = %e, "io.max skipped (io controller unavailable)");
                return;
            }
            match read_cg_file(cg, "io.max") {
                Ok(original) => {
                    let desired = build_io_max(&original, devices, io);
                    let device_list: Vec<String> =
                        devices.iter().map(|d| d.id.to_string()).collect();
                    if !desired.trim().is_empty()
                        && desired.trim() != original.trim()
                        && let Err(e) = self.apply_file(cg, "io.max", &desired, &device_list)
                    {
                        warn!(cgroup = cg, error = %e, "failed to apply io.max");
                    }
                }
                Err(e) => debug!(cgroup = cg, error = %e, "io.max not readable; skipped"),
            }
        }
    }

    /// Read original value, record it write-ahead, then write the new value.
    /// Values are always compared trimmed; no-op when unchanged.
    fn apply_file(
        &mut self,
        cgroup: &str,
        file: &str,
        desired: &str,
        devices: &[String],
    ) -> io::Result<()> {
        let path = cg_path(cgroup).join(file);
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} does not exist", path.display()),
            ));
        }
        let original = fs::read_to_string(&path)?;
        if original.trim() == desired.trim() {
            return Ok(());
        }
        let key = (cgroup.to_string(), file.to_string());
        if !self.entries.contains_key(&key) {
            self.entries.insert(
                key.clone(),
                JournalEntry {
                    cgroup: cgroup.to_string(),
                    file: file.to_string(),
                    original: original.clone(),
                    current: String::new(),
                    devices: devices.to_vec(),
                },
            );
            self.persist()?;
        }
        fs::write(&path, format!("{}\n", desired.trim()))?;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.current = desired.trim().to_string();
        }
        Ok(())
    }

    /// Currently applied cgroup file changes (for GUI telemetry).
    pub fn applied_limits(&self) -> Vec<AppliedLimitInfo> {
        self.entries
            .values()
            .filter(|entry| !entry.current.is_empty())
            .map(|entry| AppliedLimitInfo {
                cgroup: entry.cgroup.clone(),
                file: entry.file.clone(),
                current: entry.current.clone(),
                original: entry.original.clone(),
            })
            .collect()
    }

    /// Ensure `controller` is enabled in `subtree_control` along the ancestor
    /// chain of `cgroup` so that the leaf gets its controller interface files.
    fn ensure_controller(&mut self, cgroup: &str, controller: &str) -> io::Result<()> {
        let ancestors = controller_ancestors(cgroup);
        for anc in &ancestors {
            let dir = cg_path(anc);
            if !dir.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("cgroup {anc} not found"),
                ));
            }
            let controllers = fs::read_to_string(dir.join("cgroup.controllers"))?;
            if !has_token(&controllers, controller) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{controller} controller not available at {anc}"),
                ));
            }
            let subtree = fs::read_to_string(dir.join("cgroup.subtree_control"))?;
            if !has_token(&subtree, controller) {
                if !self.subtree.contains_key(anc) {
                    self.subtree.insert(
                        anc.clone(),
                        SubtreeRecord {
                            original: subtree.clone(),
                            added: BTreeSet::new(),
                        },
                    );
                }
                let mut newly_recorded = false;
                if let Some(record) = self.subtree.get_mut(anc) {
                    newly_recorded = record.added.insert(controller.to_string());
                }
                if newly_recorded {
                    self.persist()?;
                }
                if let Err(e) = fs::write(
                    dir.join("cgroup.subtree_control"),
                    format!("+{controller}\n"),
                ) {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("enable +{controller} at {anc}: {e}"),
                    ));
                }
            }
        }
        let leaf_file = cg_path(cgroup).join(format!("{controller}.max"));
        // Not every controller exposes `<controller>.max` (cpu uses cpu.max,
        // memory uses memory.max, io uses io.max) — just verify the directory
        // now exposes at least one controller file.
        let leaf_dir = cg_path(cgroup);
        let exposed = leaf_dir.join(format!("{controller}.max")).exists()
            || leaf_dir.join(format!("{controller}.weight")).exists()
            || match controller {
                "memory" => leaf_dir.join("memory.current").exists(),
                _ => leaf_file.exists(),
            };
        if !exposed {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{controller} interface not available in {} after enabling controller",
                    leaf_dir.display()
                ),
            ));
        }
        Ok(())
    }

    /// Restore all modified cgroup files and subtree controls.
    pub fn restore_all(&mut self) {
        self.last_applied = None;
        let keys: Vec<(String, String)> = self.entries.keys().cloned().collect();
        for key in keys {
            let Some(entry) = self.entries.get(&key).cloned() else {
                continue;
            };
            if self.restore_entry(&entry) {
                self.entries.remove(&key);
            }
        }

        // Restore subtree_control deepest-first: remove only controllers that
        // we explicitly added (never controllers enabled by systemd/others).
        let mut subtree_keys: Vec<String> = self.subtree.keys().cloned().collect();
        subtree_keys.sort_by_key(|p| std::cmp::Reverse(p.matches('/').count()));
        for anc in subtree_keys {
            let Some(record) = self.subtree.get(&anc).cloned() else {
                continue;
            };
            let dir = cg_path(&anc);
            let current = match fs::read_to_string(dir.join("cgroup.subtree_control")) {
                Ok(current) => current,
                Err(e) => {
                    warn!(cgroup = anc, error = %e, "failed to read cgroup.subtree_control; keeping journal entry");
                    continue;
                }
            };
            let original_tokens: BTreeSet<&str> = record.original.split_whitespace().collect();
            let current_tokens: BTreeSet<&str> = current.split_whitespace().collect();
            let to_remove: Vec<String> = if record.added.is_empty() {
                // Legacy journal without explicit added-controller list.
                current_tokens
                    .iter()
                    .filter(|tok| !original_tokens.contains(*tok))
                    .map(|tok| (*tok).to_string())
                    .collect()
            } else {
                record
                    .added
                    .iter()
                    .filter(|ctrl| current_tokens.contains(ctrl.as_str()))
                    .cloned()
                    .collect()
            };
            let mut failed_controllers = BTreeSet::new();
            for ctrl in to_remove {
                // Removing a controller can transiently return EBUSY while
                // descendant css's are still being offlined; retry briefly
                // (remaining failures stay journaled and are retried later).
                let mut ok = false;
                let mut last_err = None;
                for attempt in 0..4 {
                    match fs::write(dir.join("cgroup.subtree_control"), format!("-{ctrl}\n")) {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) => {
                            last_err = Some(e);
                            if attempt < 3 {
                                std::thread::sleep(std::time::Duration::from_millis(40));
                            }
                        }
                    }
                }
                if !ok {
                    if let Some(e) = last_err {
                        warn!(cgroup = anc, controller = ctrl, error = %e, "failed to remove controller from subtree_control");
                    }
                    failed_controllers.insert(ctrl);
                }
            }
            if failed_controllers.is_empty() {
                self.subtree.remove(&anc);
            } else if let Some(record) = self.subtree.get_mut(&anc) {
                record.added = failed_controllers;
            }
        }

        if let Err(e) = self.persist() {
            warn!(error = %e, "failed to update survival journal after restore");
        }
    }
}

/// 执行器析构时尽力还原，作为退出路径的兜底（正常运行路径会显式 restore_all）。
impl Drop for SurvivalActuator {
    fn drop(&mut self) {
        if !self.protect_journal {
            self.restore_all();
        }
    }
}

/// 将 cgroup v2 路径转换为 `/sys/fs/cgroup` 下的绝对目录路径。
fn cg_path(cgroup: &str) -> PathBuf {
    if cgroup == "/" {
        PathBuf::from("/sys/fs/cgroup")
    } else {
        PathBuf::from("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'))
    }
}

/// 读取叶子 cgroup 的控制文件内容。
fn read_cg_file(cgroup: &str, file: &str) -> io::Result<String> {
    fs::read_to_string(cg_path(cgroup).join(file))
}

/// 按空白分词后判断是否包含指定控制器/标志。
fn has_token(haystack: &str, needle: &str) -> bool {
    haystack.split_whitespace().any(|t| t == needle)
}

/// Ancestor cgroups whose `subtree_control` must contain a controller for
/// `cgroup`'s own interface files to exist: `/`, `/a`, `/a/b` for `/a/b/c`.
fn controller_ancestors(cgroup: &str) -> Vec<String> {
    let path = CgroupPath::new(cgroup);
    let mut chain = path.ancestors_excluding_root();
    chain.reverse(); // /a, /a/b, /a/b/c
    if !chain.is_empty() {
        chain.pop(); // drop leaf itself
    }
    let mut out = vec!["/".to_string()];
    out.extend(chain.into_iter().map(|p| p.as_str().to_string()));
    out
}

/// Apply `quota period` unless the existing `cpu.max` is already stricter.
fn cap_cpu_max(original: &str, quota: u64, period: u64) -> Option<String> {
    let mut parts = original.split_whitespace();
    let first = parts.next().unwrap_or("max");
    if let Ok(orig_quota) = first.parse::<u64>() {
        let orig_period = parts
            .next()
            .and_then(|p| p.parse::<u64>().ok())
            .unwrap_or(period);
        // Compare normalized rates (quota / period).
        if orig_quota as f64 / orig_period as f64 <= quota as f64 / period as f64 {
            return None;
        }
    }
    Some(format!("{quota} {period}"))
}

/// Apply a byte limit unless the existing value is already stricter; `"max"`
/// is treated as unlimited.
fn cap_memory_value(original: &str, desired: u64) -> Option<String> {
    let trimmed = original.trim();
    if trimmed != "max"
        && let Ok(orig) = trimmed.parse::<u64>()
        && orig <= desired
    {
        return None;
    }
    Some(desired.to_string())
}

/// Compute the cgroup control files that should remain journaled for `step`.
fn desired_entry_keys(step: &SurvivalStep, devices: &[DeviceRef]) -> BTreeSet<(String, String)> {
    let mut keys = BTreeSet::new();
    let mut add = |cgroup: &str, file: &str| {
        keys.insert((cgroup.to_string(), file.to_string()));
    };
    for budget in &step.budgets {
        if budget.memory_high_bytes.is_some() {
            add(budget.cgroup.as_str(), "memory.high");
        }
        if budget.memory_max_bytes.is_some() {
            add(budget.cgroup.as_str(), "memory.max");
        }
        if budget.memory_swap_max_bytes.is_some() {
            add(budget.cgroup.as_str(), "memory.swap.max");
        }
    }
    for spec in &step.protection {
        add(spec.cgroup.as_str(), "cpu.weight");
        if spec.memory_low_bytes > 0 {
            add(spec.cgroup.as_str(), "memory.low");
        }
        if spec.memory_min_bytes > 0 {
            add(spec.cgroup.as_str(), "memory.min");
        }
    }
    for limit in &step.protected_limits {
        if limit.cpu_max.is_some() {
            add(limit.cgroup.as_str(), "cpu.max");
        }
        if limit.memory_high_bytes.is_some() {
            add(limit.cgroup.as_str(), "memory.high");
        }
        if limit.memory_max_bytes.is_some() {
            add(limit.cgroup.as_str(), "memory.max");
        }
        if limit.io.is_some() && !devices.is_empty() {
            add(limit.cgroup.as_str(), "io.max");
        }
    }
    for offender in &step.offenders {
        add(offender.cgroup.as_str(), "cpu.max");
        add(offender.cgroup.as_str(), "memory.high");
        if offender.memory_max_bytes.is_some() {
            add(offender.cgroup.as_str(), "memory.max");
        }
        if offender.io.is_some() && !devices.is_empty() {
            add(offender.cgroup.as_str(), "io.max");
        }
    }
    keys
}

/// Build the content written back to restore a journaled file.
///
/// `io.max` updates are per-device: writing only the original device lines
/// leaves limits on managed devices that were not present in the original
/// file. Reset all added devices first, then write the original lines back.
fn build_io_restore(entry: &JournalEntry) -> String {
    if entry.file != "io.max" {
        return entry.original.clone();
    }
    let original = entry.original.trim();
    let original_devices: BTreeSet<&str> = original
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let mut lines: Vec<String> = Vec::new();
    for dev in &entry.devices {
        if !original_devices.contains(dev.as_str()) {
            lines.push(format!("{dev} rbps=max wbps=max riops=max wiops=max"));
        }
    }
    for line in original.lines() {
        let line = line.trim();
        if !line.is_empty() {
            lines.push(line.to_string());
        }
    }
    lines.join("\n")
}

/// Build new `io.max` content: preserve unrelated device lines, and for each
/// managed device keep the stricter of existing limits and the desired caps.
fn build_io_max(original: &str, devices: &[DeviceRef], io: &IoLimitSpec) -> String {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for line in original.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(dev) = line.split_whitespace().next() {
            lines.insert(dev.to_string(), line.to_string());
        }
    }
    for dev in devices {
        let id = dev.id.to_string();
        let existing = lines.get(&id).map(String::as_str).unwrap_or("");
        let (rbps, wbps, riops, wiops) = parse_io_max_line(existing);
        let pick = |existing: Option<u64>, desired: u64| -> u64 {
            existing.map_or(desired, |v| v.min(desired))
        };
        lines.insert(
            id.clone(),
            format!(
                "{id} rbps={} wbps={} riops={} wiops={}",
                pick(rbps, io.read_bps),
                pick(wbps, io.write_bps),
                pick(riops, io.read_iops),
                pick(wiops, io.write_iops)
            ),
        );
    }
    if lines.is_empty() {
        return String::new();
    }
    let out: Vec<String> = lines.into_values().collect();
    out.join("\n")
}

/// Parse `rbps/wbps/riops/wiops` from an `io.max` line; `max`/missing -> None.
fn parse_io_max_line(line: &str) -> (Option<u64>, Option<u64>, Option<u64>, Option<u64>) {
    let mut rbps = None;
    let mut wbps = None;
    let mut riops = None;
    let mut wiops = None;
    for token in line.split_whitespace().skip(1) {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        let parsed = value.parse::<u64>().ok();
        match key {
            "rbps" => rbps = parsed,
            "wbps" => wbps = parsed,
            "riops" => riops = parsed,
            "wiops" => wiops = parsed,
            _ => {}
        }
    }
    (rbps, wbps, riops, wiops)
}

pub fn online_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// 测试用保活配置：从仓库随附的配置文件加载（保护 cgroup 名单不在代码中写死）。
    fn loaded_survival_cfg() -> SurvivalConfig {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        Config::load_files(&[root.join("config/10-system.toml")])
            .expect("shipped config files should load")
            .survival
    }
    use crate::core::model::{CgroupSample, DeviceId, MemoryStats, ProcessKey, PsiLine, PsiStats};

    fn psi(avg10: f64) -> PsiStats {
        let line = PsiLine {
            avg10,
            avg60: avg10,
            avg300: avg10,
            total: 0,
        };
        PsiStats {
            some: line,
            full: line,
        }
    }

    fn cg(path: &str, cpu: f64, io: u64, mem: u64) -> CgroupSample {
        CgroupSample {
            path: CgroupPath::new(path),
            read_bps: io,
            write_bps: 0,
            members: vec![ProcessKey {
                pid: 100,
                starttime: 1,
            }],
            cpu_pct: Some(cpu),
            memory_current: Some(mem),
        }
    }

    fn snapshot(memory: MemoryStats, cgroups: Vec<CgroupSample>, psi_avg: f64) -> Snapshot {
        Snapshot {
            collected_at_unix_ms: 0,
            interval_ms: 500,
            psi: psi(psi_avg),
            cpu_pressure: None,
            memory_pressure: None,
            memory: Some(memory),
            writeback: None,
            devices: vec![DeviceRef {
                id: DeviceId {
                    major: 254,
                    minor: 0,
                },
                name: Some("vda".to_string()),
                mountpoints: vec!["/".to_string()],
                rotational: Some(true),
            }],
            processes: Vec::new(),
            cgroups,
        }
    }

    fn mem(total_mb: u64, avail_mb: u64) -> MemoryStats {
        MemoryStats {
            total_kb: total_mb * 1024,
            available_kb: avail_mb * 1024,
            free_kb: avail_mb * 1024,
            dirty_kb: 0,
            writeback_kb: 0,
            swap_total_kb: 0,
            swap_free_kb: 0,
        }
    }

    #[test]
    fn extreme_protected_cgroup_gets_ceiling_on_triggered_dimensions() {
        let mut cfg = loaded_survival_cfg();
        cfg.protected_cgroups
            .push("/system.slice/example.service".to_string());
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        // A protected example.service is a CPU hog (180% > 80% of 2 cores) and IO hog
        // (120 MiB/s >= 100 MiB/s); compile session is the non-protected offender.
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg("/system.slice/example.service", 180.0, 120 << 20, 256 << 20),
                cg("/user.slice/u/session.scope", 100.0, 10 << 20, 100 << 20),
            ],
            1.0,
        );
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step(&snap, &cfg, t0 + std::time::Duration::from_millis(500), 2);
        assert!(step.newly_engaged);
        // example.service remains protected (cpu.weight / memory.low) ...
        assert!(
            step.protection
                .iter()
                .any(|p| p.cgroup.as_str() == "/system.slice/example.service")
        );
        // ... but also gets hard ceilings for CPU and I/O (not memory: memory_triggered
        // threshold is 50% of MemTotal; 256 MiB < 350 MiB, so no memory cap).
        let limit = step
            .protected_limits
            .iter()
            .find(|p| p.cgroup.as_str() == "/system.slice/example.service")
            .expect("example.service should get protected ceilings");
        assert_eq!(limit.cpu_max, Some((100_000, 100_000))); // 0.5 × 2 cores
        assert_eq!(limit.memory_high_bytes, None);
        assert!(limit.io.is_some());
        // compile session is still the normal offender.
        assert!(
            step.offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/user.slice/u/session.scope")
        );
        assert!(
            !step
                .offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/system.slice/example.service")
        );
    }

    #[test]
    fn extreme_protected_memory_hog_gets_memory_high_ceiling() {
        let mut cfg = loaded_survival_cfg();
        cfg.protected_cgroups
            .push("/system.slice/example.service".to_string());
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        // A protected example.service uses 400 MiB >= 50% of 700 MiB during memory pressure.
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg("/system.slice/example.service", 5.0, 1 << 20, 400 << 20),
                cg("/user.slice/u/session.scope", 100.0, 10 << 20, 100 << 20),
            ],
            1.0,
        );
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step(&snap, &cfg, t0 + std::time::Duration::from_millis(500), 2);
        assert!(step.newly_engaged);
        let limit = step
            .protected_limits
            .iter()
            .find(|p| p.cgroup.as_str() == "/system.slice/example.service")
            .expect("example.service memory hog should get a ceiling");
        assert_eq!(limit.cpu_max, None);
        let expected = ((700u64 * 1024 * 1024) as f64 * 0.4) as u64; // 40% × MemTotal
        assert!(limit.memory_high_bytes.unwrap() >= expected);
        assert!(limit.memory_max_bytes.is_none());
    }

    #[test]
    fn normal_protected_cgroup_gets_no_ceiling() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg("/system.slice/ssh.service", 1.0, 1 << 20, 8 << 20),
                cg("/user.slice/u/session.scope", 100.0, 10 << 20, 100 << 20),
            ],
            1.0,
        );
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step(&snap, &cfg, t0 + std::time::Duration::from_millis(500), 2);
        assert!(step.newly_engaged);
        assert!(step.protected_limits.is_empty());
    }

    #[test]
    fn triggers_on_memory_headroom_and_caps_compile_session() {
        let mut cfg = loaded_survival_cfg();
        cfg.dynamic_max_offenders = false;
        let mut policy = SurvivalPolicy::new();
        let now = Instant::now();
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg(
                    "/user.slice/user-0.slice/session-1.scope",
                    190.0,
                    20 << 20,
                    150 << 20,
                ),
                cg("/system.slice/aliyun.service", 3.0, 30 << 20, 20 << 20),
                cg("/system.slice/ssh.service", 1.0, 1 << 20, 8 << 20),
                cg("/system.slice/idle.service", 0.2, 1 << 20, 10 << 20),
            ],
            1.0,
        );

        // First sample just counts.
        let step = policy.step(&snap, &cfg, now, 2);
        assert_eq!(step.state, SurvivalState::Idle);
        assert!(!step.newly_engaged);

        // Second sample triggers.
        let step = policy.step(&snap, &cfg, now + std::time::Duration::from_millis(500), 2);
        assert_eq!(step.state, SurvivalState::Active);
        assert!(step.newly_engaged);
        assert!(step.reasons.iter().any(|r| r.contains("mem_available")));
        // Protected cgroups present, compile session + scanner selected, not ssh/idle/other.
        assert!(
            step.protection
                .iter()
                .any(|p| p.cgroup.as_str() == "/system.slice/ssh.service")
        );
        let offenders: Vec<&str> = step.offenders.iter().map(|o| o.cgroup.as_str()).collect();
        assert!(offenders.contains(&"/user.slice/user-0.slice/session-1.scope"));
        assert!(offenders.contains(&"/system.slice/aliyun.service"));
        assert!(!offenders.iter().any(|p| p.contains("ssh.service")));
        assert!(!offenders.iter().any(|p| p.contains("idle.service")));
        // CPU quota is weighted by current CPU usage: session-1 (190%) gets
        // most of the 1-core allowed budget, aliyun (3%) gets the 0.1-core floor.
        let session = step
            .offenders
            .iter()
            .find(|o| o.cgroup.as_str() == "/user.slice/user-0.slice/session-1.scope")
            .unwrap();
        let aliyun = step
            .offenders
            .iter()
            .find(|o| o.cgroup.as_str() == "/system.slice/aliyun.service")
            .unwrap();
        assert!(session.cpu_quota_usec > 90_000);
        assert_eq!(aliyun.cpu_quota_usec, 10_000);
        for o in &step.offenders {
            assert_eq!(o.cpu_period_usec, 100_000);
            assert!(o.memory_high_bytes >= cfg.offender_memory_min_bytes);
            // memory.high is a growth ceiling, never below live usage.
            assert!(
                o.memory_high_bytes >= o.memory_current_bytes,
                "memory.high must not force immediate reclaim"
            );
            assert!(o.io.is_some());
        }
    }

    #[test]
    fn releases_after_low_pressure_and_cooldown() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let pressure = snapshot(
            mem(700, 40),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            50.0,
        );
        let calm = snapshot(mem(700, 400), vec![], 0.0);

        policy.step(&pressure, &cfg, t0, 2);
        let step = policy.step(
            &pressure,
            &cfg,
            t0 + std::time::Duration::from_millis(500),
            2,
        );
        assert_eq!(step.state, SurvivalState::Active);

        let mut t = t0 + std::time::Duration::from_secs(1);
        let mut released = false;
        for _ in 0..20 {
            t += std::time::Duration::from_millis(500);
            let step = policy.step(&calm, &cfg, t, 2);
            if step.released {
                released = true;
                assert_eq!(step.state, SurvivalState::Idle);
                break;
            }
        }
        assert!(
            released,
            "guard should release after calm period + cooldown"
        );
    }

    #[test]
    fn releases_even_if_memory_psi_stays_high_after_caps() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let mut pressure = snapshot(
            mem(700, 40),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            50.0,
        );
        pressure.memory_pressure = Some(psi(95.0));
        let mut recovered = snapshot(mem(700, 180), vec![], 0.0);
        recovered.memory_pressure = Some(psi(99.0)); // inflated by memory.high throttling

        policy.step(&pressure, &cfg, t0, 2);
        let step = policy.step(
            &pressure,
            &cfg,
            t0 + std::time::Duration::from_millis(500),
            2,
        );
        assert_eq!(step.state, SurvivalState::Active);

        let mut t = t0 + std::time::Duration::from_secs(1);
        let mut released = false;
        for _ in 0..30 {
            t += std::time::Duration::from_millis(500);
            let step = policy.step(&recovered, &cfg, t, 2);
            if step.released {
                released = true;
                break;
            }
        }
        assert!(
            released,
            "inflated global memory PSI must not block release"
        );
    }

    #[test]
    fn rearm_delay_prevents_immediate_reengage() {
        let cfg = SurvivalConfig {
            cooldown_secs: 1,
            release_samples: 2,
            rearm_secs: 10,
            ..SurvivalConfig::default()
        };
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let pressure = snapshot(
            mem(700, 40),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            0.0,
        );
        let calm = snapshot(mem(700, 300), vec![], 0.0);

        policy.step(&pressure, &cfg, t0, 2);
        let step = policy.step(
            &pressure,
            &cfg,
            t0 + std::time::Duration::from_millis(500),
            2,
        );
        assert_eq!(step.state, SurvivalState::Active);

        let mut t = t0 + std::time::Duration::from_secs(1);
        let mut released = false;
        for _ in 0..10 {
            t += std::time::Duration::from_millis(500);
            if policy.step(&calm, &cfg, t, 2).released {
                released = true;
                break;
            }
        }
        assert!(released);

        // Pressure returns 1s after release: still inside rearm window.
        t += std::time::Duration::from_secs(1);
        for _ in 0..4 {
            t += std::time::Duration::from_millis(500);
            let step = policy.step(&pressure, &cfg, t, 2);
            assert_eq!(
                step.state,
                SurvivalState::Idle,
                "must stay idle during rearm"
            );
        }
        // After rearm_secs it can engage again.
        t += std::time::Duration::from_secs(11);
        let mut engaged = false;
        for _ in 0..4 {
            t += std::time::Duration::from_millis(500);
            if policy.step(&pressure, &cfg, t, 2).newly_engaged {
                engaged = true;
                break;
            }
        }
        assert!(
            engaged,
            "guard should be able to re-engage after rearm_secs"
        );
    }

    #[test]
    fn hysteresis_and_staged_release_are_smooth() {
        let mut cfg = SurvivalConfig {
            cooldown_secs: 1,
            release_samples: 4,
            ..SurvivalConfig::default()
        };
        cfg.mem_available_min_bytes = 128 * 1024 * 1024;
        cfg.mem_available_min_ratio = 0.0;
        cfg.release_mem_margin_ratio = 0.02;
        cfg.protected_cgroups = vec!["/system.slice/protected.service".to_string()];

        let mut policy = SurvivalPolicy::new();
        let mut t = Instant::now();
        let pressure = snapshot(
            mem(700, 40),
            vec![
                cg(
                    "/user.slice/u/session-heavy.scope",
                    150.0,
                    10 << 20,
                    128 << 20,
                ),
                cg("/system.slice/protected.service", 190.0, 1 << 20, 16 << 20),
            ],
            0.0,
        );
        // 132 MiB is above the 128 MiB engage threshold but below the
        // 142 MiB hysteresis release threshold.
        let warm = snapshot(mem(700, 132), vec![], 0.0);
        let calm = snapshot(mem(700, 300), vec![], 0.0);

        policy.step(&pressure, &cfg, t, 2);
        t += Duration::from_secs(1);
        let step = policy.step(&pressure, &cfg, t, 2);
        assert_eq!(step.state, SurvivalState::Active);

        for _ in 0..10 {
            t += Duration::from_secs(1);
            let step = policy.step(&warm, &cfg, t, 2);
            assert_eq!(
                step.state,
                SurvivalState::Active,
                "deadband must hold limits"
            );
            assert_eq!(step.recovery_stage, 0);
            assert!(!step.released);
            assert!(!step.offenders.is_empty());
        }

        let mut seen_stage1 = false;
        let mut seen_stage2 = false;
        let mut released = false;
        for _ in 0..30 {
            t += Duration::from_secs(1);
            let step = policy.step(&calm, &cfg, t, 2);
            if step.released {
                assert_eq!(step.state, SurvivalState::Idle);
                assert!(step.protection.is_empty());
                assert!(step.protected_limits.is_empty());
                assert!(step.offenders.is_empty());
                released = true;
                break;
            }
            if step.recovery_stage == 1 {
                seen_stage1 = true;
                assert!(step.offenders.is_empty(), "offender caps released first");
                assert!(!step.protection.is_empty());
                assert!(!step.protected_limits.is_empty());
            } else if step.recovery_stage == 2 {
                seen_stage2 = true;
                assert!(step.offenders.is_empty());
                assert!(
                    step.protected_limits.is_empty(),
                    "protected limits released next"
                );
                assert!(!step.protection.is_empty());
            }
        }
        assert!(released, "guard should eventually finish staged release");
        assert!(
            seen_stage1 && seen_stage2,
            "both staged recovery steps should occur"
        );
    }

    #[test]
    fn hysteresis_absorbs_noise_around_threshold() {
        // Mirrors the 31 GiB desktop case: 10% threshold ~= 3100 MiB and the
        // 1.5% hysteresis band pushes release to ~3565 MiB. Noise oscillating
        // just above the trigger must not cause repeated release/re-engage.
        let mut cfg = SurvivalConfig {
            cooldown_secs: 0,
            release_samples: 2,
            ..SurvivalConfig::default()
        };
        cfg.mem_available_min_bytes = 1024 * 1024 * 1024;
        cfg.mem_available_min_ratio = 0.10;
        cfg.release_mem_margin_ratio = 0.015;

        let heavy = || {
            snapshot(
                mem(31_000, 3_050),
                vec![cg("/user.slice/u/heavy.scope", 150.0, 10 << 20, 1 << 30)],
                0.0,
            )
        };
        let noisy = snapshot(mem(31_000, 3_300), vec![], 0.0);
        let mut policy = SurvivalPolicy::new();
        let mut t = Instant::now();
        policy.step(&heavy(), &cfg, t, 4);
        t += Duration::from_secs(1);
        let step = policy.step(&heavy(), &cfg, t, 4);
        assert_eq!(step.state, SurvivalState::Active);

        for _ in 0..40 {
            t += Duration::from_secs(1);
            let step = policy.step(&noisy, &cfg, t, 4);
            assert_eq!(
                step.state,
                SurvivalState::Active,
                "3300 MiB is above trigger but inside the 3565 MiB hysteresis band"
            );
            assert!(!step.released);
        }
    }

    #[test]
    fn pressure_spike_aborts_staged_release() {
        let mut cfg = SurvivalConfig {
            cooldown_secs: 0,
            release_samples: 2,
            ..SurvivalConfig::default()
        };
        cfg.mem_available_min_bytes = 128 * 1024 * 1024;
        cfg.mem_available_min_ratio = 0.0;
        cfg.release_mem_margin_ratio = 0.02;

        let pressure = snapshot(
            mem(700, 40),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            0.0,
        );
        let calm = snapshot(mem(700, 300), vec![], 0.0);
        let mut policy = SurvivalPolicy::new();
        let mut t = Instant::now();
        policy.step(&pressure, &cfg, t, 2);
        t += Duration::from_secs(1);
        assert_eq!(
            policy.step(&pressure, &cfg, t, 2).state,
            SurvivalState::Active
        );
        // Advance until the guard enters recovery stage 1 (caps relaxed).
        let mut in_recovery = false;
        for _ in 0..10 {
            t += Duration::from_secs(1);
            let step = policy.step(&calm, &cfg, t, 2);
            if step.recovery_stage >= 1 {
                in_recovery = true;
                assert!(step.offenders.is_empty());
                break;
            }
        }
        assert!(in_recovery);
        // Sudden pressure spike snaps back to full limits on the very next step.
        t += Duration::from_secs(1);
        let step = policy.step(&pressure, &cfg, t, 2);
        assert_eq!(step.state, SurvivalState::Active);
        assert_eq!(step.recovery_stage, 0);
        assert!(!step.offenders.is_empty());
    }

    #[test]
    fn rapid_reengage_backs_off_calm_requirement() {
        let mut cfg = SurvivalConfig {
            cooldown_secs: 0,
            release_samples: 2,
            rearm_secs: 1,
            ..SurvivalConfig::default()
        };
        cfg.mem_available_min_bytes = 128 * 1024 * 1024;
        cfg.mem_available_min_ratio = 0.0;
        cfg.release_mem_margin_ratio = 0.0;

        let pressure = snapshot(
            mem(700, 40),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            0.0,
        );
        let calm = snapshot(mem(700, 300), vec![], 0.0);
        let mut policy = SurvivalPolicy::new();
        let mut t = Instant::now();

        policy.step(&pressure, &cfg, t, 2);
        t += Duration::from_secs(1);
        assert_eq!(
            policy.step(&pressure, &cfg, t, 2).state,
            SurvivalState::Active
        );
        let mut first_calm_ticks = 0;
        for _ in 0..20 {
            t += Duration::from_secs(1);
            first_calm_ticks += 1;
            if policy.step(&calm, &cfg, t, 2).released {
                break;
            }
        }
        assert!(policy.state() == SurvivalState::Idle);
        assert_eq!(policy.flap_count, 0);

        // Re-engage quickly (after rearm but inside the flap window).
        t += Duration::from_secs(2);
        policy.step(&pressure, &cfg, t, 2);
        t += Duration::from_secs(1);
        let step = policy.step(&pressure, &cfg, t, 2);
        assert!(step.newly_engaged);
        assert_eq!(policy.flap_count, 1);

        let mut second_calm_ticks = 0;
        for _ in 0..30 {
            t += Duration::from_secs(1);
            second_calm_ticks += 1;
            if policy.step(&calm, &cfg, t, 2).released {
                break;
            }
        }
        assert!(
            second_calm_ticks >= first_calm_ticks * 2,
            "rapid re-engage must require longer calm dwell: first={first_calm_ticks}, second={second_calm_ticks}"
        );
    }

    #[test]
    fn aggregate_app_slice_budget_tracks_usage_without_forcing_reclaim() {
        let mut cfg = loaded_survival_cfg();
        cfg.enable_aggregate_budget = true;
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let app = |name: &str, mem_mb: u64| {
            cg(
                &format!("/user.slice/user-1000.slice/user@1000.service/app.slice/{name}.scope"),
                10.0,
                2 << 20,
                mem_mb << 20,
            )
        };
        // 31 GiB host with only 2 GiB available triggers memory pressure;
        // app.slice live usage is 10 GiB.
        let mut snap = snapshot(
            mem(31_000, 2_000),
            vec![app("app-steam", 6_000), app("app-firefox", 4_000)],
            0.0,
        );
        if let Some(memory) = snap.memory.as_mut() {
            memory.swap_total_kb = 36_000 * 1024;
            memory.swap_free_kb = 8_000 * 1024;
        }
        let live = 10_000u64 << 20;
        let mut t = t0;
        policy.step(&snap, &cfg, t, 4);
        t += Duration::from_secs(1);
        let step = policy.step(&snap, &cfg, t, 4);
        assert_eq!(step.state, SurvivalState::Active);
        assert_eq!(step.budgets.len(), 1, "one aggregate budget for app.slice");
        let budget = &step.budgets[0];
        assert_eq!(
            budget.cgroup.as_str(),
            "/user.slice/user-1000.slice/user@1000.service/app.slice"
        );
        let initial = budget.memory_high_bytes.expect("aggregate memory.high");
        assert!(budget.memory_swap_max_bytes.is_some());
        // Initial ceiling is live usage plus headroom: never below live usage,
        // otherwise the kernel would synchronously reclaim every desktop app.
        assert!(initial >= live, "budget must not start below live usage");
        assert!(initial <= live + (512 << 20), "headroom should stay small");
        for o in &step.offenders {
            assert!(o.memory_high_bytes <= initial);
        }

        // While usage stays flat under pressure, the ceiling stays a growth cap
        // and is not repeatedly multiplied down below live usage.
        for _ in 0..4 {
            t += Duration::from_secs(2);
            let step = policy.step(&snap, &cfg, t, 4);
            assert_eq!(step.budgets[0].memory_high_bytes.unwrap(), initial);
        }

        // When leaf offender caps reduce app.slice usage, the ceiling follows
        // downward while remaining above live usage.
        let shrunk = snapshot(
            mem(31_000, 2_000),
            vec![app("app-steam", 4_000), app("app-firefox", 2_000)],
            0.0,
        );
        t += Duration::from_secs(2);
        let step = policy.step(&shrunk, &cfg, t, 4);
        let tracked = step.budgets[0].memory_high_bytes.unwrap();
        assert!(tracked < initial);
        assert!(tracked >= 6_000u64 << 20);
        assert!(tracked > 6_000u64 << 20, "keeps headroom above live usage");

        // If live usage grows back above the ceiling, the ceiling must not be
        // raised (otherwise growth would never be capped).
        let grown = snapshot(
            mem(31_000, 2_000),
            vec![app("app-steam", 7_000), app("app-firefox", 5_000)],
            0.0,
        );
        t += Duration::from_secs(2);
        let step = policy.step(&grown, &cfg, t, 4);
        assert!(step.budgets[0].memory_high_bytes.unwrap() <= tracked);
    }

    #[test]
    fn memory_pressure_ranks_offenders_by_memory_not_cpu() {
        let mut cfg = loaded_survival_cfg();
        cfg.max_offenders = 1;
        cfg.dynamic_max_offenders = false;
        let mut policy = SurvivalPolicy::new();
        let now = Instant::now();
        let snap = snapshot(
            mem(31_000, 2_000),
            vec![
                cg(
                    "/user.slice/u/app.slice/app-browser.scope",
                    1.0,
                    1 << 20,
                    4_000 << 20,
                ),
                cg(
                    "/user.slice/u/app.slice/app-cpu.scope",
                    95.0,
                    1 << 20,
                    1_000 << 20,
                ),
            ],
            0.0,
        );
        policy.step(&snap, &cfg, now, 4);
        let step = policy.step(&snap, &cfg, now + Duration::from_secs(1), 4);
        assert_eq!(step.offenders.len(), 1);
        assert_eq!(
            step.offenders[0].cgroup.as_str(),
            "/user.slice/u/app.slice/app-browser.scope",
            "memory-triggered ranking must prioritize the larger memory consumer"
        );
    }

    #[test]
    fn offender_set_churn_is_debounced() {
        let mut cfg = loaded_survival_cfg();
        cfg.max_offenders = 1;
        cfg.dynamic_max_offenders = false;
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let a = cg("/system.slice/a.service", 150.0, 10 << 20, 128 << 20);
        let first = snapshot(mem(700, 40), vec![a.clone()], 0.0);
        policy.step(&first, &cfg, t0, 2);
        let step = policy.step(&first, &cfg, t0 + Duration::from_secs(1), 2);
        assert_eq!(step.offenders[0].cgroup.as_str(), "/system.slice/a.service");

        // Both exist; b is heavier. Within the 5s hold window the cohort stays stable.
        let both = snapshot(
            mem(700, 40),
            vec![
                cg("/system.slice/a.service", 150.0, 10 << 20, 128 << 20),
                cg("/system.slice/b.service", 400.0, 100 << 20, 256 << 20),
            ],
            0.0,
        );
        let step = policy.step(&both, &cfg, t0 + Duration::from_secs(2), 2);
        assert_eq!(
            step.offenders[0].cgroup.as_str(),
            "/system.slice/a.service",
            "offender set should not churn inside the hold window"
        );
        // After the hold window the heavier target replaces it.
        let step = policy.step(&both, &cfg, t0 + Duration::from_secs(8), 2);
        assert_eq!(step.offenders[0].cgroup.as_str(), "/system.slice/b.service");
    }

    #[test]
    fn preferred_bulk_cgroup_is_selected_before_larger_normal_one() {
        let mut cfg = loaded_survival_cfg();
        cfg.max_offenders = 1;
        cfg.dynamic_max_offenders = false;
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let bulk = CgroupPath::new("/system.slice/bulk.service");
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg("/system.slice/bulk.service", 150.0, 10 << 20, 128 << 20),
                cg("/system.slice/normal.service", 400.0, 100 << 20, 300 << 20),
            ],
            0.0,
        );
        policy.step_with_context(&snap, &cfg, t0, 2, &[], std::slice::from_ref(&bulk));
        let step =
            policy.step_with_context(&snap, &cfg, t0 + Duration::from_secs(1), 2, &[], &[bulk]);
        assert_eq!(step.offenders.len(), 1);
        assert_eq!(
            step.offenders[0].cgroup.as_str(),
            "/system.slice/bulk.service",
            "bulk (优先限制) cgroups should be capped first among eligible candidates"
        );
    }

    #[test]
    fn protection_low_and_min_follow_working_set_and_global_budget() {
        let cfg = loaded_survival_cfg();
        let gui = CgroupPath::new("/user.slice/u/app.slice/app-gui.service");
        let ssh = CgroupPath::new("/system.slice/ssh.service");
        let snap = snapshot(
            mem(31_000, 2_000),
            vec![
                cg(gui.as_str(), 10.0, 1 << 20, 200 << 20),
                cg(ssh.as_str(), 1.0, 1 << 20, 8 << 20),
            ],
            0.0,
        );
        let specs = build_protection(&snap, &cfg, &[gui.clone(), ssh.clone()]);
        let g = specs.iter().find(|p| p.cgroup == gui).unwrap();
        let s = specs.iter().find(|p| p.cgroup == ssh).unwrap();
        assert!(
            g.memory_low_bytes >= (200u64 << 20) + (32u64 << 20),
            "memory.low must cover the full working set plus headroom"
        );
        assert_eq!(g.memory_min_bytes, 200u64 << 20);
        assert!(s.memory_low_bytes >= (8u64 << 20) + (32u64 << 20));
        assert_eq!(s.memory_min_bytes, 8u64 << 20);

        // Many protected cgroups: total hard memory.min is capped at 10% RAM.
        let total_mb = 31_000u64;
        let mut many = Vec::new();
        let mut protected = Vec::new();
        for i in 0..20 {
            let path = CgroupPath::new(format!("/user.slice/u/app-{i}.scope"));
            many.push(cg(path.as_str(), 10.0, 1 << 20, 250 << 20));
            protected.push(path);
        }
        let snap = snapshot(mem(total_mb, 2_000), many, 0.0);
        let specs = build_protection(&snap, &cfg, &protected);
        let sum_min: u64 = specs.iter().map(|p| p.memory_min_bytes).sum();
        let budget = ((total_mb * 1024 * 1024) as f64 * 0.10) as u64;
        assert!(sum_min <= budget, "sum_min={sum_min} budget={budget}");
        assert!(sum_min > 0);
        for spec in &specs {
            assert!(spec.memory_min_bytes <= spec.memory_low_bytes);
        }
    }

    #[test]
    fn active_cpu_psi_ignored_when_actual_cpu_utilization_is_low() {
        let cfg = loaded_survival_cfg();
        let cores = 20usize;
        let t0 = Instant::now();
        // Real CPU pressure first: all cores busy (sum 1900% / 2000 capacity).
        let busy = {
            let mut snap = snapshot(
                mem(31_000, 10_000),
                vec![cg("/user.slice/u/heavy.scope", 1900.0, 10 << 20, 200 << 20)],
                0.0,
            );
            snap.cpu_pressure = Some(psi(90.0));
            snap
        };
        // Same high PSI but actual CPU usage dropped to 10% of capacity: this
        // is the signature of our own offender throttling keeping PSI high.
        let throttled = {
            let mut snap = snapshot(
                mem(31_000, 10_000),
                vec![cg("/user.slice/u/heavy.scope", 200.0, 10 << 20, 200 << 20)],
                0.0,
            );
            snap.cpu_pressure = Some(psi(90.0));
            snap
        };
        let mut policy = SurvivalPolicy::new();
        policy.step(&busy, &cfg, t0, cores);
        let step = policy.step(&busy, &cfg, t0 + Duration::from_secs(1), cores);
        assert!(step.newly_engaged);
        let mut t = t0 + Duration::from_secs(1);
        // With high PSI and high real utilization it must stay Active.
        for _ in 0..5 {
            t += Duration::from_secs(1);
            let step = policy.step(&busy, &cfg, t, cores);
            assert_eq!(step.state, SurvivalState::Active);
        }
        // Utilization drops below 50% while PSI stays high: it must now calm
        // down and release instead of being stuck Active forever.
        let mut released = false;
        for _ in 0..30 {
            t += Duration::from_secs(1);
            if policy.step(&throttled, &cfg, t, cores).released {
                released = true;
                break;
            }
        }
        assert!(
            released,
            "self-throttled CPU PSI must not keep the guard Active forever"
        );
        assert_eq!(policy.state(), SurvivalState::Idle);
    }

    #[test]
    fn dynamic_offenders_ramp_up_gradually_and_keep_existing_members() {
        // CPU pressure with 12 equal heavy candidates on 2 cores: dynamic mode
        // has no core-based cap. Start with 1 offender and add one more every
        // 5s while pressure persists; never swap existing members.
        let mut cfg = loaded_survival_cfg();
        cfg.max_offenders = 3;
        cfg.dynamic_max_offenders = true;
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let cgroups: Vec<_> = (0..12)
            .map(|i| {
                cg(
                    &format!("/user.slice/u/app-{i}.scope"),
                    100.0,
                    10 << 20,
                    200 << 20,
                )
            })
            .collect();
        let mut snap = snapshot(mem(31_000, 10_000), cgroups, 0.0);
        snap.cpu_pressure = Some(psi(60.0));
        policy.step(&snap, &cfg, t0, 2);
        let t_engage = t0 + Duration::from_secs(1);
        let step = policy.step(&snap, &cfg, t_engage, 2);
        assert!(step.newly_engaged);
        assert_eq!(step.offenders.len(), 1, "ramp starts with one offender");
        let first = step.offenders[0].cgroup.clone();

        // Before the ramp interval elapses the cohort does not grow.
        let mut t = t_engage + Duration::from_secs(2);
        let step = policy.step(&snap, &cfg, t, 2);
        assert_eq!(step.offenders.len(), 1);

        let mut previous_set: BTreeSet<String> = step
            .offenders
            .iter()
            .map(|o| o.cgroup.as_str().to_string())
            .collect();
        for expected in 2..=12usize {
            t += Duration::from_secs(5);
            let step = policy.step(&snap, &cfg, t, 2);
            assert_eq!(
                step.offenders.len(),
                expected,
                "one offender should be added per ramp interval"
            );
            let set: BTreeSet<String> = step
                .offenders
                .iter()
                .map(|o| o.cgroup.as_str().to_string())
                .collect();
            assert!(
                previous_set.is_subset(&set),
                "existing offenders must stay in the cohort"
            );
            assert!(step.offenders.iter().any(|o| o.cgroup == first));
            previous_set = set;
        }
        // Once all qualified candidates are included the cohort stays stable.
        t += Duration::from_secs(10);
        let step = policy.step(&snap, &cfg, t, 2);
        assert_eq!(step.offenders.len(), 12);
        let capped_set: BTreeSet<String> = step
            .offenders
            .iter()
            .map(|o| o.cgroup.as_str().to_string())
            .collect();
        assert_eq!(capped_set, previous_set);

        // Fixed mode still selects max_offenders immediately.
        cfg.dynamic_max_offenders = false;
        cfg.max_offenders = 2;
        let mut policy = SurvivalPolicy::new();
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step(&snap, &cfg, t0 + Duration::from_secs(1), 2);
        assert_eq!(step.offenders.len(), 2);

        // Memory pressure where one app dominates: ramp starts from that app
        // and adds the second non-protected app after 5s instead of dropping it.
        cfg.dynamic_max_offenders = true;
        cfg.max_offenders = 3;
        let mut policy = SurvivalPolicy::new();
        let mem_snap = snapshot(
            mem(31_000, 2_000),
            vec![
                cg("/user.slice/u/big.scope", 30.0, 10 << 20, 9_000 << 20),
                cg("/user.slice/u/small.scope", 30.0, 10 << 20, 1_600 << 20),
            ],
            0.0,
        );
        policy.step(&mem_snap, &cfg, t0, 16);
        let t_eng = t0 + Duration::from_secs(1);
        let step = policy.step(&mem_snap, &cfg, t_eng, 16);
        assert_eq!(step.offenders.len(), 1);
        assert_eq!(step.offenders[0].cgroup.as_str(), "/user.slice/u/big.scope");
        let step = policy.step(&mem_snap, &cfg, t_eng + Duration::from_secs(5), 16);
        assert_eq!(step.offenders.len(), 2);
        assert!(
            step.offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/user.slice/u/big.scope")
        );
        assert!(
            step.offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/user.slice/u/small.scope")
        );
    }

    #[test]
    fn severe_pressure_adds_all_qualified_offenders_immediately() {
        let mut cfg = loaded_survival_cfg();
        cfg.max_offenders = 3;
        cfg.dynamic_max_offenders = true;
        let t0 = Instant::now();
        let cgroups: Vec<_> = (0..10)
            .map(|i| {
                cg(
                    &format!("/user.slice/u/app-{i}.scope"),
                    100.0,
                    10 << 20,
                    200 << 20,
                )
            })
            .collect();
        // Severe CPU PSI (>= 80%) at engagement: all qualified candidates are
        // capped immediately, regardless of max_offenders or core count.
        let mut severe = snapshot(mem(31_000, 10_000), cgroups.clone(), 0.0);
        severe.cpu_pressure = Some(psi(85.0));
        let mut policy = SurvivalPolicy::new();
        policy.step(&severe, &cfg, t0, 2);
        let step = policy.step(&severe, &cfg, t0 + Duration::from_secs(1), 2);
        assert!(step.newly_engaged);
        assert_eq!(step.offenders.len(), 10);

        // Mild pressure starts with one; when PSI jumps to severe mid-episode,
        // every remaining qualified candidate is added in the next tick.
        let mut mild = snapshot(mem(31_000, 10_000), cgroups, 0.0);
        mild.cpu_pressure = Some(psi(60.0));
        let mut policy = SurvivalPolicy::new();
        policy.step(&mild, &cfg, t0, 2);
        let t_eng = t0 + Duration::from_secs(1);
        let step = policy.step(&mild, &cfg, t_eng, 2);
        assert_eq!(step.offenders.len(), 1);
        let step = policy.step(&severe, &cfg, t_eng + Duration::from_secs(2), 2);
        assert_eq!(
            step.offenders.len(),
            10,
            "severe spike must add all remaining qualified candidates immediately"
        );
    }

    #[test]
    fn cpu_pressure_alone_can_trigger() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let now = Instant::now();
        let mut snap = snapshot(
            mem(700, 500),
            vec![cg(
                "/user.slice/u/session-heavy.scope",
                150.0,
                10 << 20,
                128 << 20,
            )],
            0.0,
        );
        snap.cpu_pressure = Some(psi(80.0));
        policy.step(&snap, &cfg, now, 2);
        let step = policy.step(&snap, &cfg, now + std::time::Duration::from_millis(500), 2);
        assert!(step.newly_engaged);
        assert!(step.reasons.iter().any(|r| r.contains("psi_cpu")));
    }

    #[test]
    fn no_trigger_when_idle() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let now = Instant::now();
        let calm = snapshot(mem(700, 400), vec![], 0.0);
        for i in 0..10 {
            let step = policy.step(
                &calm,
                &cfg,
                now + std::time::Duration::from_millis(i * 500),
                2,
            );
            assert_eq!(step.state, SurvivalState::Idle);
        }
    }

    #[test]
    fn controller_ancestors_cover_root_to_parent() {
        assert_eq!(
            controller_ancestors("/user.slice/user-0.slice/session-1.scope"),
            vec![
                "/".to_string(),
                "/user.slice".to_string(),
                "/user.slice/user-0.slice".to_string(),
            ]
        );
        assert_eq!(
            controller_ancestors("/system.slice/ssh.service"),
            vec!["/".to_string(), "/system.slice".to_string()]
        );
        assert_eq!(controller_ancestors("/foo"), vec!["/".to_string()]);
    }

    #[test]
    fn cap_helpers_keep_stricter_values() {
        assert_eq!(
            cap_cpu_max("max 100000", 100_000, 100_000),
            Some("100000 100000".to_string())
        );
        assert_eq!(cap_cpu_max("50000 100000", 100_000, 100_000), None);
        assert_eq!(
            cap_cpu_max("200000 100000", 100_000, 100_000),
            Some("100000 100000".to_string())
        );
        assert_eq!(cap_memory_value("max", 1000), Some("1000".to_string()));
        assert_eq!(cap_memory_value("500", 1000), None);
        assert_eq!(cap_memory_value("2000", 1000), Some("1000".to_string()));
    }

    #[test]
    fn build_io_max_preserves_other_devices() {
        let devs = vec![
            DeviceRef {
                id: "254:0".parse().unwrap(),
                name: Some("vda".to_string()),
                mountpoints: vec!["/".to_string()],
                rotational: Some(true),
            },
            DeviceRef {
                id: "8:1".parse().unwrap(),
                name: None,
                mountpoints: vec![],
                rotational: None,
            },
        ];
        let io = IoLimitSpec {
            read_bps: 100,
            write_bps: 200,
            read_iops: 300,
            write_iops: 400,
        };
        let original = "8:1 rbps=1 wbps=2 riops=3 wiops=4\n";
        let built = build_io_max(original, &devs, &io);
        assert!(built.contains("254:0 rbps=100 wbps=200 riops=300 wiops=400"));
        // Existing stricter limits on 8:1 must be preserved, not loosened.
        assert!(built.contains("8:1 rbps=1 wbps=2 riops=3 wiops=4"));
        assert_eq!(build_io_max("", &[], &io), "");
    }

    #[test]
    fn io_max_restore_resets_devices_missing_from_partial_original() {
        let entry = JournalEntry {
            cgroup: "/system.slice/job.service".to_string(),
            file: "io.max".to_string(),
            original: "8:1 rbps=1 wbps=2 riops=3 wiops=4\n".to_string(),
            current: "8:1 rbps=1 wbps=2 riops=3 wiops=4\n254:0 rbps=50 wbps=20 riops=2 wiops=1"
                .to_string(),
            devices: vec!["254:0".to_string(), "8:1".to_string()],
        };
        let restored = build_io_restore(&entry);
        assert!(
            restored.contains("254:0 rbps=max wbps=max riops=max wiops=max"),
            "restore must reset added device: {restored}"
        );
        assert!(
            restored.contains("8:1 rbps=1 wbps=2 riops=3 wiops=4"),
            "restore must keep original device line: {restored}"
        );
        assert_eq!(
            restored.matches("254:0").count(),
            1,
            "original device 8:1 must not be needlessly reset: {restored}"
        );
    }

    #[test]
    fn extra_protected_cgroups_are_not_offenders() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let snap = snapshot(
            mem(700, 40),
            vec![
                cg("/user.slice/u/kwin.scope", 180.0, 1 << 20, 100 << 20),
                cg("/user.slice/u/compile.scope", 100.0, 10 << 20, 100 << 20),
            ],
            1.0,
        );
        let protected = [CgroupPath::new("/user.slice/u/kwin.scope")];
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step_with_protected(
            &snap,
            &cfg,
            t0 + std::time::Duration::from_millis(500),
            2,
            &protected,
        );
        assert!(step.newly_engaged);
        assert!(
            step.protection
                .iter()
                .any(|p| p.cgroup.as_str() == "/user.slice/u/kwin.scope")
        );
        let offenders: Vec<&str> = step.offenders.iter().map(|o| o.cgroup.as_str()).collect();
        assert!(offenders.contains(&"/user.slice/u/compile.scope"));
        assert!(
            !offenders.contains(&"/user.slice/u/kwin.scope"),
            "classifier-protected cgroup must not be an offender: {offenders:?}"
        );
    }

    #[test]
    fn active_state_refreshes_offenders_when_workload_changes() {
        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        let first = snapshot(
            mem(700, 40),
            vec![cg("/user.slice/u/first.scope", 150.0, 10 << 20, 128 << 20)],
            1.0,
        );
        policy.step(&first, &cfg, t0, 2);
        let step = policy.step(&first, &cfg, t0 + std::time::Duration::from_millis(500), 2);
        assert!(step.newly_engaged);
        assert_eq!(
            step.offenders[0].cgroup.as_str(),
            "/user.slice/u/first.scope"
        );

        let second = snapshot(
            mem(700, 40),
            vec![cg("/user.slice/u/second.scope", 150.0, 10 << 20, 128 << 20)],
            1.0,
        );
        let step = policy.step(&second, &cfg, t0 + std::time::Duration::from_secs(1), 2);
        assert_eq!(step.state, SurvivalState::Active);
        assert!(
            step.offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/user.slice/u/second.scope"),
            "new offender should be selected while active"
        );
        assert!(
            !step
                .offenders
                .iter()
                .any(|o| o.cgroup.as_str() == "/user.slice/u/first.scope"),
            "idle old offender should no longer be in the desired set"
        );
    }

    #[test]
    fn offender_carries_process_names_and_count_from_snapshot() {
        use crate::core::model::ProcessSample;

        let mut snap = snapshot(
            mem(700, 40),
            vec![cg("/user.slice/u/encode.scope", 150.0, 10 << 20, 128 << 20)],
            1.0,
        );
        let group = CgroupPath::new("/user.slice/u/encode.scope");
        let proc_sample = |pid: u32, comm: &str| ProcessSample {
            key: ProcessKey { pid, starttime: 1 },
            comm: comm.to_string(),
            state: "R".to_string(),
            uid: 1000,
            cgroup: group.clone(),
            read_bps: 0,
            write_bps: 0,
            read_bytes_total: 0,
            write_bytes_total: 0,
            exe: None,
            cmdline: Vec::new(),
            is_kernel_thread: false,
        };
        snap.processes = vec![
            proc_sample(10, "ffmpeg"),
            proc_sample(11, "ffmpeg"),
            proc_sample(12, "sh"),
        ];
        let (names, count) = cgroup_process_info(&snap, &snap.cgroups[0]);
        assert_eq!(names, vec!["ffmpeg".to_string(), "sh".to_string()]);
        assert_eq!(count, 3);

        let cfg = loaded_survival_cfg();
        let mut policy = SurvivalPolicy::new();
        let t0 = Instant::now();
        policy.step(&snap, &cfg, t0, 2);
        let step = policy.step(&snap, &cfg, t0 + std::time::Duration::from_millis(500), 2);
        let offender = step
            .offenders
            .iter()
            .find(|o| o.cgroup == group)
            .expect("encode.scope should be an offender");
        assert_eq!(offender.process_names[0], "ffmpeg");
        assert_eq!(offender.process_count, 3);
    }

    #[test]
    fn fast_pressure_detection_matches_reason_logic() {
        let cfg = SurvivalConfig::default();
        let low_mem = mem(700, 40);
        assert!(pressure_detected(Some(&low_mem), None, None, &cfg));
        let ok_mem = mem(700, 400);
        assert!(!pressure_detected(Some(&ok_mem), None, None, &cfg));
        let high_cpu = psi(95.0);
        assert!(pressure_detected(
            Some(&ok_mem),
            None,
            Some(&high_cpu),
            &cfg
        ));
        let low_cpu = psi(0.0);
        assert!(!pressure_detected(
            Some(&ok_mem),
            None,
            Some(&low_cpu),
            &cfg
        ));
        // Memory PSI is only a fallback when /proc/meminfo is unavailable.
        let high_mem_psi = psi(95.0);
        assert!(!pressure_detected(
            Some(&ok_mem),
            Some(&high_mem_psi),
            None,
            &cfg
        ));
        assert!(pressure_detected(None, Some(&high_mem_psi), None, &cfg));
    }

    #[test]
    fn default_config_enables_survival_guard() {
        let cfg = Config::default();
        assert!(cfg.survival.enabled);
        assert_eq!(cfg.tick_interval(), std::time::Duration::from_millis(1000));
    }
}
