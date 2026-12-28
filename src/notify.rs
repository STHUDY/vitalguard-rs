//! Desktop notifications for survival-guard limit events.
//!
//! Notification preferences are **per-user** and live in the user's
//! `setting.json` (`~/.config/vitalguard-rs/setting.json`). The root daemon
//! only reads boolean flags from that file; it never executes commands from
//! user-writable files.
//!
//! The daemon runs as root, so `notify-send` is executed as the target desktop
//! user via `runuser` with that user's session bus address.

use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use tracing::{debug, warn};

use crate::guard::survival::SurvivalStep;

/// Per-user settings loaded from `~/.config/vitalguard-rs/setting.json`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct UserSettings {
    pub notify: NotifySettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NotifySettings {
    /// Whether the user wants notifications at all. Defaults to `true` when a
    /// setting.json exists; a missing/invalid file disables notifications.
    pub enabled: bool,
    /// Use `notify-send` desktop notifications.
    pub desktop: bool,
    /// Notify when limits are applied (entering survival mode).
    pub on_engage: bool,
    /// Notify when pressure clears and limits are restored.
    pub on_release: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            desktop: true,
            on_engage: true,
            on_release: true,
        }
    }
}

impl NotifySettings {
    pub fn allows_engage(&self) -> bool {
        self.enabled && self.desktop && self.on_engage
    }

    pub fn allows_release(&self) -> bool {
        self.enabled && self.desktop && self.on_release
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UserInfo {
    name: String,
    uid: u32,
    home: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopTarget {
    user: String,
    uid: u32,
    bus: PathBuf,
    home: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotifyEvent {
    Engage,
    Release,
}

/// Path to the per-user settings file inside a home directory.
pub fn setting_path_for_home(home: &Path) -> PathBuf {
    home.join(".config/vitalguard-rs/setting.json")
}

/// Load a user's `setting.json`; missing or invalid files disable notifications.
pub fn load_user_settings(path: &Path) -> Option<UserSettings> {
    if !path.is_file() {
        return None;
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "failed to read user setting.json");
            return None;
        }
    };
    match serde_json::from_str::<UserSettings>(&text) {
        Ok(settings) => Some(settings),
        Err(e) => {
            warn!(path = %path.display(), error = %e, "invalid user setting.json; notifications disabled for this user");
            None
        }
    }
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
        let names: Vec<String> = step.offenders.iter().take(4).map(offender_label).collect();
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

/// Longest object/cgroup label shown verbatim in a notification.
const MAX_OBJECT_LABEL_CHARS: usize = 32;
/// Longest process-name label shown before truncating with an ellipsis.
const MAX_PROCESS_LABEL_CHARS: usize = 20;

/// Human-readable one-line label for an offender.
///
/// Short cgroup labels are kept as before. When the cgroup path is long
/// (common for systemd app scopes with escaped unit names), prefer the
/// process name(s) running inside it. If the process label itself is still
/// too long, truncate it with `…` and append how many processes it covers.
fn offender_label(offender: &crate::guard::survival::OffenderSpec) -> String {
    let cgroup_label = short_cgroup(offender.cgroup.as_str());
    if cgroup_label.chars().count() <= MAX_OBJECT_LABEL_CHARS {
        return cgroup_label;
    }
    if offender.process_names.is_empty() {
        return truncate_with_ellipsis(&cgroup_label, MAX_OBJECT_LABEL_CHARS);
    }
    let process_label = offender.process_names.join("、");
    if process_label.chars().count() <= MAX_PROCESS_LABEL_CHARS {
        return process_label;
    }
    let truncated = truncate_with_ellipsis(&process_label, MAX_PROCESS_LABEL_CHARS);
    let count = offender.process_count.max(1);
    format!("{truncated}（{count} 个进程）")
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn short_cgroup(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        format!("…/{}", parts[parts.len() - 2..].join("/"))
    }
}

/// Notify each active desktop user whose `setting.json` allows engage notices.
pub fn notify_engage(step: &SurvivalStep, protected_count: usize) {
    let (title, body) = engage_message(step, protected_count);
    send_desktop(
        &title,
        &body,
        "normal",
        "dialog-warning",
        NotifyEvent::Engage,
    );
}

/// Notify each active desktop user whose `setting.json` allows release notices.
pub fn notify_release() {
    let (title, body) = release_message();
    send_desktop(
        &title,
        &body,
        "low",
        "dialog-information",
        NotifyEvent::Release,
    );
}

fn send_desktop(title: &str, body: &str, urgency: &str, icon: &str, event: NotifyEvent) {
    let targets = desktop_targets();
    if targets.is_empty() {
        debug!("no active desktop notification target found");
        return;
    }
    for target in targets {
        let settings_path = setting_path_for_home(&target.home);
        let Some(settings) = load_user_settings(&settings_path) else {
            debug!(user = %target.user, path = %settings_path.display(), "no user setting.json; skipping notification");
            continue;
        };
        let allowed = match event {
            NotifyEvent::Engage => settings.notify.allows_engage(),
            NotifyEvent::Release => settings.notify.allows_release(),
        };
        if !allowed {
            debug!(user = %target.user, "notification disabled by user setting.json");
            continue;
        }
        send_to_target(&target, title, body, urgency, icon);
    }
}

fn desktop_targets() -> Vec<DesktopTarget> {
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
        let Some(info) = user_info_by_uid(uid) else {
            continue;
        };
        targets.push(DesktopTarget {
            user: info.name,
            uid,
            bus,
            home: info.home,
        });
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

fn user_info_from_pwd(pwd: &libc::passwd) -> Option<UserInfo> {
    if pwd.pw_name.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    let name = unsafe { CStr::from_ptr(pwd.pw_name) }
        .to_string_lossy()
        .into_owned();
    let home = unsafe { CStr::from_ptr(pwd.pw_dir) }
        .to_string_lossy()
        .into_owned();
    Some(UserInfo {
        name,
        uid: pwd.pw_uid,
        home: PathBuf::from(home),
    })
}

fn user_info_by_uid(uid: u32) -> Option<UserInfo> {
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
    if rc == 0 && !result.is_null() {
        user_info_from_pwd(&pwd)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SurvivalConfig;
    use crate::core::model::{CgroupPath, Snapshot};
    use crate::guard::survival::{OffenderSpec, SurvivalPolicy, SurvivalState};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_home(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "vitalguard-rs-setting-{label}-{}-{id}",
            std::process::id()
        ))
    }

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
    fn missing_or_invalid_user_setting_disables_notifications() {
        let home = temp_home("missing");
        let path = setting_path_for_home(&home);
        assert!(load_user_settings(&path).is_none());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{not json").unwrap();
        assert!(load_user_settings(&path).is_none());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn user_setting_json_controls_notification_flags() {
        let home = temp_home("parse");
        let path = setting_path_for_home(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        fs::write(
            &path,
            r#"{"notify":{"enabled":true,"desktop":true,"on_engage":true,"on_release":false}}"#,
        )
        .unwrap();
        let settings = load_user_settings(&path).expect("settings");
        assert!(settings.notify.allows_engage());
        assert!(!settings.notify.allows_release());

        fs::write(&path, r#"{"notify":{"enabled":false}}"#).unwrap();
        let settings = load_user_settings(&path).expect("settings");
        assert!(!settings.notify.allows_engage());
        assert!(!settings.notify.allows_release());

        fs::write(&path, r#"{"notify":{"on_engage":false}}"#).unwrap();
        let settings = load_user_settings(&path).expect("settings");
        assert!(!settings.notify.allows_engage());
        assert!(settings.notify.allows_release());

        let _ = fs::remove_dir_all(&home);
    }

    fn offender(cgroup: &str, process_names: &[&str], process_count: usize) -> OffenderSpec {
        OffenderSpec {
            cgroup: CgroupPath::new(cgroup),
            cpu_quota_usec: 50_000,
            cpu_period_usec: 100_000,
            cpu_weight: 10,
            memory_high_bytes: 256 << 20,
            memory_max_bytes: None,
            io: None,
            process_names: process_names
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            process_count,
            memory_current_bytes: 0,
        }
    }

    #[test]
    fn long_object_label_uses_process_name() {
        let long_cgroup = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-ai.opencode.desktop@c6c307d3361b410b8e4e05c79d57b9f.service";
        let label = offender_label(&offender(long_cgroup, &["opencode"], 1));
        assert_eq!(label, "opencode");
        assert!(!label.contains("service"));

        let short = offender_label(&offender("/system.slice/job.service", &["job"], 1));
        assert_eq!(short, "/system.slice/job.service");
    }

    #[test]
    fn long_process_label_is_truncated_and_reports_process_count() {
        let long_cgroup = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-very-long-unit-name.service";
        let label = offender_label(&offender(
            long_cgroup,
            &["verylongprocessnamealpha", "verylongprocessnamebeta"],
            7,
        ));
        assert!(label.starts_with("verylongprocessname…"), "label={label}");
        assert!(label.ends_with("（7 个进程）"), "label={label}");
        assert!(label.chars().count() <= MAX_PROCESS_LABEL_CHARS + "（7 个进程）".chars().count());

        let single_long =
            offender_label(&offender(long_cgroup, &["averyveryverylongprocessname"], 1));
        assert!(single_long.ends_with("（1 个进程）"), "label={single_long}");
    }

    #[test]
    fn long_cgroup_without_process_names_is_still_bounded() {
        let long_cgroup = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-ai.opencode.desktop@c6c307d3361b410b8e4e05c79d57b9f.service";
        let label = offender_label(&offender(long_cgroup, &[], 0));
        assert!(label.ends_with('…'), "label={label}");
        assert!(label.chars().count() <= MAX_OBJECT_LABEL_CHARS);
    }

    #[test]
    fn engage_message_uses_process_name_for_long_offenders() {
        let mut step = step_for_engage();
        step.offenders = vec![offender(
            "/user.slice/user-1000.slice/user@1000.service/app.slice/app-ai.opencode.desktop@c6c307d3361b410b8e4e05c79d57b9f.service",
            &["opencode"],
            2,
        )];
        let (_, body) = engage_message(&step, 3);
        assert!(body.contains("限制对象：opencode"), "body={body}");
        assert!(!body.contains("c6c307d"), "body={body}");
    }

    fn step_for_engage() -> SurvivalStep {
        let cfg = SurvivalConfig {
            dynamic_max_offenders: false,
            ..SurvivalConfig::default()
        };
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
