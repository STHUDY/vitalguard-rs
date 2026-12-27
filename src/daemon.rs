//! 守护进程主循环：定时采集、分类、保活状态机、cgroup 执行/回滚、信号优雅退出。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tracing::{debug, info, warn};

use crate::collector::Collector;
use crate::config::Config;
use crate::core::classifier::Classifier;
use crate::core::model::{DeviceRef, Snapshot, format_rate};
use crate::guard::survival::{
    SurvivalActuator, SurvivalPolicy, SurvivalState, SurvivalStep, online_cores,
};

#[derive(Debug, Clone, Copy)]
/// daemon 子命令的运行选项。
pub struct DaemonOptions {
    pub dry_run: bool,
    pub once: bool,
    pub foreground: bool,
}

/// Daemon loop.
///
/// * `--dry-run`: read-only sampling plus survival-guard decisions (no cgroup writes).
/// * real mode: requires `survival.enabled = true` and root; applies survival
///   guard protections/caps with write-ahead journal and restores on exit.
///   The I/O QoS actuator (io.max priority preemption) still lands in M1/M2.
pub fn run_daemon(cfg: &Config, opts: &DaemonOptions) -> anyhow::Result<()> {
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

    let interval = cfg.tick_interval();
    let mut collector = Collector::new(interval, cfg.monitor.devices.clone());
    let classifier = Classifier::from_config(cfg);
    let own_pid = Some(std::process::id());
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

    let mut next_tick = Instant::now();
    'outer: loop {
        let tick_start = Instant::now();
        let snapshot = match collector.collect(tick_start) {
            Ok(snapshot) => Some(snapshot),
            Err(e) => {
                if opts.once {
                    return Err(e).with_context(|| "failed to collect system snapshot");
                }
                // Keep existing cgroup protections in place while collection
                // is failing and retry on the next tick.
                warn!(error = %e, "failed to collect system snapshot; keeping current limits and retrying");
                None
            }
        };

        if let Some(snapshot) = snapshot {
            let classification = classifier.classify(&snapshot, own_pid);
            log_tick(
                &snapshot,
                &classification,
                opts.dry_run,
                survival_policy.state(),
            );

            if cfg.survival.enabled {
                let step = survival_policy.step_with_protected(
                    &snapshot,
                    &cfg.survival,
                    tick_start,
                    cores,
                    &classification.protected_cgroups,
                );
                handle_survival_step(
                    &step,
                    &mut survival_actuator,
                    opts.dry_run,
                    &snapshot.devices,
                );
            }

            if opts.once {
                break;
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        next_tick += interval;
        let after_tick = Instant::now();
        if next_tick <= after_tick {
            // Tick took longer than one interval: do not burst to catch up.
            next_tick = after_tick + interval;
        }

        loop {
            if stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            let now = Instant::now();
            if now >= next_tick {
                break;
            }
            let sleep_for = next_tick
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            thread::sleep(sleep_for);
        }
    }

    if let Some(actuator) = survival_actuator.as_mut() {
        actuator.restore_all();
    }
    info!("vitalguard-rs daemon stopped");
    Ok(())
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
