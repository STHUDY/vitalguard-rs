//! PSI（`/proc/pressure/{io,cpu,memory}`）文本解析。

use super::ParseError;
use crate::core::model::{PsiLine, PsiStats};

/// Parse `/proc/pressure/io`.
///
/// Expected format:
/// ```text
/// some avg10=0.05 avg60=0.08 avg300=1.75 total=38432514
/// full avg10=0.05 avg60=0.06 avg300=1.48 total=33228883
/// ```
pub fn parse_psi(text: &str) -> Result<PsiStats, ParseError> {
    let mut some = None;
    let mut full = None;

    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let kind = tokens
            .next()
            .ok_or_else(|| ParseError(format!("line {}: empty PSI line", line_no + 1)))?;

        let mut avg10 = None;
        let mut avg60 = None;
        let mut avg300 = None;
        let mut total = None;

        for token in tokens {
            let (key, value) = token.split_once('=').ok_or_else(|| {
                ParseError(format!(
                    "line {}: malformed PSI field `{token}` (expected key=value)",
                    line_no + 1
                ))
            })?;
            match key {
                "avg10" => avg10 = Some(parse_f64(value, line_no + 1, key)?),
                "avg60" => avg60 = Some(parse_f64(value, line_no + 1, key)?),
                "avg300" => avg300 = Some(parse_f64(value, line_no + 1, key)?),
                "total" => total = Some(parse_u64(value, line_no + 1, key)?),
                // Forward-compatible: ignore unknown future fields.
                _ => {}
            }
        }

        let parsed = PsiLine {
            avg10: avg10.ok_or_else(|| missing_field(line_no + 1, kind, "avg10"))?,
            avg60: avg60.ok_or_else(|| missing_field(line_no + 1, kind, "avg60"))?,
            avg300: avg300.ok_or_else(|| missing_field(line_no + 1, kind, "avg300"))?,
            total: total.ok_or_else(|| missing_field(line_no + 1, kind, "total"))?,
        };

        match kind {
            "some" => some = Some(parsed),
            "full" => full = Some(parsed),
            other => {
                return Err(ParseError(format!(
                    "line {}: unexpected PSI line kind `{other}`",
                    line_no + 1
                )));
            }
        }
    }

    Ok(PsiStats {
        some: some.ok_or_else(|| ParseError("missing `some` PSI line".to_string()))?,
        full: full.ok_or_else(|| ParseError("missing `full` PSI line".to_string()))?,
    })
}

fn parse_f64(value: &str, line: usize, key: &str) -> Result<f64, ParseError> {
    let v = value
        .parse::<f64>()
        .map_err(|_| ParseError(format!("line {line}: invalid {key} value `{value}`")))?;
    if !v.is_finite() || v < 0.0 {
        return Err(ParseError(format!(
            "line {line}: invalid {key} value `{value}`"
        )));
    }
    Ok(v)
}

fn parse_u64(value: &str, line: usize, key: &str) -> Result<u64, ParseError> {
    value
        .parse::<u64>()
        .map_err(|_| ParseError(format!("line {line}: invalid {key} value `{value}`")))
}

fn missing_field(line: usize, kind: &str, field: &str) -> ParseError {
    ParseError(format!("line {line}: `{kind}` line is missing `{field}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/psi_io.txt");

    #[test]
    fn parses_fixture() {
        let stats = parse_psi(FIXTURE).expect("fixture should parse");
        assert!((stats.some.avg10 - 0.05).abs() < 1e-9);
        assert!((stats.some.avg60 - 0.08).abs() < 1e-9);
        assert!((stats.some.avg300 - 1.75).abs() < 1e-9);
        assert_eq!(stats.some.total, 38_432_514);
        assert!((stats.full.avg10 - 0.05).abs() < 1e-9);
        assert_eq!(stats.full.total, 33_228_883);
    }

    #[test]
    fn parses_high_pressure_and_blank_lines() {
        let stats = parse_psi(
            "\nfull avg10=22.50 avg60=18.00 avg300=9.25 total=42\n\nsome avg10=31.00 avg60=20.00 avg300=10.00 total=99\n",
        )
        .expect("lines in any order should parse");
        assert!((stats.some.avg10 - 31.0).abs() < 1e-9);
        assert!((stats.full.avg10 - 22.5).abs() < 1e-9);
    }

    #[test]
    fn rejects_missing_full_line() {
        let err = parse_psi("some avg10=1 avg60=2 avg300=3 total=4\n").unwrap_err();
        assert!(err.0.contains("missing `full`"), "unexpected: {err}");
    }

    #[test]
    fn rejects_missing_field() {
        let err =
            parse_psi("some avg10=1 avg60=2 total=4\nfull avg10=1 avg60=2 avg300=3 total=4\n")
                .unwrap_err();
        assert!(err.0.contains("avg300"), "unexpected: {err}");
    }

    #[test]
    fn rejects_invalid_number() {
        assert!(
            parse_psi(
                "some avg10=abc avg60=2 avg300=3 total=4\nfull avg10=1 avg60=2 avg300=3 total=4\n"
            )
            .is_err()
        );
        assert!(
            parse_psi(
                "some avg10=-1 avg60=2 avg300=3 total=4\nfull avg10=1 avg60=2 avg300=3 total=4\n"
            )
            .is_err()
        );
        assert!(
            parse_psi(
                "some avg10=1 avg60=2 avg300=3 total=NaN\nfull avg10=1 avg60=2 avg300=3 total=4\n"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_malformed_token_and_unknown_kind() {
        assert!(
            parse_psi(
                "some avg10 avg60=2 avg300=3 total=4\nfull avg10=1 avg60=2 avg300=3 total=4\n"
            )
            .is_err()
        );
        assert!(parse_psi("other avg10=1 avg60=2 avg300=3 total=4\n").is_err());
        assert!(parse_psi("").is_err());
    }

    #[test]
    fn ignores_unknown_fields() {
        let stats = parse_psi(
            "some avg10=1 avg60=2 avg300=3 total=4 extra=5\nfull avg10=1 avg60=2 avg300=3 total=4\n",
        )
        .expect("unknown fields should be ignored");
        assert_eq!(stats.some.total, 4);
    }
}
