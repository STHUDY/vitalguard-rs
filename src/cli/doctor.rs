//! 环境自检（只读）：cgroup v2、PSI、权限、io/cpu/memory 控制器、systemd、设备与 scheduler。

use std::ffi::CString;
use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::collector::disk;
use crate::collector::psi;
use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Ok => " OK ",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
/// 单项环境检查结果（名称、状态、详情与可选修复提示）。
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// `CheckResult` 构造函数，统一填充状态与提示。
impl CheckResult {
    pub fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Ok,
            detail: detail.into(),
            hint: None,
        }
    }

    pub fn warn(name: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Warn,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn fail(name: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Fail,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }
}

/// 是否存在 Fail 级别检查项（决定 doctor 退出码）。
pub fn has_failures(checks: &[CheckResult]) -> bool {
    checks.iter().any(|c| c.status == CheckStatus::Fail)
}

/// Read-only environment checks for `vitalguard-rs doctor`.
pub fn environment_checks(cfg: &Config) -> Vec<CheckResult> {
    let mut checks = vec![
        check_cgroup2(),
        check_psi(),
        check_root(),
        check_io_controller(),
        check_systemd(),
        check_user_bus(),
    ];
    let devices_result = check_devices(cfg);
    checks.extend(devices_result.checks);
    checks.extend(check_schedulers(&devices_result.device_ids));
    checks.push(check_journal(cfg));
    checks
}

/// 检查 `/sys/fs/cgroup` 是否为 cgroup2fs（statfs magic）。
fn check_cgroup2() -> CheckResult {
    let path = CString::new("/sys/fs/cgroup").expect("static path without NUL");
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statfs(path.as_ptr(), &mut buf) };
    const CGROUP2_SUPER_MAGIC: i64 = 0x6367_7270;
    if rc == 0 && buf.f_type == CGROUP2_SUPER_MAGIC {
        CheckResult::ok("cgroup2", "/sys/fs/cgroup is a cgroup v2 filesystem")
    } else {
        CheckResult::fail(
            "cgroup2",
            "cgroup v2 is not mounted at /sys/fs/cgroup",
            "vitalguard-rs requires Linux cgroup v2 (unified hierarchy)",
        )
    }
}

/// 检查 `/proc/pressure/io` 可读且可解析。
fn check_psi() -> CheckResult {
    match fs::read_to_string("/proc/pressure/io") {
        Ok(text) => match psi::parse_psi(&text) {
            Ok(stats) => CheckResult::ok(
                "psi_io",
                format!(
                    "readable; some avg10={:.2}% full avg10={:.2}%",
                    stats.some.avg10, stats.full.avg10
                ),
            ),
            Err(e) => CheckResult::fail(
                "psi_io",
                format!("cannot parse /proc/pressure/io: {e}"),
                "PSI I/O pressure is required; check kernel version/config",
            ),
        },
        Err(e) => CheckResult::fail(
            "psi_io",
            format!("cannot read /proc/pressure/io: {e}"),
            "PSI requires Linux 5.2+ with CONFIG_PSI; add `psi=1` to the kernel command line if disabled",
        ),
    }
}

/// 检查当前有效 UID 是否为 root（真实模式写 cgroupfs 必需）。
fn check_root() -> CheckResult {
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        CheckResult::ok("root", "running as root (euid=0)")
    } else {
        CheckResult::fail(
            "root",
            format!("not running as root (euid={euid})"),
            "real enforcement (M2+) requires root for /sys/fs/cgroup and systemd D-Bus; dry-run is still usable",
        )
    }
}

/// 检查根 cgroup 是否提供 `io` 控制器，以及是否已在 subtree_control 启用。
fn check_io_controller() -> CheckResult {
    let controllers = match fs::read_to_string("/sys/fs/cgroup/cgroup.controllers") {
        Ok(text) => text,
        Err(e) => {
            return CheckResult::fail(
                "io_controller",
                format!("cannot read /sys/fs/cgroup/cgroup.controllers: {e}"),
                "check that cgroup v2 is mounted",
            );
        }
    };
    if !has_token(&controllers, "io") {
        return CheckResult::fail(
            "io_controller",
            format!("`io` controller not available ({})", controllers.trim()),
            "kernel needs CONFIG_BLK_CGROUP and CONFIG_BLK_DEV_THROTTLING",
        );
    }

    let subtree = fs::read_to_string("/sys/fs/cgroup/cgroup.subtree_control").unwrap_or_default();
    if has_token(&subtree, "io") {
        CheckResult::ok(
            "io_controller",
            format!(
                "available and enabled in subtree_control ({})",
                subtree.trim()
            ),
        )
    } else {
        CheckResult::warn(
            "io_controller",
            format!(
                "available, not enabled in subtree_control (currently: `{}`)",
                subtree.trim()
            ),
            "the daemon enables +io along target paths in real mode (M2+); dry-run does not write",
        )
    }
}

/// 检查 systemd 系统管理器与系统总线是否可用（M4 PID 隔离需要）。
fn check_systemd() -> CheckResult {
    let systemd_running = Path::new("/run/systemd/system").is_dir();
    let system_bus = Path::new("/run/dbus/system_bus_socket").exists();
    if systemd_running && system_bus {
        CheckResult::ok(
            "systemd",
            "systemd system manager and system bus are available",
        )
    } else {
        CheckResult::warn(
            "systemd",
            format!(
                "systemd / system bus not fully available (systemd_running={systemd_running}, system_bus={system_bus})"
            ),
            "PID isolation (M4) needs systemd D-Bus; group-level io.max works without it",
        )
    }
}

/// 检查当前用户的 systemd user manager bus 是否存在。
fn check_user_bus() -> CheckResult {
    let euid = unsafe { libc::geteuid() };
    let path = format!("/run/user/{euid}/bus");
    if Path::new(&path).exists() {
        CheckResult::ok("user_bus", format!("{path} is available"))
    } else {
        CheckResult::warn(
            "user_bus",
            format!("{path} not found"),
            "per-user systemd manager bus is needed for PID isolation (M4)",
        )
    }
}

struct DevicesCheck {
    checks: Vec<CheckResult>,
    device_ids: Vec<crate::core::model::DeviceId>,
}

/// 解析配置的设备并汇总为检查项（设备名、挂载点、rotational 标志）。
fn check_devices(cfg: &Config) -> DevicesCheck {
    match disk::resolve_devices(&cfg.monitor.devices) {
        Ok(devices) => {
            let ids: Vec<_> = devices.iter().map(|d| d.id).collect();
            let detail = devices
                .iter()
                .map(|d| {
                    let name = d.name.as_deref().unwrap_or("?");
                    let mounts = if d.mountpoints.is_empty() {
                        "-".to_string()
                    } else {
                        d.mountpoints.join(",")
                    };
                    let rot = match d.rotational {
                        Some(true) => "rotational",
                        Some(false) => "non-rotational",
                        None => "rotational=?",
                    };
                    format!("{} ({name}, mounts={mounts}, {rot})", d.id)
                })
                .collect::<Vec<_>>()
                .join("; ");
            DevicesCheck {
                checks: vec![CheckResult::ok("devices", detail)],
                device_ids: ids,
            }
        }
        Err(e) => DevicesCheck {
            checks: vec![CheckResult::fail(
                "devices",
                format!("cannot resolve configured devices: {e}"),
                "check monitor.devices (\"auto\" or explicit MAJ:MIN entries) and /proc/self/mountinfo",
            )],
            device_ids: Vec::new(),
        },
    }
}

/// 读取每个受管设备的当前 I/O 调度器（信息展示；非 BFQ 时给出 ioprio 无效提示）。
fn check_schedulers(ids: &[crate::core::model::DeviceId]) -> Vec<CheckResult> {
    let mut out = Vec::new();
    for id in ids {
        match disk::read_device_scheduler(*id) {
            Some(text) => {
                let active = disk::active_scheduler(&text).unwrap_or_else(|| "unknown".to_string());
                let hint = if active == "bfq" {
                    None
                } else {
                    Some(
                        "this scheduler ignores ioprio; io.max throttling still applies; BFQ (optional) supports io.weight/ioprio"
                            .to_string(),
                    )
                };
                out.push(CheckResult {
                    name: "scheduler",
                    status: CheckStatus::Ok,
                    detail: format!("{id}: active={active} [{text}]"),
                    hint,
                });
            }
            None => out.push(CheckResult {
                name: "scheduler",
                status: CheckStatus::Warn,
                detail: format!("{id}: scheduler not readable from sysfs"),
                hint: Some(
                    "io.max is scheduler-independent; this only affects diagnostics".to_string(),
                ),
            }),
        }
    }
    out
}

/// 检查实际保活 journal（`survival-journal.json`）及损坏备份/旧版残留。
fn check_journal(cfg: &Config) -> CheckResult {
    let state_dir = &cfg.general.state_dir;
    let path = state_dir.join("survival-journal.json");
    let corrupt = state_dir.join("survival-journal.json.corrupt");
    let legacy = state_dir.join("journal.json");
    if path.exists() {
        CheckResult::warn(
            "journal",
            format!("residual survival journal found at {}", path.display()),
            "the daemon restores journaled limits on next real-mode start; inspect the file and cgroup control files manually if recovery is not possible",
        )
    } else if corrupt.exists() {
        CheckResult::warn(
            "journal",
            format!(
                "corrupt survival journal backup found at {}",
                corrupt.display()
            ),
            "inspect/remove the backup after manually restoring any pending cgroup limits; real-mode daemon refuses to run while the original corrupt journal exists",
        )
    } else if legacy.exists() {
        CheckResult::warn(
            "journal",
            format!("legacy journal found at {}", legacy.display()),
            "from an older version; inspect and remove it after checking cgroup limits manually",
        )
    } else {
        CheckResult::ok(
            "journal",
            format!("no residual journal at {}", path.display()),
        )
    }
}

fn has_token(haystack: &str, needle: &str) -> bool {
    haystack.split_whitespace().any(|token| token == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_token_matches_whole_tokens() {
        assert!(has_token("cpu io memory pids", "io"));
        assert!(!has_token("cpuset io2 memory", "io"));
        assert!(!has_token("", "io"));
    }

    #[test]
    fn environment_checks_do_not_panic() {
        let cfg = Config::default();
        let checks = environment_checks(&cfg);
        let names: Vec<_> = checks.iter().map(|c| c.name).collect();
        assert!(names.contains(&"cgroup2"));
        assert!(names.contains(&"psi_io"));
        assert!(names.contains(&"root"));
        assert!(names.contains(&"io_controller"));
        assert!(names.contains(&"devices"));
        assert!(names.contains(&"journal"));
    }

    #[test]
    fn status_tags_are_stable() {
        assert_eq!(CheckStatus::Ok.tag(), " OK ");
        assert_eq!(CheckStatus::Warn.tag(), "WARN");
        assert_eq!(CheckStatus::Fail.tag(), "FAIL");
    }
}
