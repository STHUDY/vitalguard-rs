use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Per-user notification settings stored in `~/.config/vitalguard-rs/setting.json`.
///
/// This is the same file read by `vitalguard-rs` daemon through `notify.rs`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default)]
pub struct NotifySettings {
    pub enabled: bool,
    pub desktop: bool,
    pub on_engage: bool,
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
    /// Settings shown when the file does not exist yet: notifications stay off
    /// until the user explicitly enables them and saves the file.
    pub fn when_missing() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SettingsFile {
    notify: NotifySettings,
}

#[derive(Debug, Clone)]
pub struct LoadedSettings {
    pub path: PathBuf,
    pub exists: bool,
    pub settings: NotifySettings,
    pub error: Option<String>,
}

pub fn setting_path() -> PathBuf {
    if let Some(path) = env::var_os("VITALGUARD_USER_SETTING") {
        return PathBuf::from(path);
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config/vitalguard-rs/setting.json")
}

pub fn load() -> LoadedSettings {
    let path = setting_path();
    load_from(&path)
}

pub fn load_from(path: &Path) -> LoadedSettings {
    if !path.is_file() {
        return LoadedSettings {
            path: path.to_path_buf(),
            exists: false,
            settings: NotifySettings::when_missing(),
            error: None,
        };
    }
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<SettingsFile>(&text) {
            Ok(file) => LoadedSettings {
                path: path.to_path_buf(),
                exists: true,
                settings: file.notify,
                error: None,
            },
            Err(e) => LoadedSettings {
                path: path.to_path_buf(),
                exists: true,
                settings: NotifySettings::when_missing(),
                error: Some(format!("setting.json 解析失败：{e}")),
            },
        },
        Err(e) => LoadedSettings {
            path: path.to_path_buf(),
            exists: true,
            settings: NotifySettings::when_missing(),
            error: Some(format!("读取 setting.json 失败：{e}")),
        },
    }
}

pub fn save(settings: &NotifySettings) -> Result<PathBuf, String> {
    let path = setting_path();
    save_to(&path, settings)?;
    Ok(path)
}

pub fn save_to(path: &Path, settings: &NotifySettings) -> Result<(), String> {
    let mut root: Map<String, Value> = if path.is_file() {
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default(),
            Err(_) => Map::new(),
        }
    } else {
        Map::new()
    };

    let mut notify = root
        .get("notify")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    notify.insert("enabled".to_string(), json!(settings.enabled));
    notify.insert("desktop".to_string(), json!(settings.desktop));
    notify.insert("on_engage".to_string(), json!(settings.on_engage));
    notify.insert("on_release".to_string(), json!(settings.on_release));
    root.insert("notify".to_string(), Value::Object(notify));

    let content = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("序列化 setting.json 失败：{e}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录 {} 失败：{e}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    file.write_all(content.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("替换 {} 失败：{e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_file(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "vitalguard-rs-gui-setting-{label}-{}-{id}.json",
            std::process::id()
        ))
    }

    #[test]
    fn missing_file_disables_notifications() {
        let path = temp_file("missing");
        let loaded = load_from(&path);
        assert!(!loaded.exists);
        assert!(!loaded.settings.enabled);
        assert!(loaded.error.is_none());
    }

    #[test]
    fn saves_and_loads_setting_preserving_unknown_fields() {
        let path = temp_file("save");
        fs::write(
            &path,
            r#"{"keep": true, "notify": {"enabled": false, "extra": 1}}"#,
        )
        .unwrap();
        let settings = NotifySettings {
            enabled: true,
            desktop: false,
            on_engage: true,
            on_release: false,
        };
        save_to(&path, &settings).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["keep"], true);
        assert_eq!(value["notify"]["extra"], 1);
        assert_eq!(value["notify"]["enabled"], true);
        let loaded = load_from(&path);
        assert!(loaded.exists);
        assert_eq!(loaded.settings.enabled, settings.enabled);
        assert_eq!(loaded.settings.desktop, settings.desktop);
        assert_eq!(loaded.settings.on_engage, settings.on_engage);
        assert_eq!(loaded.settings.on_release, settings.on_release);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn invalid_json_reports_error() {
        let path = temp_file("invalid");
        fs::write(&path, "{bad json").unwrap();
        let loaded = load_from(&path);
        assert!(loaded.exists);
        assert!(loaded.error.is_some());
        assert!(!loaded.settings.enabled);
        let _ = fs::remove_file(&path);
    }
}
