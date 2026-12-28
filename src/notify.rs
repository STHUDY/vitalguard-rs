//! Desktop notifications for survival-guard limit events.
//!
//! The daemon runs as root. To deliver desktop notifications to logged-in
//! users safely, `notify-send` is executed as the target user via `runuser`
//! with that user's session bus address. Configuration is root-owned, so no
//! arbitrary command is taken from user-writable files.

use std::ffi::{CStr, CString};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tracing::{debug, warn};

use crate::config::NotifyConfig;
use crate::guard::survival::SurvivalStep;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopTarget {
    user: String,
    uid: u32,
    bus: PathBuf,
}

/// Format the notification title/body for an engage (limits applied) event.
pub fn engage_message(step: &SurvivalStep, protected_count: usize) -> (String, String) {
    let reason_text = if step.reasons.is_empty() {
        "系统压力升高".to_string()
    } else {
        step.reasons.join("、")
    };
    let mut body = format!(
        "已进入保活模式：保护 {} 个关键 cgroup，限制 {} 个重负载 cgroup。\n原因：{}",
        protected_count.max(1),
        step.offenders.len(),
        reason_text
    );
    if !step.offenders.is_empty() {
        let names: Vec<String> = step
            .offenders
            .iter()
            .take(4)
            .map(|o| short_cgroup(o.cgroup.as_str()))
            .collect();
        let more = if step.offenders.len() > 4 {
            format!(" 等 {} 个", step.offenders.len())
        } else {
            String::new()
        };
        body.push_str(&format!("\n限制对象：{}{}", names.join("、"), more));
    }
    ("vitalguard-rs：已触发保活限制".to_string(), body)
}

/// Format the notification title/body for a release event.
pub fn release_message() -> (String, String) {
    (
        "vitalguard-rs：保活限制已解除".to_string(),
        "系统压力已恢复，所有临时 cgroup 限制已还原。".to_string(),
    )
}

fn short_cgroup(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        format!("…/{}", parts[parts.len() - 2..].join("/"))
    }
}

/// Notify that limits were applied for a newly engaged survival step.
pub fn notify_engage(cfg: &NotifyConfig, step: &SurvivalStep, protected_count: usize) {
    if !cfg.enabled || !cfg.on_engage || !cfg.desktop {
        return;
    }
    let (title, body) = engage_message(step, protected_count);
    send_desktop(cfg, &title, &body, "normal", "dialog-warning");
}

/// Notify that limits were restored after pressure cleared.
pub fn notify_release(cfg: &NotifyConfig) {
    if !cfg.enabled || !cfg.on_release || !cfg.desktop {
        return;
    }
    let (title, body) = release_message();
    send_desktop(cfg, &title, &body, "low", "dialog-information");
}

fn send_desktop(cfg: &NotifyConfig, title: &str, body: &str, urgency: &str, icon: &str) {
    let targets = desktop_targets(cfg);
    if targets.is_empty() {
        debug!("no active desktop notification target found");
        return;
    }
    for target in targets {
        send_to_target(&target, title, body, urgency, icon);
    }
}

fn desktop_targets(cfg: &NotifyConfig) -> Vec<DesktopTarget> {
    let wanted = cfg.user.trim();
    if !wanted.is_empty() {
        let Some(uid) = username_to_uid(wanted) else {
            warn!(user = wanted, "notification target user not found");
            return Vec::new();
        };
        let bus = PathBuf::from(format!("/run/user/{uid}/bus"));
        if !bus.exists() {
            debug!(user = wanted, uid, "notification target has no session bus");
            return Vec::new();
        }
        return vec![DesktopTarget {
            user: wanted.to_string(),
            uid,
            bus,
        }];
    }

    let Ok(entries) = fs::read_dir("/run/user") else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for entry in entries.flatten() {
        let Ok(uid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if uid == 0 {
            continue;
        }
        let bus = entry.path().join("bus");
        if !bus.exists() {
            continue;
        }
        let Some(user) = uid_to_username(uid) else {
            continue;
        };
        targets.push(DesktopTarget { user, uid, bus });
    }
    targets.sort_by_key(|target| target.uid);
    targets
}

fn send_to_target(target: &DesktopTarget, title: &str, body: &str, urgency: &str, icon: &str) {
    let bus_address = format!("unix:path={}", target.bus.display());
    let runtime_dir = format!("/run/user/{}", target.uid);
    let output = Command::new("runuser")
        .arg("-u")
        .arg(&target.user)
        .arg("--")
        .arg("env")
        .arg(format!("DBUS_SESSION_BUS_ADDRESS={bus_address}"))
        .arg(format!("XDG_RUNTIME_DIR={runtime_dir}"))
        .arg("notify-send")
        .arg("--app-name")
        .arg("vitalguard-rs")
        .arg("--urgency")
        .arg(urgency)
        .arg("--icon")
        .arg(icon)
        .arg("--")
        .arg(title)
        .arg(body)
        .output();

    match output {
        Ok(output) if output.status.success() => {
            debug!(user = %target.user, "desktop notification sent");
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            debug!(
                user = %target.user,
                status = %output.status,
                stderr = %stderr.trim(),
                "desktop notification command failed (is notify-send/libnotify installed?)"
            );
        }
        Err(e) => {
            debug!(user = %target.user, error = %e, "failed to run notification command");
        }
    }
}

fn username_to_uid(name: &str) -> Option<u32> {
    let c_name = CString::new(name).ok()?;
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 16 * 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwnam_r(
            c_name.as_ptr(),
            &mut pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if rc == 0 && !result.is_null() {
        Some(pwd.pw_uid)
    } else {
        None
    }
}

fn uid_to_username(uid: u32) -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 16 * 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid as libc::uid_t,
            &mut pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
        Some(
            unsafe { CStr::from_ptr(pwd.pw_name) }
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SurvivalConfig;
    use crate::core::model::{CgroupPath, Snapshot};
    use crate::guard::survival::{SurvivalPolicy, SurvivalState};

    #[test]
    fn formats_engage_message_with_reasons_and_offenders() {
        let step = step_for_engage();
        let (title, body) = engage_message(&step, 3);
        assert!(title.contains("已触发保活限制"));
        assert!(body.contains("保护 3 个关键 cgroup"));
        assert!(body.contains("限制 2 个重负载 cgroup"));
        assert!(body.contains("mem_available="));
        assert!(body.contains("job.service"));
        assert!(body.contains("scan.service"));
    }

    #[test]
    fn formats_release_message() {
        let (title, body) = release_message();
        assert!(title.contains("已解除"));
        assert!(body.contains("已还原"));
    }

    #[test]
    fn shortens_long_cgroup_paths() {
        assert_eq!(
            short_cgroup("/user.slice/user-1000.slice/app.slice/job.service"),
            "…/app.slice/job.service"
        );
        assert_eq!(
            short_cgroup("/system.slice/ssh.service"),
            "/system.slice/ssh.service"
        );
    }

    #[test]
    fn missing_sender_binary_is_not_fatal() {
        // Targets discovery is pure filesystem lookup; invalid user must yield empty list.
        let cfg = NotifyConfig {
            user: "__vitalguard_no_such_user__".to_string(),
            ..NotifyConfig::default()
        };
        assert!(desktop_targets(&cfg).is_empty());
    }

    fn step_for_engage() -> SurvivalStep {
        let cfg = SurvivalConfig::default();
        let mut policy = SurvivalPolicy::new();
        let snap = Snapshot {
            collected_at_unix_ms: 0,
            interval_ms: 1000,
            psi: crate::core::model::PsiStats {
                some: crate::core::model::PsiLine {
                    avg10: 0.0,
                    avg60: 0.0,
                    avg300: 0.0,
                    total: 0,
                },
                full: crate::core::model::PsiLine {
                    avg10: 0.0,
                    avg60: 0.0,
                    avg300: 0.0,
                    total: 0,
                },
            },
            cpu_pressure: None,
            memory_pressure: None,
            memory: Some(crate::core::model::MemoryStats {
                total_kb: 700 * 1024,
                available_kb: 40 * 1024,
                free_kb: 0,
                dirty_kb: 0,
                writeback_kb: 0,
                swap_total_kb: 0,
                swap_free_kb: 0,
            }),
            writeback: None,
            devices: vec![],
            processes: vec![],
            cgroups: vec![
                crate::core::model::CgroupSample {
                    path: CgroupPath::new("/system.slice/job.service"),
                    read_bps: 10 << 20,
                    write_bps: 0,
                    members: vec![],
                    cpu_pct: Some(50.0),
                    memory_current: Some(100 << 20),
                },
                crate::core::model::CgroupSample {
                    path: CgroupPath::new("/system.slice/scan.service"),
                    read_bps: 10 << 20,
                    write_bps: 0,
                    members: vec![],
                    cpu_pct: Some(50.0),
                    memory_current: Some(100 << 20),
                },
            ],
        };
        let now = std::time::Instant::now();
        policy.step(&snap, &cfg, now, 2);
        let step = policy.step(&snap, &cfg, now + std::time::Duration::from_secs(1), 2);
        assert_eq!(step.state, SurvivalState::Active);
        step
    }
}
