//! `/proc/meminfo` 解析：MemAvailable / Dirty / Writeback / Swap 等。

use super::ParseError;
use crate::core::model::MemoryStats;
use std::collections::HashMap;

/// Parse the subset of `/proc/meminfo` needed by the survival guard.
pub fn parse_meminfo(text: &str) -> Result<MemoryStats, ParseError> {
    let mut fields: HashMap<&str, u64> = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(value) = rest.split_whitespace().next() else {
            continue;
        };
        if let Ok(parsed) = value.parse::<u64>() {
            fields.insert(key, parsed);
        }
    }

    let total_kb = fields
        .get("MemTotal")
        .copied()
        .ok_or_else(|| ParseError("meminfo: missing MemTotal".to_string()))?;
    let available_kb = fields
        .get("MemAvailable")
        .copied()
        .ok_or_else(|| ParseError("meminfo: missing MemAvailable".to_string()))?;

    Ok(MemoryStats {
        total_kb,
        available_kb,
        free_kb: fields.get("MemFree").copied().unwrap_or(0),
        dirty_kb: fields.get("Dirty").copied().unwrap_or(0),
        writeback_kb: fields.get("Writeback").copied().unwrap_or(0),
        swap_total_kb: fields.get("SwapTotal").copied().unwrap_or(0),
        swap_free_kb: fields.get("SwapFree").copied().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/meminfo.txt");

    #[test]
    fn parses_fixture() {
        let m = parse_meminfo(FIXTURE).expect("meminfo fixture");
        assert_eq!(m.total_kb, 718_640);
        assert_eq!(m.available_kb, 161_304);
        assert_eq!(m.free_kb, 77_876);
        assert_eq!(m.dirty_kb, 780);
        assert_eq!(m.writeback_kb, 0);
        assert_eq!(m.swap_total_kb, 1_408_912);
        assert_eq!(m.swap_free_kb, 1_369_744);
    }

    #[test]
    fn rejects_missing_required_lines() {
        assert!(parse_meminfo("MemFree: 10 kB\n").is_err());
        assert!(parse_meminfo("MemTotal: 10 kB\n").is_err());
        assert!(parse_meminfo("").is_err());
    }

    #[test]
    fn optional_fields_default_to_zero() {
        let m = parse_meminfo("MemTotal: 100 kB\nMemAvailable: 50 kB\n").expect("minimal meminfo");
        assert_eq!(m.total_kb, 100);
        assert_eq!(m.available_kb, 50);
        assert_eq!(m.dirty_kb, 0);
        assert_eq!(m.swap_total_kb, 0);
    }
}
