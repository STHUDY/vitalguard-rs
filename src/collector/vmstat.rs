//! `/proc/vmstat` 写回相关计数器解析。

use std::collections::HashMap;

use super::ParseError;
use crate::core::model::WritebackStats;

/// Parse writeback telemetry from `/proc/vmstat`.
///
/// `nr_dirty` and `nr_writeback` are required; threshold counters are optional
/// because older kernels may not export them.
pub fn parse_vmstat(text: &str) -> Result<WritebackStats, ParseError> {
    let mut fields: HashMap<&str, u64> = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next() else {
            return Err(ParseError(format!("vmstat: malformed line `{line}`")));
        };
        if let Ok(parsed) = value.parse::<u64>() {
            fields.insert(key, parsed);
        }
    }

    let nr_dirty = fields
        .get("nr_dirty")
        .copied()
        .ok_or_else(|| ParseError("vmstat: missing nr_dirty".to_string()))?;
    let nr_writeback = fields
        .get("nr_writeback")
        .copied()
        .ok_or_else(|| ParseError("vmstat: missing nr_writeback".to_string()))?;

    Ok(WritebackStats {
        nr_dirty,
        nr_writeback,
        nr_dirty_threshold: fields.get("nr_dirty_threshold").copied(),
        nr_dirty_background_threshold: fields.get("nr_dirty_background_threshold").copied(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/vmstat.txt");

    #[test]
    fn parses_fixture() {
        let wb = parse_vmstat(FIXTURE).expect("vmstat fixture");
        assert_eq!(wb.nr_dirty, 12_345);
        assert_eq!(wb.nr_writeback, 678);
        assert_eq!(wb.nr_dirty_threshold, Some(100_000));
        assert_eq!(wb.nr_dirty_background_threshold, Some(50_000));
    }

    #[test]
    fn optional_thresholds_may_be_absent() {
        let wb = parse_vmstat("nr_dirty 1\nnr_writeback 2\n").expect("minimal vmstat");
        assert_eq!(wb.nr_dirty, 1);
        assert_eq!(wb.nr_writeback, 2);
        assert_eq!(wb.nr_dirty_threshold, None);
        assert_eq!(wb.nr_dirty_background_threshold, None);
    }

    #[test]
    fn rejects_missing_required_fields() {
        assert!(parse_vmstat("nr_dirty 1\n").is_err());
        assert!(parse_vmstat("nr_writeback 2\n").is_err());
        assert!(parse_vmstat("").is_err());
        assert!(parse_vmstat("nr_dirty\n").is_err());
    }
}
