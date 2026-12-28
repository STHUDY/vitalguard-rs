//! 守护进程主循环：定时采集、分类、保活状态机、cgroup 执行/回滚、信号优雅退出。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tracing::{debug, info, warn};

use crate::collector::Collector;
use crate::config::Config;
use crate::core::classifier::Classifier;
use crate::core::model::{Classification, DeviceRef, ProcessKind, Snapshot, format_rate};
use crate::guard::survival::{
    IoLimitSpec, OffenderSpec, ProtectedLimitSpec, ProtectionSpec, SurvivalActuator,
    SurvivalPolicy, SurvivalState, SurvivalStep, online_cores, pressure_detected,
};
use crate::gui_config;
use crate::ipc::{ControlRequestKind, IpcServer, IpcState};
use crate::notify::{notify_engage, notify_release};
use crate::telemetry::{
    AppliedLimitStatus, CpuMaxStatus, DaemonStatus, DeviceStatus, HISTORY_SAMPLE_INTERVAL,
    HistoryRecord, IoLimitStatus, OffenderStatus, ProcessInfoStatus, ProtectedLimitStatus,
    ProtectionStatus, RuntimeStatus, STATUS_SCHEMA_VERSION, SurvivalSettingsStatus, SurvivalStatus,
    SystemStatus, now_unix_ms,
};

/// High-frequency global pressure probe interval used while survival guard is enabled.
const FAST_PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// Full snapshot refresh interval while idle (also keeps GUI/history reasonably fresh).
const IDLE_FULL_SCAN_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum interval between fast-probe error warnings.
const PROBE_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
/// daemon 子命令的运行选项。
pub struct DaemonOptions {
    pub dry_run: bool,
    pub once: bool,
    pub foreground: bool,
    pub config_files: Vec<PathBuf>,
    /// Original `-c` inputs (files or directories) used when reloading config.
    pub config_inputs: Vec<PathBuf>,
}

/// Daemon loop.
///
/// * `--dry-run`: read-only sampling plus survival-guard decisions (no cgroup writes).
/// * real mode: requires `survival.enabled = true` and root; applies survival
///   guard protections/caps with write-ahead journal and restores on exit.
///   The I/O QoS actuator (io.max priority preemption) still lands in M1/M2.
pub fn run_daemon(cfg: &Config, opts: &DaemonOptions) -> anyhow::Result<()> {
    let mut cfg = cfg.clone();
    if !opts.dry_run {
        if !cfg.survival.enabled {
            bail!(
                "real I/O-QoS mode is not implemented yet; enable [survival] for the keepalive guard or use --dry-run"
            );
        }
        let has_rule_protection = cfg
            .priority
            .rules
            .iter()
            .any(|rule| rule.class == cfg.priority.protect_class);
        if cfg.survival.protected_cgroups.is_empty()
            && cfg.protection.critical_processes.is_empty()
            && cfg.protection.protected_cgroups.is_empty()
            && !has_rule_protection
        {
            bail!(
                "no protected processes or cgroups configured; pass -c <config file or directory> or create /etc/vitalguard-rs/config.toml before running in real mode"
            );
        }
        let euid = unsafe { libc::geteuid() };
        if euid != 0 {
            bail!("survival guard requires root (euid={euid}) for cgroupfs writes");
        }
        if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            bail!(
                "cgroup v2 is required for survival guard (/sys/fs/cgroup/cgroup.controllers missing)"
            );
        }
    }
    if !Path::new("/proc/pressure/io").exists() {
        bail!("PSI I/O pressure file /proc/pressure/io not found; kernel lacks PSI support");
    }
    if !opts.foreground {
        debug!("M0 daemon only supports foreground operation; continuing as foreground");
    }

    let gui_config_path = cfg.general.gui_config_path.clone();
    let mut config_inputs = if opts.config_inputs.is_empty() {
        opts.config_files.clone()
    } else {
        opts.config_inputs.clone()
    };
    if gui_config_path.exists() && !config_input_covers(&config_inputs, &gui_config_path) {
        let mut inputs = config_inputs.clone();
        inputs.push(gui_config_path.clone());
        match Config::load_files(&inputs) {
            Ok(loaded) => {
                cfg = loaded;
                config_inputs = inputs;
            }
            Err(e) => {
                warn!(error = %e, path = %gui_config_path.display(), "failed to load existing GUI config file")
            }
        }
    }
    let mut config_files =
        Config::expand_paths(&config_inputs).unwrap_or_else(|_| opts.config_files.clone());
    let mut managed_processes = gui_config::load_managed_processes(&gui_config_path);
    let mut managed_throttle_processes =
        gui_config::load_managed_throttle_processes(&gui_config_path);

    let interval = cfg.tick_interval();
    let mut collector = Collector::new(interval, cfg.monitor.devices.clone());
    let mut classifier = Classifier::from_config(&cfg);
    let own_pid = Some(std::process::id());
    let own_cgroup = own_cgroup_path();
    let cores = online_cores();

    let mut survival_policy = SurvivalPolicy::new();
    let mut survival_actuator = if opts.dry_run {
        None
    } else {
        let mut actuator = SurvivalActuator::new(&cfg.general.state_dir);
        actuator
            .recover()
            .with_context(|| {
                format!(
                    "failed to recover survival journal {}; refusing to apply cgroup changes (inspect the journal and its .corrupt backup, restore or clear pending limits first)",
                    actuator.journal_path().display()
                )
            })?;
        Some(actuator)
    };

    let started_at_unix_ms = now_unix_ms();
    let ipc_state = IpcState::new();
    ipc_state.set_config_roots(gui_config::config_roots(&config_inputs, &gui_config_path));
    ipc_state.set_gui_config_path(gui_config_path.clone());
    let mut ipc_server = if opts.dry_run {
        None
    } else {
        ipc_state.push_history(HistoryRecord::event(
            "daemon_started",
            "idle",
            Vec::new(),
            Vec::new(),
            None,
        ));
        let server =
            IpcServer::start(&cfg.general.socket, ipc_state.clone()).with_context(|| {
                format!(
                    "failed to start read-only IPC socket {}",
                    cfg.general.socket.display()
                )
            })?;
        Some(server)
    };

    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, Arc::clone(&stop))
            .with_context(|| format!("failed to register signal handler for signal {sig}"))?;
    }

    info!(
        interval_ms = interval.as_millis() as u64,
        devices = ?cfg.monitor.devices,
        dry_run = opts.dry_run,
        survival_enabled = cfg.survival.enabled,
        "vitalguard-rs daemon starting"
    );

    let full_interval = interval;
    let fast_interval = FAST_PROBE_INTERVAL.min(full_interval);
    let adaptive = cfg.survival.enabled;
    let mut next_fast = Instant::now();
    let mut next_full_due = Instant::now();
    let mut last_full_scan: Option<Instant> = None;
    let mut idle_pressure_active = false;
    let mut last_probe_error_log: Option<Instant> = None;
    let mut last_active_targets: Option<Vec<String>> = None;
    let mut last_history_sample: Option<Instant> = None;
    'outer: loop {
        let tick_start = Instant::now();
        for request in ipc_state.take_control_requests() {
            let reply = apply_control_request(
                &mut cfg,
                &mut classifier,
                &mut config_inputs,
                &gui_config_path,
                &mut managed_processes,
                &mut managed_throttle_processes,
                request.kind,
            );
            config_files = Config::expand_paths(&config_inputs).unwrap_or_default();
            ipc_state.set_config_roots(gui_config::config_roots(&config_inputs, &gui_config_path));
            let _ = request.reply.send(reply);
        }

        let mut need_full = false;
        if opts.once || last_full_scan.is_none() {
            need_full = true;
        } else if !adaptive || survival_policy.state() == SurvivalState::Active {
            need_full = tick_start >= next_full_due;
        } else if tick_start >= next_full_due {
            need_full = true;
        } else {
            // Idle fast path: only probe global PSI/meminfo; scan /proc and
            // cgroupfs only when a new pressure episode starts.
            match collector.probe_system() {
                Ok(probe) => {
                    let pressure = pressure_detected(
                        probe.memory.as_ref(),
                        probe.memory_pressure.as_ref(),
                        probe.cpu_pressure.as_ref(),
                        &cfg.survival,
                    );
                    if !pressure {
                        survival_policy.clear_pending_trigger();
                        if idle_pressure_active {
                            idle_pressure_active = false;
                            if let Some(last_full) = last_full_scan {
                                let idle_due = last_full + IDLE_FULL_SCAN_INTERVAL;
                                if next_full_due < idle_due {
                                    next_full_due = idle_due;
                                }
                            }
                        }
                    } else if !idle_pressure_active {
                        idle_pressure_active = true;
                        need_full = true;
                    }
                    if !opts.dry_run {
                        ipc_state.refresh_system_status(&probe, now_unix_ms());
                    }
                }
                Err(e) => {
                    let now = Instant::now();
                    if last_probe_error_log
                        .map(|last| now.saturating_duration_since(last) >= PROBE_ERROR_LOG_INTERVAL)
                        .unwrap_or(true)
                    {
                        last_probe_error_log = Some(now);
                        warn!(error = %e, "fast system probe failed; continuing without full scan");
                    }
                }
            }
        }
        if adaptive
            && !need_full
            && survival_policy.state() == SurvivalState::Active
            && (!opts.dry_run || survival_policy.is_recovering())
        {
            match collector.probe_system() {
                Ok(probe) => {
                    // Keep GUI PSI/memory readings fresh between Active full scans.
                    if !opts.dry_run {
                        ipc_state.refresh_system_status(&probe, now_unix_ms());
                    }
                    // Low-latency abort of a staged release: if pressure returns
                    // while limits are partially relaxed, run a full scan now so
                    // the policy snaps back to full protection immediately.
                    if survival_policy.is_recovering()
                        && pressure_detected(
                            probe.memory.as_ref(),
                            probe.memory_pressure.as_ref(),
                            probe.cpu_pressure.as_ref(),
                            &cfg.survival,
                        )
                    {
                        need_full = true;
                    }
                }
                Err(e) => {
                    let now = Instant::now();
                    if last_probe_error_log
                        .map(|last| now.saturating_duration_since(last) >= PROBE_ERROR_LOG_INTERVAL)
                        .unwrap_or(true)
                    {
                        last_probe_error_log = Some(now);
                        warn!(error = %e, "fast system probe failed while active");
                    }
                }
            }
        }

        let mut pressure_after = false;
        if need_full {
            match collector.collect(tick_start) {
                Ok(snapshot) => {
                    let mut classification = classifier.classify(&snapshot, own_pid);
                    // Never let the survival guard limit its own daemon cgroup:
                    // auto-protect it so it stays responsive enough to apply
                    // limits and restore them on release.
                    if let Some(cg) = &own_cgroup
                        && !classification.protected_cgroups.contains(cg)
                    {
                        classification.protected_cgroups.push(cg.clone());
                    }
                    if !opts.dry_run {
                        ipc_state.update_processes(build_process_infos(&snapshot, &classification));
                    }
                    log_tick(
                        &snapshot,
                        &classification,
                        opts.dry_run,
                        survival_policy.state(),
                    );

                    if cfg.survival.enabled {
                        let bulk_cgroups: Vec<crate::core::model::CgroupPath> = classification
                            .cgroups
                            .iter()
                            .filter(|c| c.effective_class == "bulk" && !c.protected)
                            .map(|c| c.cgroup.clone())
                            .collect();
                        let step = survival_policy.step_with_context(
                            &snapshot,
                            &cfg.survival,
                            tick_start,
                            cores,
                            &classification.protected_cgroups,
                            &bulk_cgroups,
                        );
                        pressure_after = !step.reasons.is_empty();
                        handle_survival_step(
                            &step,
                            &mut survival_actuator,
                            opts.dry_run,
                            &snapshot.devices,
                        );

                        if !opts.dry_run {
                            let now_unix = now_unix_ms();
                            let mut offender_paths: Vec<String> = step
                                .offenders
                                .iter()
                                .map(|o| o.cgroup.as_str().to_string())
                                .collect();
                            // Compare target sets order-insensitively so score
                            // ties/swaps do not emit spurious targets_changed.
                            offender_paths.sort();
                            offender_paths.dedup();
                            if step.newly_engaged {
                                ipc_state.push_history(HistoryRecord::event(
                                    "engaged",
                                    step.state.to_string(),
                                    step.reasons.clone(),
                                    offender_paths.clone(),
                                    None,
                                ));
                                notify_engage(&step, classification.protected_cgroups.len());
                            } else if step.state == SurvivalState::Active
                                && !step.released
                                && step.recovery_stage == 0
                                && last_active_targets
                                    .as_ref()
                                    .is_some_and(|previous| previous != &offender_paths)
                            {
                                ipc_state.push_history(HistoryRecord::event(
                                    "targets_changed",
                                    step.state.to_string(),
                                    step.reasons.clone(),
                                    offender_paths.clone(),
                                    None,
                                ));
                            }
                            if step.released {
                                ipc_state.push_history(HistoryRecord::event(
                                    "released",
                                    step.state.to_string(),
                                    Vec::new(),
                                    Vec::new(),
                                    None,
                                ));
                                notify_release();
                            }
                            last_active_targets = if step.state == SurvivalState::Active
                                && step.recovery_stage == 0
                            {
                                Some(offender_paths)
                            } else {
                                None
                            };

                            let status = build_runtime_status(
                                &snapshot,
                                &classification,
                                &cfg,
                                &survival_policy,
                                &step,
                                survival_actuator.as_ref(),
                                opts,
                                started_at_unix_ms,
                                tick_start,
                                now_unix,
                                &cfg.general.socket,
                                &config_files,
                                &managed_processes,
                                &managed_throttle_processes,
                            );
                            let sample_due = last_history_sample
                                .map(|last| {
                                    tick_start.saturating_duration_since(last)
                                        >= HISTORY_SAMPLE_INTERVAL
                                })
                                .unwrap_or(true);
                            if sample_due {
                                last_history_sample = Some(tick_start);
                                ipc_state.push_history(HistoryRecord::Sample {
                                    ts: now_unix,
                                    state: status.survival.state.clone(),
                                    cpu_psi_some_avg10: status.system.cpu_psi_some_avg10,
                                    memory_psi_some_avg10: status.system.memory_psi_some_avg10,
                                    io_psi_some_avg10: status.system.io_psi_some_avg10,
                                    mem_available_kb: status.system.mem_available_kb,
                                    mem_total_kb: status.system.mem_total_kb,
                                    protected_cgroups: status.protected_cgroups.len(),
                                    offenders: status.offenders.len(),
                                    applied_limits: status.applied_limits.len(),
                                });
                            }
                            ipc_state.update_status(status);
                        }
                    }

                    last_full_scan = Some(tick_start);
                    if adaptive {
                        if survival_policy.state() == SurvivalState::Active {
                            next_full_due = tick_start + full_interval;
                        } else if cfg.survival.enabled {
                            if pressure_after {
                                // Finish consecutive trigger samples quickly, but
                                // back off when pressure has no selectable offender.
                                next_full_due = tick_start
                                    + if survival_policy.high_count() > 0 {
                                        fast_interval
                                    } else {
                                        full_interval
                                    };
                                idle_pressure_active = true;
                            } else {
                                next_full_due = tick_start + IDLE_FULL_SCAN_INTERVAL;
                                idle_pressure_active = false;
                            }
                        } else {
                            next_full_due = tick_start + full_interval;
                        }
                    } else {
                        next_full_due = tick_start + full_interval;
                    }
                }
                Err(e) => {
                    if opts.once {
                        return Err(e).with_context(|| "failed to collect system snapshot");
                    }
                    // Keep existing cgroup protections in place while collection
                    // is failing and retry on the next tick.
                    warn!(error = %e, "failed to collect system snapshot; keeping current limits and retrying");
                    last_full_scan = Some(tick_start);
                    next_full_due = tick_start + full_interval;
                }
            }

            if opts.once {
                break;
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        let after_tick = Instant::now();
        let wake_at = if adaptive {
            next_fast += fast_interval;
            if next_fast <= after_tick {
                next_fast = after_tick + fast_interval;
            }
            next_fast
        } else {
            if next_full_due <= after_tick {
                next_full_due = after_tick + full_interval;
            }
            next_full_due
        };

        loop {
            if stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            let now = Instant::now();
            if now >= wake_at {
                break;
            }
            let sleep_for = wake_at
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            thread::sleep(sleep_for);
        }
    }
    if let Some(actuator) = survival_actuator.as_mut() {
        actuator.restore_all();
    }
    if !opts.dry_run {
        ipc_state.push_history(HistoryRecord::event(
            "daemon_stopped",
            "idle",
            Vec::new(),
            Vec::new(),
            None,
        ));
    }
    if let Some(server) = ipc_server.take() {
        drop(server);
    }
    info!("vitalguard-rs daemon stopped");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_runtime_status(
    snapshot: &Snapshot,
    classification: &Classification,
    cfg: &Config,
    policy: &SurvivalPolicy,
    step: &SurvivalStep,
    actuator: Option<&SurvivalActuator>,
    opts: &DaemonOptions,
    started_at_unix_ms: u64,
    now_instant: Instant,
    now_unix_ms: u64,
    socket_path: &Path,
    config_files: &[PathBuf],
    managed_processes: &[String],
    managed_throttle_processes: &[String],
) -> RuntimeStatus {
    let mem = snapshot.memory;
    let system = SystemStatus {
        mem_total_kb: mem.map(|m| m.total_kb).unwrap_or(0),
        mem_available_kb: mem.map(|m| m.available_kb).unwrap_or(0),
        mem_free_kb: mem.map(|m| m.free_kb).unwrap_or(0),
        dirty_kb: mem.map(|m| m.dirty_kb).unwrap_or(0),
        writeback_kb: mem.map(|m| m.writeback_kb).unwrap_or(0),
        swap_total_kb: mem.map(|m| m.swap_total_kb).unwrap_or(0),
        swap_free_kb: mem.map(|m| m.swap_free_kb).unwrap_or(0),
        io_psi_some_avg10: snapshot.psi.some.avg10,
        io_psi_full_avg10: snapshot.psi.full.avg10,
        cpu_psi_some_avg10: snapshot.cpu_pressure.map(|p| p.some.avg10),
        cpu_psi_full_avg10: snapshot.cpu_pressure.map(|p| p.full.avg10),
        memory_psi_some_avg10: snapshot.memory_pressure.map(|p| p.some.avg10),
        memory_psi_full_avg10: snapshot.memory_pressure.map(|p| p.full.avg10),
        devices: snapshot
            .devices
            .iter()
            .map(|d| DeviceStatus {
                id: d.id.to_string(),
                name: d.name.clone(),
                mountpoints: d.mountpoints.clone(),
                rotational: d.rotational,
            })
            .collect(),
    };

    let active_since_unix_ms = policy.active_since().map(|t| {
        now_unix_ms.saturating_sub(now_instant.saturating_duration_since(t).as_millis() as u64)
    });
    let rearm_remaining_secs = policy
        .last_release()
        .map(|t| {
            cfg.survival
                .rearm_secs
                .saturating_sub(now_instant.saturating_duration_since(t).as_secs())
        })
        .unwrap_or(0);

    let protection = step
        .protection
        .iter()
        .map(protection_status)
        .collect::<Vec<_>>();
    let protected_limits = step
        .protected_limits
        .iter()
        .map(protected_limit_status)
        .collect::<Vec<_>>();
    let offenders = step
        .offenders
        .iter()
        .map(offender_status)
        .collect::<Vec<_>>();
    let applied_limits = actuator
        .map(|a| {
            a.applied_limits()
                .into_iter()
                .map(|l| AppliedLimitStatus {
                    cgroup: l.cgroup,
                    file: l.file,
                    current: l.current,
                    original: l.original,
                })
                .collect()
        })
        .unwrap_or_default();

    RuntimeStatus {
        schema_version: STATUS_SCHEMA_VERSION,
        updated_at_unix_ms: now_unix_ms,
        daemon: DaemonStatus {
            pid: std::process::id(),
            started_at_unix_ms,
            dry_run: opts.dry_run,
            interval_ms: writer_interval_ms(cfg),
            socket: socket_path.display().to_string(),
            gui_config_path: cfg.general.gui_config_path.display().to_string(),
            config_files: config_files
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
        },
        system,
        survival: SurvivalStatus {
            state: policy.state().to_string(),
            reasons: step.reasons.clone(),
            active_since_unix_ms,
            rearm_remaining_secs,
            enabled: cfg.survival.enabled,
        },
        protected_cgroups: classification
            .protected_cgroups
            .iter()
            .map(|c| c.as_str().to_string())
            .collect(),
        protection,
        protected_limits,
        offenders,
        applied_limits,
        configured_processes: cfg.protection.critical_processes.clone(),
        managed_processes: managed_processes.to_vec(),
        managed_throttle_processes: managed_throttle_processes.to_vec(),
        survival_settings: SurvivalSettingsStatus {
            sample_ms: cfg.survival.sample_ms,
            mem_available_min_ratio: cfg.survival.mem_available_min_ratio,
            mem_available_min_bytes: cfg.survival.mem_available_min_bytes,
            cpu_pressure_high: cfg.survival.cpu_pressure_high,
            trigger_samples: cfg.survival.trigger_samples,
            release_samples: cfg.survival.release_samples,
            cooldown_secs: cfg.survival.cooldown_secs,
            rearm_secs: cfg.survival.rearm_secs,
            release_mem_margin_ratio: cfg.survival.release_mem_margin_ratio,
            release_pressure_ratio: cfg.survival.release_pressure_ratio,
            max_offenders: cfg.survival.max_offenders,
            dynamic_max_offenders: cfg.survival.dynamic_max_offenders,
            reserve_cpus: cfg.survival.reserve_cpus,
            apply_io_limits: cfg.survival.apply_io_limits,
            offender_io_read_bps: cfg.survival.offender_io_read_bps,
            offender_io_write_bps: cfg.survival.offender_io_write_bps,
            offender_io_read_iops: cfg.survival.offender_io_read_iops,
            offender_io_write_iops: cfg.survival.offender_io_write_iops,
            enable_memory_max: cfg.survival.enable_memory_max,
            memory_trigger_ratio: cfg.survival.memory_trigger_ratio,
            enable_aggregate_budget: cfg.survival.enable_aggregate_budget,
            aggregate_swap_cap_ratio: cfg.survival.aggregate_swap_cap_ratio,
        },
    }
}

fn apply_control_request(
    cfg: &mut Config,
    classifier: &mut Classifier,
    config_inputs: &mut Vec<PathBuf>,
    gui_path: &Path,
    managed_processes: &mut Vec<String>,
    managed_throttle_processes: &mut Vec<String>,
    kind: ControlRequestKind,
) -> Result<String, String> {
    match kind {
        ControlRequestKind::Protection {
            processes,
            throttle_processes,
            survival,
        } => {
            let has_processes = processes.is_some();
            let has_survival = survival.is_some();
            let has_throttle = throttle_processes.is_some();
            let previous = fs::read_to_string(gui_path).ok();
            let normalized = gui_config::save_protection_settings(
                gui_path,
                processes.as_deref(),
                throttle_processes.as_deref(),
                survival.as_ref(),
            )?;
            let mut files = config_inputs.clone();
            if !config_input_covers(&files, gui_path) {
                files.push(gui_path.to_path_buf());
            }
            if let Err(e) = reload_config_files(cfg, classifier, &files) {
                // Best-effort rollback so a failed reload does not leave a bad file.
                if let Some(previous) = previous {
                    let _ = fs::write(gui_path, previous);
                } else {
                    let _ = fs::remove_file(gui_path);
                }
                return Err(format!(
                    "failed to reload config after writing {}: {e}",
                    gui_path.display()
                ));
            }
            *config_inputs = files;
            if let Some(normalized) = normalized {
                *managed_processes = normalized;
            }
            if has_throttle {
                *managed_throttle_processes = gui_config::load_managed_throttle_processes(gui_path);
            }
            let count = managed_processes.len();
            if has_survival && !has_processes && !has_throttle {
                Ok(format!(
                    "已保存并热加载：保活策略/参数已写入 {}（下一 tick 生效）",
                    gui_path.display()
                ))
            } else if has_survival {
                Ok(format!(
                    "已保存并热加载：{} 条保护进程规则与保活策略/参数已写入 {}（下一 tick 生效）",
                    count,
                    gui_path.display()
                ))
            } else if has_processes || has_throttle {
                Ok(format!(
                    "已保存并热加载：{} 条保护规则、{} 条优先限制规则已写入 {}（下一 tick 生效）",
                    count,
                    managed_throttle_processes.len(),
                    gui_path.display()
                ))
            } else {
                Ok(format!(
                    "已保存并热加载：{} 条 GUI 保护进程规则已写入 {}（下一 tick 生效）",
                    count,
                    gui_path.display()
                ))
            }
        }
        ControlRequestKind::WriteConfigFile { path, content } => {
            let roots = gui_config::config_roots(config_inputs, gui_path);
            let target = gui_config::validate_config_file_path(&roots, &path)?;
            let previous = fs::read_to_string(&target).ok();
            gui_config::write_config_file_atomic(&target, &content)?;
            let mut files = config_inputs.clone();
            if target == gui_path && !config_input_covers(&files, &target) {
                // The dedicated GUI config file may not have existed at startup.
                files.push(target.clone());
            }
            let reload = match reload_config_files(cfg, classifier, &files) {
                Ok(()) => {
                    *config_inputs = files;
                    Ok(())
                }
                Err(e) => Err(e),
            };
            if let Err(e) = reload {
                match previous {
                    Some(previous) => {
                        let _ = gui_config::write_config_file_atomic(&target, &previous);
                    }
                    None => {
                        let _ = fs::remove_file(&target);
                    }
                }
                return Err(format!("配置校验失败，已回滚 {}: {e}", target.display()));
            }
            if target == gui_path {
                *managed_processes = gui_config::load_managed_processes(gui_path);
                *managed_throttle_processes = gui_config::load_managed_throttle_processes(gui_path);
            }
            Ok(format!(
                "已保存并热加载 {}（下一 tick 生效）",
                target.display()
            ))
        }
        ControlRequestKind::ProcessRules {
            path,
            critical_processes,
            throttle_processes,
        } => {
            let roots = gui_config::config_roots(config_inputs, gui_path);
            let target = gui_config::validate_config_file_path(&roots, &path)?;
            let active = Config::expand_paths(config_inputs).unwrap_or_default();
            let covered = target == gui_path
                || config_input_covers(config_inputs, &target)
                || active.iter().any(|p| p == &target);
            if !covered {
                return Err(format!(
                    "配置文件 {} 未被守护进程加载，无法热加载进程规则",
                    target.display()
                ));
            }
            let previous = fs::read_to_string(&target).ok();
            gui_config::save_process_rules_in_file(
                &target,
                &critical_processes,
                &throttle_processes,
            )?;
            let mut files = config_inputs.clone();
            if target == gui_path && !config_input_covers(&files, &target) {
                files.push(target.clone());
            }
            if let Err(e) = reload_config_files(cfg, classifier, &files) {
                match previous {
                    Some(previous) => {
                        let _ = gui_config::write_config_file_atomic(&target, &previous);
                    }
                    None => {
                        let _ = fs::remove_file(&target);
                    }
                }
                return Err(format!("配置校验失败，已回滚 {}: {e}", target.display()));
            }
            *config_inputs = files;
            *managed_processes = gui_config::load_managed_processes(gui_path);
            *managed_throttle_processes = gui_config::load_managed_throttle_processes(gui_path);
            Ok(format!(
                "已保存并热加载：{} 条保护规则、{} 条优先限制规则已写入 {}（下一 tick 生效）",
                critical_processes.len(),
                throttle_processes.len(),
                target.display()
            ))
        }
    }
}

/// True when `inputs` already covers `path` either directly or as a directory
/// entry (so pushing the file separately would double-load it).
fn config_input_covers(inputs: &[PathBuf], path: &Path) -> bool {
    inputs
        .iter()
        .any(|input| input == path || (input.is_dir() && path.parent() == Some(input.as_path())))
}

fn reload_config_files(
    cfg: &mut Config,
    classifier: &mut Classifier,
    files: &[PathBuf],
) -> Result<(), String> {
    let new_cfg = Config::load_files(files).map_err(|e| e.to_string())?;
    *cfg = new_cfg;
    *classifier = Classifier::from_config(cfg);
    Ok(())
}

fn build_process_infos(
    snapshot: &Snapshot,
    classification: &Classification,
) -> Vec<ProcessInfoStatus> {
    snapshot
        .processes
        .iter()
        .map(|proc| {
            let (kind, priority_class) = classification
                .process(&proc.key)
                .map(|c| (process_kind_name(c.kind), c.priority_class.clone()))
                .unwrap_or(("skip", String::new()));
            ProcessInfoStatus {
                pid: proc.key.pid,
                comm: proc.comm.clone(),
                exe: proc.exe.clone(),
                uid: proc.uid,
                cgroup: proc.cgroup.as_str().to_string(),
                kind: kind.to_string(),
                priority_class,
            }
        })
        .collect()
}

/// Parse the unified cgroup v2 path from `/proc/self/cgroup` (`0::/path`).
fn parse_own_cgroup(text: &str) -> Option<crate::core::model::CgroupPath> {
    text.lines().find_map(|line| {
        let path = line.strip_prefix("0::")?.trim();
        if path.starts_with('/') {
            Some(crate::core::model::CgroupPath::new(path))
        } else {
            None
        }
    })
}

fn own_cgroup_path() -> Option<crate::core::model::CgroupPath> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    parse_own_cgroup(&text)
}

fn process_kind_name(kind: ProcessKind) -> &'static str {
    match kind {
        ProcessKind::Critical => "critical",
        ProcessKind::ThrottleGroup => "throttle_group",
        ProcessKind::IsolatePid => "isolate_pid",
        ProcessKind::Skip => "skip",
    }
}

fn writer_interval_ms(cfg: &Config) -> u64 {
    cfg.tick_interval().as_millis() as u64
}

fn io_limit_status(io: &IoLimitSpec) -> IoLimitStatus {
    IoLimitStatus {
        read_bps: io.read_bps,
        write_bps: io.write_bps,
        read_iops: io.read_iops,
        write_iops: io.write_iops,
    }
}

fn protection_status(p: &ProtectionSpec) -> ProtectionStatus {
    ProtectionStatus {
        cgroup: p.cgroup.as_str().to_string(),
        cpu_weight: p.cpu_weight,
        memory_low_bytes: p.memory_low_bytes,
        memory_min_bytes: p.memory_min_bytes,
    }
}

fn protected_limit_status(p: &ProtectedLimitSpec) -> ProtectedLimitStatus {
    ProtectedLimitStatus {
        cgroup: p.cgroup.as_str().to_string(),
        cpu_max: p.cpu_max.map(|(quota_usec, period_usec)| CpuMaxStatus {
            quota_usec,
            period_usec,
        }),
        memory_high_bytes: p.memory_high_bytes,
        memory_max_bytes: p.memory_max_bytes,
        io: p.io.as_ref().map(io_limit_status),
    }
}

fn offender_status(o: &OffenderSpec) -> OffenderStatus {
    OffenderStatus {
        cgroup: o.cgroup.as_str().to_string(),
        cpu_quota_usec: o.cpu_quota_usec,
        cpu_period_usec: o.cpu_period_usec,
        cpu_weight: o.cpu_weight,
        memory_high_bytes: o.memory_high_bytes,
        memory_max_bytes: o.memory_max_bytes,
        io: o.io.as_ref().map(io_limit_status),
    }
}

/// 处理单次保活决策：记录触发/释放日志；Active 时调用执行器（dry-run 只打印计划）；空闲时重试未完成的还原。
fn handle_survival_step(
    step: &SurvivalStep,
    actuator: &mut Option<SurvivalActuator>,
    dry_run: bool,
    devices: &[DeviceRef],
) {
    if step.released {
        info!("survival guard released: pressure cleared, restoring limits");
        if let Some(actuator) = actuator.as_mut() {
            actuator.restore_all();
        }
        return;
    }
    if step.state != SurvivalState::Active {
        // Retry any deferred restoration (e.g. EBUSY disabling a controller)
        // while idle so no limits remain after a release.
        if let Some(actuator) = actuator.as_mut()
            && actuator.has_pending()
        {
            actuator.restore_all();
        }
        return;
    }
    if step.newly_engaged {
        let protection = step
            .protection
            .iter()
            .map(|p| p.cgroup.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let offenders = step
            .offenders
            .iter()
            .map(|o| o.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        let protected_limits = step
            .protected_limits
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        info!(
            reasons = %step.reasons.join(", "),
            protect = %protection,
            protected_limits = %protected_limits,
            offenders = %offenders,
            dry_run,
            "survival guard engaged"
        );
    } else {
        debug!(
            reasons = %step.reasons.join(", "),
            offenders = step.offenders.len(),
            dry_run,
            "survival guard active"
        );
    }

    match actuator.as_mut() {
        Some(actuator) => actuator.apply(step, devices),
        None if step.newly_engaged => {
            info!(
                dry_run = true,
                protected_limits = %step.protected_limits.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" | "),
                offenders = %step.offenders.iter().map(|o| o.to_string()).collect::<Vec<_>>().join(" | "),
                "survival guard dry-run: would apply protections and caps (no cgroup writes)"
            );
        }
        None => {}
    }
}

/// 每个 tick 输出一行结构化运行日志（PSI、MemAvailable、进程分类计数、Top I/O cgroup）。
fn log_tick(
    snapshot: &Snapshot,
    classification: &crate::core::model::Classification,
    dry_run: bool,
    survival_state: crate::guard::survival::SurvivalState,
) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let (critical, group, isolate, skip) = classification.kind_counts();
    let mut groups: Vec<_> = snapshot.cgroups.iter().collect();
    groups.sort_by(|a, b| {
        b.total_bps()
            .cmp(&a.total_bps())
            .then_with(|| a.path.cmp(&b.path))
    });
    let top = groups
        .iter()
        .take(3)
        .filter(|g| g.total_bps() > 0)
        .map(|g| {
            let class = classification
                .cgroup(&g.path)
                .map(|c| c.effective_class.as_str())
                .unwrap_or("?");
            let kind = classification
                .cgroup(&g.path)
                .map(|c| {
                    if c.protected {
                        "protected"
                    } else {
                        "throttleable"
                    }
                })
                .unwrap_or("?");
            format!(
                "{} [class={class} {kind}] r={} w={}",
                g.path.as_str(),
                format_rate(g.read_bps),
                format_rate(g.write_bps)
            )
        })
        .collect::<Vec<_>>()
        .join(" | ");

    let mem_avail_mb = snapshot
        .memory
        .map(|m| m.available_kb / 1024)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "?".to_string());
    let psi_mem = snapshot
        .memory_pressure
        .map(|p| format!("{:.2}", p.some.avg10))
        .unwrap_or_else(|| "?".to_string());
    let psi_cpu = snapshot
        .cpu_pressure
        .map(|p| format!("{:.2}", p.some.avg10))
        .unwrap_or_else(|| "?".to_string());

    debug!(
        dry_run,
        psi_some_avg10 = format!("{:.2}", snapshot.psi.some.avg10),
        psi_full_avg10 = format!("{:.2}", snapshot.psi.full.avg10),
        psi_mem_some = %psi_mem,
        psi_cpu_some = %psi_cpu,
        mem_available_mb = %mem_avail_mb,
        processes = snapshot.processes.len(),
        critical,
        throttle_group = group,
        isolate_pid = isolate,
        skip,
        top = %top,
        survival = %survival_state,
        "tick"
    );
}

#[cfg(test)]
mod own_cgroup_tests {
    use super::parse_own_cgroup;

    #[test]
    fn parses_unified_cgroup_path() {
        let sample = "0::/system.slice/vitalguard-rs.service\n";
        assert_eq!(
            parse_own_cgroup(sample).unwrap().as_str(),
            "/system.slice/vitalguard-rs.service"
        );
        assert!(parse_own_cgroup("12:cpu:/legacy\n").is_none());
        assert!(parse_own_cgroup("0::relative\n").is_none());
    }
}
