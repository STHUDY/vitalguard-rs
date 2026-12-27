//! 块设备解析：`/proc/self/mountinfo`、分区→整盘归一化、sysfs 名称/rotational、I/O 调度器。

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use super::ParseError;
use crate::core::model::{DeviceId, DeviceRef};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub device: DeviceId,
    pub mount_point: String,
}

/// Parse `/proc/self/mountinfo`.
pub fn parse_mountinfo(text: &str) -> Result<Vec<MountEntry>, ParseError> {
    let mut entries = Vec::new();
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            return Err(ParseError(format!(
                "mountinfo line {}: expected at least 10 fields, got {}",
                line_no + 1,
                fields.len()
            )));
        }
        let device = fields[2]
            .parse::<DeviceId>()
            .map_err(|e| ParseError(format!("mountinfo line {}: {e}", line_no + 1)))?;
        let mount_point = unescape_mount_field(fields[4]);
        entries.push(MountEntry {
            device,
            mount_point,
        });
    }
    Ok(entries)
}

fn unescape_mount_field(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &value[i + 1..i + 4];
            if let Ok(v) = u8::from_str_radix(oct, 8) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pure device resolution from mountinfo text.
///
/// `auto` selects the device backing `/`; `MAJ:MIN` entries are added
/// explicitly. Duplicate devices are de-duplicated preserving order.
pub fn resolve_devices_from(
    specs: &[String],
    mountinfo_text: &str,
) -> Result<Vec<DeviceRef>, ParseError> {
    let mut entries: Option<Vec<MountEntry>> = None;
    let mut out: Vec<DeviceRef> = Vec::new();
    let mut seen: BTreeSet<DeviceId> = BTreeSet::new();

    for spec in specs {
        if spec == "auto" {
            let entries = match &entries {
                Some(e) => e,
                None => {
                    let parsed = parse_mountinfo(mountinfo_text)?;
                    entries = Some(parsed);
                    entries.as_ref().expect("just set")
                }
            };
            let root = entries
                .iter()
                .find(|e| e.mount_point == "/")
                .ok_or_else(|| ParseError("mountinfo: no root (`/`) mount found".to_string()))?;
            if seen.insert(root.device) {
                out.push(DeviceRef {
                    id: root.device,
                    name: None,
                    mountpoints: vec!["/".to_string()],
                    rotational: None,
                });
            }
        } else {
            let id = spec
                .parse::<DeviceId>()
                .map_err(|e| ParseError(format!("devices: {e}")))?;
            if seen.insert(id) {
                out.push(DeviceRef {
                    id,
                    name: None,
                    mountpoints: Vec::new(),
                    rotational: None,
                });
            }
        }
    }
    Ok(out)
}

/// Resolve configured devices and enrich them with sysfs metadata (name,
/// rotational flag) on a best-effort basis.
///
/// `io.max` only accepts whole-disk devices: writing a partition's major:minor
/// (e.g. the device backing `/` on a partitioned disk) fails with ENODEV.
/// Resolved ids are therefore normalized from partition to parent whole disk.
pub fn resolve_devices(specs: &[String]) -> Result<Vec<DeviceRef>, ParseError> {
    let needs_mountinfo = specs.iter().any(|s| s == "auto");
    let mountinfo_text = if needs_mountinfo {
        fs::read_to_string("/proc/self/mountinfo")
            .map_err(|e| ParseError(format!("failed to read /proc/self/mountinfo: {e}")))?
    } else {
        String::new()
    };
    let mut devices = resolve_devices_from(specs, &mountinfo_text)?;

    // Normalize partitions to their parent whole disk and de-duplicate.
    let mut seen: BTreeSet<DeviceId> = BTreeSet::new();
    devices.retain_mut(|dev| {
        if let Some(disk_id) = normalize_to_whole_disk(dev.id) {
            dev.id = disk_id;
        }
        seen.insert(dev.id)
    });

    for dev in &mut devices {
        enrich_from_sysfs(dev);
    }
    Ok(devices)
}

/// Map a partition device to its parent whole-disk device via sysfs.
///
/// Returns `Some(id)` unchanged for whole disks (no `partition` attribute),
/// the parent disk's `dev` id for partitions, and `None` if sysfs is unavailable
/// (best effort: keep the original id).
fn normalize_to_whole_disk(id: DeviceId) -> Option<DeviceId> {
    let link = PathBuf::from(format!("/sys/dev/block/{id}"));
    let target = fs::canonicalize(link).ok()?;
    if !target.join("partition").exists() {
        return Some(id);
    }
    let parent = target.parent()?;
    let dev = fs::read_to_string(parent.join("dev")).ok()?;
    dev.trim().parse::<DeviceId>().ok()
}

fn enrich_from_sysfs(dev: &mut DeviceRef) {
    let link = PathBuf::from(format!("/sys/dev/block/{}", dev.id));
    let Ok(target) = fs::canonicalize(&link) else {
        return;
    };
    dev.name = target
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned);

    let mut cur = target;
    for _ in 0..3 {
        if let Ok(text) = fs::read_to_string(cur.join("queue/rotational")) {
            dev.rotational = text.trim().parse::<u8>().ok().map(|v| v == 1);
            break;
        }
        if !cur.pop() {
            break;
        }
    }
}

/// Read the scheduler string for a block device, e.g. `none mq-deadline [kyber] bfq`.
pub fn read_device_scheduler(id: DeviceId) -> Option<String> {
    let link = PathBuf::from(format!("/sys/dev/block/{id}"));
    let mut cur = fs::canonicalize(&link).ok()?;
    for _ in 0..3 {
        if let Ok(text) = fs::read_to_string(cur.join("queue/scheduler")) {
            return Some(text.trim().to_string());
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

/// Extract the active scheduler enclosed in brackets.
pub fn active_scheduler(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        if let Some(inner) = token
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            return Some(inner.to_string());
        }
    }
    text.split_whitespace().next().map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO: &str = include_str!("../../tests/fixtures/mountinfo.txt");

    #[test]
    fn parses_mountinfo_fixture() {
        let entries = parse_mountinfo(MOUNTINFO).expect("mountinfo fixture");
        assert!(entries.len() >= 3);
        let root = entries
            .iter()
            .find(|e| e.mount_point == "/")
            .expect("root mount");
        assert_eq!(root.device.to_string(), "253:0");
    }

    #[test]
    fn unescapes_mountinfo_paths() {
        let text = "36 35 8:1 / /mnt/my\\040disk rw - ext4 /dev/sda1 rw\n";
        let entries = parse_mountinfo(text).expect("escaped mount");
        assert_eq!(entries[0].mount_point, "/mnt/my disk");
    }

    #[test]
    fn rejects_malformed_mountinfo() {
        assert!(parse_mountinfo("36 35 not-a-device / / rw\n").is_err());
        assert!(parse_mountinfo("36 35 8:1 / /mnt\n").is_err());
        assert!(parse_mountinfo("8:1 / /mnt rw\n").is_err());
    }

    #[test]
    fn resolves_auto_and_explicit_devices() {
        let specs = vec!["auto".to_string(), "8:1".to_string(), "auto".to_string()];
        let devices = resolve_devices_from(&specs, MOUNTINFO).expect("devices");
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id.to_string(), "253:0");
        assert_eq!(devices[0].mountpoints, vec!["/".to_string()]);
        assert_eq!(devices[1].id.to_string(), "8:1");
    }

    #[test]
    fn rejects_missing_root_mount() {
        let text = "36 35 8:1 / /home rw - ext4 /dev/sda1 rw\n";
        let err = resolve_devices_from(&["auto".to_string()], text).unwrap_err();
        assert!(err.0.contains("no root"), "unexpected: {err}");
    }

    #[test]
    fn resolves_current_root_device() {
        let devices = resolve_devices(&["auto".to_string()]).expect("resolve root device");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].mountpoints, vec!["/".to_string()]);
        // io.max requires whole-disk devices; partitions must be normalized.
        let partition_attr = PathBuf::from(format!("/sys/dev/block/{}/partition", devices[0].id));
        assert!(
            !partition_attr.exists(),
            "resolved device {} is still a partition; io.max would fail with ENODEV",
            devices[0].id
        );
    }

    #[test]
    fn explicit_devices_are_normalized_and_deduplicated() {
        let devices = resolve_devices(&["auto".to_string()])
            .expect("resolve root device for normalization test");
        let root_id = devices[0].id.to_string();
        let specs = vec![root_id.clone(), root_id.clone()];
        let resolved = resolve_devices(&specs).expect("resolve explicit devices");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id.to_string(), root_id);
    }

    #[test]
    fn parses_active_scheduler() {
        assert_eq!(
            active_scheduler("none mq-deadline [kyber] bfq"),
            Some("kyber".to_string())
        );
        assert_eq!(active_scheduler("[bfq]"), Some("bfq".to_string()));
        assert_eq!(active_scheduler(""), None);
    }
}
