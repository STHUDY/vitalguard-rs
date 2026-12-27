//! `/proc/<pid>/{stat,io,cgroup,cmdline}` 解析与读取。

use std::fs;
use std::io;

use super::ParseError;
use crate::core::model::CgroupPath;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStat {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub starttime: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcIo {
    pub rchar: u64,
    pub wchar: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// Parse `/proc/<pid>/stat`.
///
/// The `comm` field is wrapped in parentheses and may itself contain spaces or
/// parentheses, so we anchor on the first `(` and the last `)`.
pub fn parse_stat(text: &str) -> Result<ProcStat, ParseError> {
    let first_paren = text
        .find('(')
        .ok_or_else(|| ParseError("stat: missing `(`".to_string()))?;
    let last_paren = text
        .rfind(')')
        .ok_or_else(|| ParseError("stat: missing `)`".to_string()))?;
    if last_paren <= first_paren {
        return Err(ParseError("stat: malformed comm field".to_string()));
    }

    let pid = text[..first_paren]
        .trim()
        .parse::<u32>()
        .map_err(|_| ParseError("stat: invalid pid".to_string()))?;
    let comm = text[first_paren + 1..last_paren].to_string();
    let rest = text[last_paren + 1..].trim_start();

    let tokens: Vec<&str> = rest.split_whitespace().collect();
    // After the comm field, token 0 is field 3 (`state`), so field 22
    // (`starttime`) is at index 22 - 3 = 19.
    if tokens.len() <= 19 {
        return Err(ParseError(format!(
            "stat: expected at least 20 fields after comm, got {}",
            tokens.len()
        )));
    }
    let state = tokens[0]
        .chars()
        .next()
        .ok_or_else(|| ParseError("stat: empty state field".to_string()))?;
    let starttime = tokens[19]
        .parse::<u64>()
        .map_err(|_| ParseError(format!("stat: invalid starttime `{}`", tokens[19])))?;

    Ok(ProcStat {
        pid,
        comm,
        state,
        starttime,
    })
}

/// Parse `/proc/<pid>/io` (`read_bytes` and `write_bytes` are required).
pub fn parse_io(text: &str) -> Result<ProcIo, ParseError> {
    let mut io = ProcIo::default();
    let mut saw_read_bytes = false;
    let mut saw_write_bytes = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| ParseError(format!("io: malformed line `{line}`")))?;
        let value = value.trim();
        let parsed = value
            .parse::<u64>()
            .map_err(|_| ParseError(format!("io: invalid value `{value}` for `{key}`")))?;
        match key.trim() {
            "rchar" => io.rchar = parsed,
            "wchar" => io.wchar = parsed,
            "read_bytes" => {
                io.read_bytes = parsed;
                saw_read_bytes = true;
            }
            "write_bytes" => {
                io.write_bytes = parsed;
                saw_write_bytes = true;
            }
            // syscr, syscw, cancelled_write_bytes, etc.
            _ => {}
        }
    }

    if !saw_read_bytes {
        return Err(ParseError("io: missing read_bytes".to_string()));
    }
    if !saw_write_bytes {
        return Err(ParseError("io: missing write_bytes".to_string()));
    }
    Ok(io)
}

/// Parse `/proc/<pid>/cgroup`, returning the cgroup v2 path.
pub fn parse_cgroup(text: &str) -> Result<CgroupPath, ParseError> {
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(path) = line.strip_prefix("0::") {
            if !path.starts_with('/') {
                return Err(ParseError(format!("cgroup: path `{path}` is not absolute")));
            }
            return Ok(CgroupPath::new(path));
        }
    }
    Err(ParseError(
        "cgroup: no cgroup v2 entry (`0::/...`) found; cgroup v1 is not supported".to_string(),
    ))
}

/// 读取并解析 `/proc/<pid>/stat`。
pub fn read_stat(pid: u32) -> io::Result<ProcStat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_stat(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// 读取并解析 `/proc/<pid>/io`。
pub fn read_io(pid: u32) -> io::Result<ProcIo> {
    let text = fs::read_to_string(format!("/proc/{pid}/io"))?;
    parse_io(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// 读取 `/proc/<pid>/cgroup` 并返回 cgroup v2 路径。
pub fn read_cgroup(pid: u32) -> io::Result<CgroupPath> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    parse_cgroup(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// Read `/proc/<pid>/cmdline` as argv strings; empty for kernel threads/zombies.
pub fn read_cmdline(pid: u32) -> Vec<String> {
    let Ok(bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return Vec::new();
    };
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT_FIXTURE: &str = include_str!("../../tests/fixtures/proc_stat.txt");
    const IO_FIXTURE: &str = include_str!("../../tests/fixtures/proc_io.txt");
    const CGROUP_FIXTURE: &str = include_str!("../../tests/fixtures/proc_cgroup.txt");

    #[test]
    fn parses_stat_fixture() {
        let stat = parse_stat(STAT_FIXTURE).expect("stat fixture");
        assert_eq!(stat.pid, 4321);
        assert_eq!(stat.comm, "kwin_wayland");
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.starttime, 987_654);
    }

    #[test]
    fn parses_stat_with_spaces_and_parens_in_comm() {
        // After `)` token 0 is state (field 3); token 19 is starttime (field 22).
        let text =
            "1234 (weird ) (name) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 21 22";
        let stat = parse_stat(text).expect("comm with parens/spaces");
        assert_eq!(stat.pid, 1234);
        assert_eq!(stat.comm, "weird ) (name");
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.starttime, 424_242);
    }

    #[test]
    fn rejects_malformed_stat() {
        assert!(parse_stat("").is_err());
        assert!(parse_stat("123 (no-close S 1 2").is_err());
        assert!(parse_stat("abc (x) S 1 2 3").is_err());
        // Only 19 tokens after comm (need at least 20 to include starttime).
        assert!(parse_stat("1 (x) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18").is_err());
        let bad_start = "1 (x) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 nope 21";
        assert!(parse_stat(bad_start).is_err());
    }

    #[test]
    fn parses_io_fixture() {
        let io = parse_io(IO_FIXTURE).expect("io fixture");
        assert_eq!(io.read_bytes, 1_048_576);
        assert_eq!(io.write_bytes, 524_288);
        assert_eq!(io.rchar, 2_000_000);
        assert_eq!(io.wchar, 3_000_000);
    }

    #[test]
    fn rejects_incomplete_or_malformed_io() {
        assert!(parse_io("read_bytes: 10\n").is_err());
        assert!(parse_io("write_bytes: 10\n").is_err());
        assert!(parse_io("read_bytes: x\nwrite_bytes: 1\n").is_err());
        assert!(parse_io("garbage line\n").is_err());
    }

    #[test]
    fn parses_cgroup_fixture() {
        let path = parse_cgroup(CGROUP_FIXTURE).expect("cgroup fixture");
        assert_eq!(
            path.as_str(),
            "/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole@ab12.scope"
        );
    }

    #[test]
    fn rejects_cgroup_v1_only() {
        let err = parse_cgroup("12:memory:/user.slice\n11:cpu:/user.slice\n").unwrap_err();
        assert!(err.0.contains("cgroup v2"), "unexpected: {err}");
        assert!(parse_cgroup("0::relative\n").is_err());
    }

    #[test]
    fn reads_current_process_metadata() {
        let pid = std::process::id();
        let stat = read_stat(pid).expect("current /proc/pid/stat");
        assert_eq!(stat.pid, pid);
        let _io = read_io(pid).expect("current /proc/pid/io");
        let cgroup = read_cgroup(pid).expect("current /proc/pid/cgroup");
        assert!(cgroup.as_str().starts_with('/'));
        let _ = read_cmdline(pid);
    }
}
