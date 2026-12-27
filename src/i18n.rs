//! Lightweight language-pack based i18n for user-facing CLI output.
//!
//! Language selection order:
//! 1. CLI `--lang <LANG>`
//! 2. config `[general].language` (unless `"auto"`)
//! 3. environment: `LC_ALL` > `LC_MESSAGES` > `LANG`
//! 4. fallback `"en"`
//!
//! Packs are TOML files (`<lang>.toml`) loaded from (in order):
//! `$VITALGUARD_LOCALE_DIR`, `/usr/share/vitalguard-rs/locales`,
//! `<prefix>/share/vitalguard-rs/locales` next to the executable, `./locales`,
//! and the compile-time repository `locales/` directory.
//! Missing keys/languages fall back to the built-in English pack.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

const EMBEDDED_EN: &str = include_str!("../locales/en.toml");

#[derive(Debug, Deserialize, Default)]
struct LangPack {
    #[serde(default)]
    meta: BTreeMap<String, String>,
    #[serde(default)]
    strings: BTreeMap<String, String>,
}

/// Loaded language pack plus English fallback.
#[derive(Debug, Clone)]
pub struct I18n {
    lang: String,
    strings: BTreeMap<String, String>,
    fallback: BTreeMap<String, String>,
}

impl I18n {
    /// Load using explicit `--lang`, config `[general].language` (`"auto"` =
    /// detect from environment) and OS locale environment variables.
    pub fn detect(explicit: Option<&str>, config_language: &str) -> Self {
        let requested = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
            Some(lang) if !lang.eq_ignore_ascii_case("auto") => Some(lang.to_string()),
            _ => {
                let cfg = config_language.trim();
                if cfg.is_empty() || cfg.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(cfg.to_string())
                }
            }
        };
        let raw = requested.unwrap_or_else(env_language);
        let normalized = normalize_locale(&raw);
        Self::load(&normalized)
    }

    /// Load a normalized language code (`en`, `zh-CN`, ...) with fallback to English.
    pub fn load(lang: &str) -> Self {
        let fallback = load_pack("en")
            .or_else(|| parse_pack(EMBEDDED_EN))
            .unwrap_or_default();
        let normalized = normalize_locale(lang);
        let base = normalized.split('-').next().unwrap_or("en");

        let mut candidates = vec![normalized.clone(), base.to_string()];
        if base == "zh" {
            // We currently ship Simplified Chinese; Traditional Chinese locales fall back to it.
            candidates.push("zh-CN".to_string());
        }
        candidates.push("en".to_string());

        for candidate in candidates {
            if let Some(pack) = load_pack(&candidate) {
                let effective =
                    if candidate == "en" && normalized != "en" && candidate != normalized {
                        // Requested language unavailable: behave as English pack.
                        "en".to_string()
                    } else {
                        candidate
                    };
                return Self {
                    lang: effective,
                    strings: pack,
                    fallback,
                };
            }
        }
        Self {
            lang: "en".to_string(),
            strings: BTreeMap::new(),
            fallback,
        }
    }

    /// Effective loaded language code (after fallback).
    pub fn language(&self) -> &str {
        &self.lang
    }

    /// Translate a key; falls back to English string, then to the key itself.
    pub fn t(&self, key: &'static str) -> &str {
        self.strings
            .get(key)
            .or_else(|| self.fallback.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }
}

/// OS locale from environment, honouring POSIX precedence.
pub fn env_language() -> String {
    detect_from_env_values(
        env::var("LC_ALL").ok().as_deref(),
        env::var("LC_MESSAGES").ok().as_deref(),
        env::var("LANG").ok().as_deref(),
    )
}

/// Pure helper for tests: apply POSIX precedence `LC_ALL > LC_MESSAGES > LANG`.
pub fn detect_from_env_values(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> String {
    for value in [lc_all, lc_messages, lang].into_iter().flatten() {
        let value = value.trim();
        if !value.is_empty() && value != "C" && value != "POSIX" {
            return value.to_string();
        }
    }
    "en".to_string()
}

/// Normalize a POSIX locale (`zh_CN.UTF-8`, `zh_TW.Big5`, `en_US.UTF-8@euro`)
/// to a language-pack code (`zh-CN`, `zh-TW`, `en`, ...).
pub fn normalize_locale(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("C") || raw.eq_ignore_ascii_case("POSIX") {
        return "en".to_string();
    }
    let without_codeset = raw
        .split_once('.')
        .map(|(head, _)| head)
        .unwrap_or(raw)
        .split('@')
        .next()
        .unwrap_or(raw);
    let mut parts = without_codeset.split(['_', '-']);
    let language = parts.next().unwrap_or("en").to_ascii_lowercase();
    if language.is_empty() || language == "c" || language == "posix" {
        return "en".to_string();
    }
    let region = parts.next().map(|r| r.to_ascii_uppercase());
    match region.as_deref() {
        Some("CN") | None if language == "zh" => "zh-CN".to_string(),
        Some("SG") if language == "zh" => "zh-CN".to_string(),
        Some("TW") | Some("HK") | Some("MO") if language == "zh" => "zh-TW".to_string(),
        _ => language,
    }
}

/// Candidate directories for `*.toml` language packs.
fn locale_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = env::var("VITALGUARD_LOCALE_DIR")
        && !dir.trim().is_empty()
    {
        dirs.push(PathBuf::from(dir));
    }
    dirs.push(PathBuf::from("/usr/share/vitalguard-rs/locales"));
    if let Ok(exe) = env::current_exe()
        && let Some(prefix) = exe.parent().and_then(|p| p.parent())
    {
        dirs.push(prefix.join("share/vitalguard-rs/locales"));
    }
    dirs.push(PathBuf::from("locales"));
    dirs.push(PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/locales"
    )));
    dirs
}

fn load_pack(lang: &str) -> Option<BTreeMap<String, String>> {
    for dir in locale_dirs() {
        let path = dir.join(format!("{lang}.toml"));
        if path.is_file()
            && let Ok(text) = fs::read_to_string(&path)
            && let Some(pack) = parse_pack(&text)
        {
            return Some(pack);
        }
    }
    None
}

fn parse_pack(text: &str) -> Option<BTreeMap<String, String>> {
    let pack: LangPack = toml::from_str(text).ok()?;
    let _ = pack.meta;
    Some(pack.strings)
}

/// Test helper: load a language pack from an explicit directory only.
pub fn load_pack_from_dir(dir: &Path, lang: &str) -> Option<BTreeMap<String, String>> {
    let path = dir.join(format!("{lang}.toml"));
    let text = fs::read_to_string(path).ok()?;
    parse_pack(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_locales() {
        assert_eq!(normalize_locale("zh_CN.UTF-8"), "zh-CN");
        assert_eq!(normalize_locale("zh_SG.UTF-8"), "zh-CN");
        assert_eq!(normalize_locale("zh_TW.Big5"), "zh-TW");
        assert_eq!(normalize_locale("zh_HK.UTF-8"), "zh-TW");
        assert_eq!(normalize_locale("zh"), "zh-CN");
        assert_eq!(normalize_locale("en_US.UTF-8"), "en");
        assert_eq!(normalize_locale("de_DE.UTF-8@euro"), "de");
        assert_eq!(normalize_locale("C"), "en");
        assert_eq!(normalize_locale("POSIX"), "en");
        assert_eq!(normalize_locale(""), "en");
    }

    #[test]
    fn env_precedence_is_posix() {
        assert_eq!(
            detect_from_env_values(
                Some("zh_CN.UTF-8"),
                Some("en_US.UTF-8"),
                Some("en_GB.UTF-8")
            ),
            "zh_CN.UTF-8"
        );
        assert_eq!(
            detect_from_env_values(Some(""), Some("zh_TW.UTF-8"), Some("en_GB.UTF-8")),
            "zh_TW.UTF-8"
        );
        assert_eq!(
            detect_from_env_values(None, None, Some("zh_CN.UTF-8")),
            "zh_CN.UTF-8"
        );
        assert_eq!(detect_from_env_values(Some("C"), Some("POSIX"), None), "en");
    }

    #[test]
    fn shipped_packs_have_matching_keys_and_translate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let en = load_pack_from_dir(&root, "en").expect("en pack");
        let zh = load_pack_from_dir(&root, "zh-CN").expect("zh-CN pack");
        for key in en.keys() {
            assert!(zh.contains_key(key), "zh-CN pack missing key {key}");
        }
        let en_about = en.get("cli.about").unwrap();
        let zh_about = zh.get("cli.about").unwrap();
        assert_ne!(en_about, zh_about);

        let i18n = I18n::load("zh-CN");
        assert_eq!(i18n.language(), "zh-CN");
        assert_eq!(i18n.t("cli.about"), zh_about.as_str());
    }

    #[test]
    fn unknown_language_falls_back_to_english() {
        let i18n = I18n::load("xx-YY");
        assert_eq!(i18n.language(), "en");
        let en = load_pack_from_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("locales"), "en")
            .unwrap();
        assert_eq!(i18n.t("status.title"), en["status.title"].as_str());
        assert_eq!(i18n.t("no.such.key"), "no.such.key");
    }

    #[test]
    fn zh_tw_falls_back_to_simplified_chinese_pack() {
        let i18n = I18n::load("zh-TW");
        assert_eq!(i18n.language(), "zh-CN");
        assert!(i18n.t("cli.about").contains("保活"));
    }

    #[test]
    fn explicit_and_config_selection() {
        // Explicit wins over config.
        let i18n = I18n::detect(Some("en"), "zh-CN");
        assert_eq!(i18n.language(), "en");
        let i18n = I18n::detect(None, "zh-CN");
        assert_eq!(i18n.language(), "zh-CN");
        // "auto" falls back to environment detection; force unknown env via pure helper tested above.
        let i18n = I18n::detect(Some("auto"), "en");
        assert!(i18n.language() == "en" || i18n.language() == "zh-CN");
    }
}
