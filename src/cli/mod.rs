//! 命令行接口：clap 参数解析，`doctor` / `status` / `daemon` 子命令与人类/JSON 输出。

pub mod doctor;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde::Serialize;
use tracing_subscriber::EnvFilter;

use crate::cli::doctor::CheckResult;
use crate::collector::Collector;
use crate::config::{Config, DEFAULT_CONFIG_DIR, DEFAULT_CONFIG_PATH};
use crate::core::classifier::Classifier;
use crate::core::error::ConfigError;
use crate::core::model::{
    CgroupSample, Classification, ProcessKind, ProcessSample, Snapshot, format_bytes, format_rate,
};
use crate::core::policy::PolicyState;
use crate::daemon::{DaemonOptions, run_daemon};
use crate::i18n::I18n;

#[derive(Debug, Parser)]
#[command(
    name = "vitalguard-rs",
    version,
    about = "vitalguard-rs: Linux multi-resource keepalive + block I/O guard",
    subcommand_precedence_over_arg = true
)]
/// Top-level CLI arguments (global `-c/--config` accepts multiple files/directories, `--log-level`, subcommand).
struct Cli {
    /// Config file or directory paths; multiple values are merged in order (e.g. `-c a.toml b.toml`).
    /// Directories expand to their top-level `*.toml` files (sorted, non-recursive).
    /// Defaults to /etc/vitalguard-rs/config.toml if present; otherwise built-in scalar defaults with empty protected lists.
    #[arg(
        short = 'c',
        long = "config",
        global = true,
        value_name = "PATH",
        num_args = 1..,
        action = clap::ArgAction::Append
    )]
    config: Vec<PathBuf>,

    /// Override log level (error|warn|info|debug|trace)
    #[arg(long, global = true, value_name = "LEVEL")]
    log_level: Option<String>,

    /// Language for user-facing output (auto|en|zh-CN)
    #[arg(long, global = true, value_name = "LANG")]
    lang: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
/// Available subcommands: doctor / status / daemon.
enum Commands {
    /// Check environment prerequisites and print hints (read-only)
    Doctor {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Take one local read-only snapshot (run as root for full visibility)
    Status {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
        /// Explicit dry-run mode (M0 status is always local and read-only)
        #[arg(long)]
        dry_run: bool,
    },
    /// Run the daemon loop (--dry-run = read-only; real mode runs the survival guard)
    Daemon {
        /// Stay in foreground (systemd-style)
        #[arg(long)]
        foreground: bool,
        /// Run collect/classify/survival-guard loop without writing cgroups
        #[arg(long)]
        dry_run: bool,
        /// Run exactly one tick and exit
        #[arg(long)]
        once: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    DefaultsMissing,
    File,
}

struct LoadedConfig {
    cfg: Config,
    /// 实际加载的配置文件列表（默认路径不存在时为空）。
    paths: Vec<PathBuf>,
    /// 用户传入 / 默认的配置来源（文件或目录），供 daemon 热加载时重新展开。
    inputs: Vec<PathBuf>,
    source: ConfigSource,
}

/// Scan raw argv for `--lang VALUE` / `--lang=VALUE` before clap parsing so
/// even `--help` can be shown in the requested language.
fn prescan_lang(args: &[String]) -> Option<String> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--lang" {
            return iter.next().cloned();
        }
        if let Some(value) = arg.strip_prefix("--lang=") {
            return Some(value.to_string());
        }
    }
    None
}

/// CLI 入口：解析参数、加载配置并按子命令分发；退出码约定见 docs/cli.md。
pub fn run() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let pre_lang = prescan_lang(&raw_args);
    let pre_i18n = I18n::detect(pre_lang.as_deref(), "auto");

    // Localize clap's generated help/about text at runtime.
    let mut cmd = Cli::command();
    cmd = cmd.about(pre_i18n.t("cli.about").to_string());
    cmd = cmd.mut_arg("config", |arg| {
        arg.help(pre_i18n.t("cli.config_help").to_string())
    });
    cmd = cmd.mut_arg("log_level", |arg| {
        arg.help(pre_i18n.t("cli.log_level_help").to_string())
    });
    cmd = cmd.mut_arg("lang", |arg| {
        arg.help(pre_i18n.t("cli.lang_help").to_string())
    });
    for (name, key) in [
        ("doctor", "cli.cmd.doctor"),
        ("status", "cli.cmd.status"),
        ("daemon", "cli.cmd.daemon"),
    ] {
        cmd = cmd.mut_subcommand(name, |sub| sub.about(pre_i18n.t(key).to_string()));
    }
    let matches = cmd.get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };

    let loaded = match load_config(&cli.config) {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let i18n = I18n::detect(cli.lang.as_deref(), &loaded.cfg.general.language);

    match &cli.command {
        Commands::Doctor { json } => cmd_doctor(&loaded, &i18n, *json),
        Commands::Status { json, dry_run } => cmd_status(&loaded, &i18n, &cli, *json, *dry_run),
        Commands::Daemon {
            foreground,
            dry_run,
            once,
        } => cmd_daemon(&loaded, &cli, *foreground, *dry_run, *once),
    }
}

/// 加载配置：`-c/--config` 可传多个文件（按顺序合并，全部必须存在）；
/// 未传 `-c` 时优先加载 `/etc/vitalguard-rs/config.toml`（若存在），
/// 否则若 `/etc/vitalguard-rs/` 目录存在则加载其中所有 `*.toml`，
/// 否则使用内置标量默认值（保护名单为空）。
fn load_config(cli_configs: &[PathBuf]) -> Result<LoadedConfig, ConfigError> {
    if !cli_configs.is_empty() {
        // `-c` 参数可为文件或目录；目录展开为其中 *.toml（按文件名升序）。
        let files = Config::expand_paths(cli_configs)?;
        let cfg = Config::load_files(&files)?;
        return Ok(LoadedConfig {
            cfg,
            paths: files,
            inputs: cli_configs.to_vec(),
            source: ConfigSource::File,
        });
    }
    let default_path = PathBuf::from(DEFAULT_CONFIG_PATH);
    if default_path.exists() {
        let files = Config::expand_paths(std::slice::from_ref(&default_path))?;
        let cfg = Config::load_files(&files)?;
        return Ok(LoadedConfig {
            cfg,
            paths: files,
            inputs: vec![default_path],
            source: ConfigSource::File,
        });
    }
    let default_dir = PathBuf::from(DEFAULT_CONFIG_DIR);
    if default_dir.is_dir() {
        match Config::expand_paths(std::slice::from_ref(&default_dir)) {
            Ok(files) => {
                let cfg = Config::load_files(&files)?;
                return Ok(LoadedConfig {
                    cfg,
                    paths: files,
                    inputs: vec![default_dir],
                    source: ConfigSource::File,
                });
            }
            // Empty directory: keep the "defaults missing" diagnostic.
            Err(ConfigError::Invalid(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(LoadedConfig {
        cfg: Config::default(),
        paths: vec![default_path.clone()],
        inputs: vec![default_path],
        source: ConfigSource::DefaultsMissing,
    })
}

/// 解析有效日志级别（CLI 覆盖配置）。
fn resolve_log_level(cli_level: Option<&str>, cfg: &Config) -> Result<String, String> {
    let level = cli_level
        .unwrap_or(&cfg.general.log_level)
        .to_ascii_lowercase();
    if matches!(
        level.as_str(),
        "error" | "warn" | "info" | "debug" | "trace"
    ) {
        Ok(level)
    } else {
        Err(format!(
            "invalid log level `{level}` (expected error|warn|info|debug|trace)"
        ))
    }
}

/// 初始化 tracing 日志（写 stderr / journald；支持 `RUST_LOG` 覆盖）。
fn init_logging(level: &str) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(level.to_ascii_lowercase()));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false)
        .try_init();
}

/// 将稳定的检查项名称映射到语言包键。
fn check_name_key(name: &'static str) -> Option<&'static str> {
    match name {
        "config" => Some("doctor.check.config"),
        "cgroup2" => Some("doctor.check.cgroup2"),
        "psi_io" => Some("doctor.check.psi_io"),
        "root" => Some("doctor.check.root"),
        "io_controller" => Some("doctor.check.io_controller"),
        "systemd" => Some("doctor.check.systemd"),
        "user_bus" => Some("doctor.check.user_bus"),
        "devices" => Some("doctor.check.devices"),
        "scheduler" => Some("doctor.check.scheduler"),
        "journal" => Some("doctor.check.journal"),
        _ => None,
    }
}

fn check_status_key(status: doctor::CheckStatus) -> &'static str {
    match status {
        doctor::CheckStatus::Ok => "doctor.status.ok",
        doctor::CheckStatus::Warn => "doctor.status.warn",
        doctor::CheckStatus::Fail => "doctor.status.fail",
    }
}

/// `doctor`：打印配置来源与环境检查结果；存在 Fail 项时退出码 4。
fn cmd_doctor(loaded: &LoadedConfig, i18n: &I18n, json: bool) -> ExitCode {
    let config_check = match loaded.source {
        ConfigSource::File => {
            let files = loaded
                .paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            CheckResult::ok(
                "config",
                i18n.t("doctor.config.loaded").replace("{files}", &files),
            )
        }
        ConfigSource::DefaultsMissing => {
            let path = loaded
                .paths
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            CheckResult::warn(
                "config",
                i18n.t("doctor.config.missing").replace("{path}", &path),
                i18n.t("doctor.config.missing_hint"),
            )
        }
    };

    let mut checks = vec![config_check];
    checks.extend(doctor::environment_checks(&loaded.cfg));

    if json {
        let report = serde_json::json!({ "checks": checks });
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: failed to serialize doctor report: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        for check in &checks {
            let tag = i18n.t(check_status_key(check.status));
            let name = check_name_key(check.name)
                .map(|key| i18n.t(key))
                .unwrap_or(check.name);
            println!("[{tag}] {name:<14} {}", check.detail);
            if let Some(hint) = &check.hint {
                println!("        {}: {hint}", i18n.t("doctor.hint"));
            }
        }
    }

    if doctor::has_failures(&checks) {
        ExitCode::from(4)
    } else {
        ExitCode::SUCCESS
    }
}

#[derive(Debug, Serialize)]
/// `status --json` 的响应结构（M0 本地只读快照 + 分类 + 占位策略状态）。
struct StatusReport<'a> {
    mode: &'static str,
    dry_run: bool,
    policy_state: PolicyState,
    policy_note: String,
    snapshot: &'a Snapshot,
    classification: &'a Classification,
}

/// `status`：取两次采样（短基线）计算速率后输出本地快照（不依赖 daemon IPC）。
fn cmd_status(
    loaded: &LoadedConfig,
    i18n: &I18n,
    cli: &Cli,
    json: bool,
    dry_run: bool,
) -> ExitCode {
    let level = match resolve_log_level(cli.log_level.as_deref(), &loaded.cfg) {
        Ok(level) => level,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    init_logging(&level);

    let mut collector = Collector::new(loaded.cfg.interval(), loaded.cfg.monitor.devices.clone());
    // Rates are deltas between two samples: take a short baseline first so
    // the one-shot status output shows meaningful per-process/cgroup rates.
    let baseline = match collector.collect(Instant::now()) {
        Ok(snapshot) => snapshot,
        Err(e) => {
            eprintln!("error: failed to collect system snapshot: {e}");
            return ExitCode::from(4);
        }
    };
    std::thread::sleep(std::time::Duration::from_millis(250));
    let snapshot = match collector.collect(Instant::now()) {
        Ok(snapshot) => snapshot,
        Err(_) => baseline,
    };
    let classifier = Classifier::from_config(&loaded.cfg);
    let classification = classifier.classify(&snapshot, Some(std::process::id()));

    let mode = if dry_run {
        "local-dry-run"
    } else {
        "local-read-only"
    };
    let report = StatusReport {
        mode,
        dry_run,
        policy_state: PolicyState::Normal,
        policy_note: i18n.t("status.policy_note").to_string(),
        snapshot: &snapshot,
        classification: &classification,
    };

    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: failed to serialize status report: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        print_status_human(&report, i18n);
    }
    ExitCode::SUCCESS
}

/// 人类可读的 status 输出（通过语言包本地化标签；PSI/内存/设备/受保护 cgroup/Top cgroup 与进程）。
fn print_status_human(report: &StatusReport<'_>, i18n: &I18n) {
    let snapshot = report.snapshot;
    let classification = report.classification;

    println!("{}", i18n.t("status.title"));
    println!(
        "{}: {} ({})",
        i18n.t("label.mode"),
        report.mode,
        i18n.t("status.mode_note")
    );
    println!(
        "{}: {} ({})",
        i18n.t("label.policy"),
        report.policy_state,
        report.policy_note
    );
    println!(
        "{}: some avg10={:.2}% avg60={:.2}% avg300={:.2}% | full avg10={:.2}% avg60={:.2}% avg300={:.2}%",
        i18n.t("label.io_psi"),
        snapshot.psi.some.avg10,
        snapshot.psi.some.avg60,
        snapshot.psi.some.avg300,
        snapshot.psi.full.avg10,
        snapshot.psi.full.avg60,
        snapshot.psi.full.avg300
    );
    if snapshot.cpu_pressure.is_some() || snapshot.memory_pressure.is_some() {
        let cpu = snapshot
            .cpu_pressure
            .map(|p| format!("{:.2}/{:.2}", p.some.avg10, p.full.avg10))
            .unwrap_or_else(|| "?/?".to_string());
        let mem = snapshot
            .memory_pressure
            .map(|p| format!("{:.2}/{:.2}", p.some.avg10, p.full.avg10))
            .unwrap_or_else(|| "?/?".to_string());
        println!(
            "{}: cpu={cpu}% memory={mem}%",
            i18n.t("label.psi_some_full")
        );
    }
    if let Some(m) = &snapshot.memory {
        println!(
            "{}: available={} free={} dirty={} writeback={} swap_total={} swap_free={}",
            i18n.t("label.memory"),
            format_bytes(m.available_kb * 1024),
            format_bytes(m.free_kb * 1024),
            format_bytes(m.dirty_kb * 1024),
            format_bytes(m.writeback_kb * 1024),
            format_bytes(m.swap_total_kb * 1024),
            format_bytes(m.swap_free_kb * 1024),
        );
    }
    if let Some(wb) = &snapshot.writeback {
        let mut line = format!(
            "{}: nr_dirty={} pages, nr_writeback={} pages",
            i18n.t("label.writeback"),
            wb.nr_dirty,
            wb.nr_writeback
        );
        if let Some(th) = wb.nr_dirty_threshold {
            line.push_str(&format!(", nr_dirty_threshold={th}"));
        }
        if let Some(th) = wb.nr_dirty_background_threshold {
            line.push_str(&format!(", nr_dirty_background_threshold={th}"));
        }
        println!("{line}");
    }
    if snapshot.devices.is_empty() {
        println!("{}: {}", i18n.t("label.devices"), i18n.t("common.none"));
    } else {
        for dev in &snapshot.devices {
            println!(
                "{}: {} name={} mounts=[{}] rotational={}",
                i18n.t("label.device"),
                dev.id,
                dev.name.as_deref().unwrap_or(i18n.t("common.unknown")),
                dev.mountpoints.join(", "),
                match dev.rotational {
                    Some(true) => i18n.t("common.yes"),
                    Some(false) => i18n.t("common.no"),
                    None => i18n.t("common.unknown"),
                }
            );
        }
    }

    let (critical, group, isolate, skip) = classification.kind_counts();
    println!(
        "{}: visible={} critical={} throttle_group={} isolate_pid={} skip={}",
        i18n.t("label.processes"),
        snapshot.processes.len(),
        critical,
        group,
        isolate,
        skip
    );

    if classification.protected_cgroups.is_empty() {
        println!("{}: 0", i18n.t("label.protected_cgroups"));
    } else {
        println!(
            "{}: {}",
            i18n.t("label.protected_cgroups"),
            classification.protected_cgroups.len()
        );
        for cgroup in &classification.protected_cgroups {
            println!("  {}", cgroup.as_str());
        }
    }

    let mut groups: Vec<&CgroupSample> = snapshot.cgroups.iter().collect();
    groups.sort_by(|a, b| {
        b.total_bps()
            .cmp(&a.total_bps())
            .then_with(|| a.path.cmp(&b.path))
    });
    println!("{}:", i18n.t("label.top_cgroups"));
    if groups.is_empty() {
        println!("  {}", i18n.t("common.none"));
    } else {
        println!(
            "  {:>12} {:>12} {:>7} {:>10}  {:<12} {:<8} {}",
            i18n.t("table.read"),
            i18n.t("table.write"),
            i18n.t("table.cpu"),
            i18n.t("table.mem"),
            i18n.t("table.class"),
            i18n.t("table.protect"),
            i18n.t("table.cgroup")
        );
        for g in groups.iter().take(8) {
            let cg = classification.cgroup(&g.path);
            println!(
                "  {:>12} {:>12} {:>7} {:>10}  {:<12} {:<8} {}",
                format_rate(g.read_bps),
                format_rate(g.write_bps),
                g.cpu_pct
                    .map(|v| format!("{v:.0}"))
                    .unwrap_or_else(|| "-".to_string()),
                g.memory_current
                    .map(format_bytes)
                    .unwrap_or_else(|| "-".to_string()),
                cg.map(|c| c.effective_class.as_str()).unwrap_or("-"),
                if cg.is_some_and(|c| c.protected) {
                    i18n.t("common.yes")
                } else {
                    i18n.t("common.no")
                },
                g.path.as_str()
            );
        }
    }

    let mut procs: Vec<&ProcessSample> = snapshot.processes.iter().collect();
    procs.sort_by(|a, b| {
        b.total_bps()
            .cmp(&a.total_bps())
            .then_with(|| a.key.pid.cmp(&b.key.pid))
    });
    println!("{}:", i18n.t("label.top_processes"));
    if procs.is_empty() {
        println!("  {}", i18n.t("common.none"));
    } else {
        println!(
            "  {:>7} {:<16} {:<12} {:<10} {:>12} {:>12} {}",
            i18n.t("table.pid"),
            i18n.t("table.comm"),
            i18n.t("table.class"),
            i18n.t("table.kind"),
            i18n.t("table.read"),
            i18n.t("table.write"),
            i18n.t("table.cgroup")
        );
        for proc in procs.iter().take(10) {
            let pc = classification.process(&proc.key);
            println!(
                "  {:>7} {:<16} {:<12} {:<10} {:>12} {:>12} {}",
                proc.key.pid,
                truncate(&proc.comm, 16),
                pc.map(|c| c.priority_class.as_str()).unwrap_or("-"),
                pc.map(|c| i18n.t(kind_key(c.kind))).unwrap_or("-"),
                format_rate(proc.read_bps),
                format_rate(proc.write_bps),
                proc.cgroup.as_str()
            );
        }
    }
}

/// 按字符数截断进程名，超长时以 `~` 结尾。
fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('~');
    out
}

/// 分类类别对应的语言包键（值仍为 critical/group/isolate/skip 或其翻译）。
fn kind_key(kind: ProcessKind) -> &'static str {
    match kind {
        ProcessKind::Critical => "kind.critical",
        ProcessKind::ThrottleGroup => "kind.group",
        ProcessKind::IsolatePid => "kind.isolate",
        ProcessKind::Skip => "kind.skip",
    }
}

/// `daemon`：dry-run 只读循环；真实模式在 `[survival] enabled=true` 时运行保活守护，失败按原因映射退出码。
fn cmd_daemon(
    loaded: &LoadedConfig,
    cli: &Cli,
    foreground: bool,
    dry_run: bool,
    once: bool,
) -> ExitCode {
    let level = match resolve_log_level(cli.log_level.as_deref(), &loaded.cfg) {
        Ok(level) => level,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    init_logging(&level);

    if !dry_run && !loaded.cfg.survival.enabled {
        eprintln!(
            "error: real I/O-QoS mode is not implemented yet; enable [survival] for the keepalive guard or use `--dry-run`"
        );
        return ExitCode::from(4);
    }
    if !Path::new("/proc/pressure/io").exists() {
        eprintln!("error: /proc/pressure/io not found; PSI support is required");
        return ExitCode::from(4);
    }

    let opts = DaemonOptions {
        dry_run,
        once,
        foreground,
        config_files: loaded.paths.clone(),
        config_inputs: loaded.inputs.clone(),
    };
    match run_daemon(&loaded.cfg, &opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let msg = format!("{e:#}");
            eprintln!("error: {msg}");
            if msg.contains("no protected processes or cgroups configured") {
                ExitCode::from(2)
            } else if msg.contains("requires root")
                || msg.contains("cgroup v2 is required")
                || msg.contains("not implemented")
                || msg.contains("not found")
            {
                ExitCode::from(4)
            } else {
                ExitCode::from(1)
            }
        }
    }
}
