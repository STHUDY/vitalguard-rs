//! vitalguard-rs: Linux multi-resource keepalive + block I/O guard.
//!
//! Implemented:
//! - read-only collectors (PSI, procfs, cgroup resources, disk, vmstat, meminfo)
//! - classification rules and configuration validation
//! - survival guard (multi-resource keepalive with write-ahead journal)
//! - `doctor`, `status --dry-run`, `daemon [--dry-run]`
//!
//! Planned: I/O QoS policy/actuator, IPC and systemd PID isolation (see docs/roadmap.md).

pub mod cli;
pub mod collector;
pub mod config;
pub mod core;
pub mod daemon;
pub mod guard;
pub mod gui_config;
pub mod i18n;
pub mod ipc;
pub mod notify;
pub mod telemetry;
