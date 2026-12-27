use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_vitalguard-rs");

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("failed to run vitalguard-rs binary")
}

fn has_psi() -> bool {
    Path::new("/proc/pressure/io").exists()
}

#[test]
fn help_lists_m0_commands() {
    let out = run(&["--help"]);
    assert!(out.status.success(), "help should exit 0");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("doctor"));
    assert!(stdout.contains("status"));
    assert!(stdout.contains("daemon"));
}

#[test]
fn doctor_json_is_machine_readable() {
    let out = run(&["doctor", "--json"]);
    let code = out.status.code().unwrap_or(-1);
    assert!(
        code == 0 || code == 4,
        "doctor should exit 0 or 4, got {code}; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("doctor --json must print JSON");
    let checks = value["checks"].as_array().expect("checks array");
    assert!(!checks.is_empty());
    let names: Vec<&str> = checks.iter().filter_map(|c| c["name"].as_str()).collect();
    for expected in [
        "config",
        "cgroup2",
        "psi_io",
        "root",
        "io_controller",
        "devices",
    ] {
        assert!(
            names.contains(&expected),
            "missing check {expected}: {names:?}"
        );
    }
}

#[test]
fn status_dry_run_json() {
    if !has_psi() {
        eprintln!("skipping: /proc/pressure/io not available in this environment");
        return;
    }
    let out = run(&["status", "--dry-run", "--json"]);
    assert!(
        out.status.success(),
        "status --dry-run --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("status --json must print JSON");
    assert_eq!(value["mode"], "local-dry-run");
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["policy_state"], "normal");
    assert!(value["snapshot"]["psi"]["some"]["avg10"].is_number());
    assert!(value["snapshot"]["processes"].is_array());
    assert!(value["snapshot"]["cgroups"].is_array());
    assert!(value["classification"]["protected_cgroups"].is_array());
}

#[test]
fn status_human_output_is_stable() {
    if !has_psi() {
        eprintln!("skipping: /proc/pressure/io not available in this environment");
        return;
    }
    // Force English so the test is independent of the host locale.
    let out = run(&["--lang", "en", "status", "--dry-run"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("vitalguard-rs status"));
    assert!(stdout.contains("I/O PSI:"));
    assert!(stdout.contains("Top cgroups"));
    assert!(stdout.contains("Top processes"));
}

#[test]
fn language_pack_selection_and_override() {
    if !has_psi() {
        eprintln!("skipping: /proc/pressure/io not available in this environment");
        return;
    }
    let zh = run(&["--lang", "zh-CN", "status", "--dry-run"]);
    assert!(zh.status.success());
    let zh_out = String::from_utf8_lossy(&zh.stdout);
    assert!(zh_out.contains("本地只读快照"), "zh output: {zh_out}");
    assert!(zh_out.contains("受保护 cgroup"), "zh output: {zh_out}");

    let en = run(&["status", "--dry-run", "--lang", "en"]);
    assert!(en.status.success());
    let en_out = String::from_utf8_lossy(&en.stdout);
    assert!(
        en_out.contains("vitalguard-rs status"),
        "en output: {en_out}"
    );
    assert!(en_out.contains("Protected cgroups"), "en output: {en_out}");

    // Help text is localized too (based on --lang before clap parsing).
    let zh_help = run(&["--lang", "zh-CN", "--help"]);
    let zh_help_out = String::from_utf8_lossy(&zh_help.stdout);
    assert!(zh_help_out.contains("多资源保活"), "zh help: {zh_help_out}");
    let en_help = run(&["--lang", "en", "--help"]);
    let en_help_out = String::from_utf8_lossy(&en_help.stdout);
    assert!(
        en_help_out.contains("multi-resource keepalive"),
        "en help: {en_help_out}"
    );

    // Config [general].language is used when --lang is absent; --lang overrides it.
    let path = std::env::temp_dir().join(format!("vitalguard-rs-lang-{}.toml", std::process::id()));
    std::fs::write(&path, "[general]\nlanguage = \"zh-CN\"\n").unwrap();
    let from_cfg = run(&["-c", path.to_str().unwrap(), "status", "--dry-run"]);
    assert!(from_cfg.status.success());
    assert!(
        String::from_utf8_lossy(&from_cfg.stdout).contains("本地只读快照"),
        "config language should select zh-CN"
    );
    let override_cfg = run(&[
        "-c",
        path.to_str().unwrap(),
        "--lang",
        "en",
        "status",
        "--dry-run",
    ]);
    let _ = std::fs::remove_file(&path);
    assert!(override_cfg.status.success());
    assert!(
        String::from_utf8_lossy(&override_cfg.stdout).contains("vitalguard-rs status"),
        "--lang should override config language"
    );
}

#[test]
fn daemon_dry_run_once_succeeds() {
    if !has_psi() {
        eprintln!("skipping: /proc/pressure/io not available in this environment");
        return;
    }
    let out = run(&[
        "--log-level",
        "debug",
        "daemon",
        "--foreground",
        "--dry-run",
        "--once",
    ]);
    assert!(
        out.status.success(),
        "daemon dry-run --once failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("dry_run=true"), "stderr: {stderr}");
    assert!(stderr.contains("tick"), "stderr: {stderr}");
}

#[test]
fn daemon_refuses_real_mode_without_survival() {
    let path = std::env::temp_dir().join(format!(
        "vitalguard-rs-nosurvival-{}.toml",
        std::process::id()
    ));
    std::fs::write(&path, "[survival]\nenabled = false\n").expect("write temp config");
    let out = run(&["--config", path.to_str().unwrap(), "daemon", "--once"]);
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not implemented"), "stderr: {stderr}");
}

#[test]
fn daemon_refuses_real_mode_without_protected_targets() {
    let path = std::env::temp_dir().join(format!(
        "vitalguard-rs-noprotect-{}.toml",
        std::process::id()
    ));
    std::fs::write(&path, "[survival]\nenabled = true\n").expect("write temp config");
    let out = run(&["--config", path.to_str().unwrap(), "daemon", "--once"]);
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no protected processes or cgroups configured"),
        "stderr: {stderr}"
    );
}

#[test]
fn missing_explicit_config_fails_with_code_2() {
    let out = run(&[
        "--config",
        "/nonexistent/vitalguard-rs.toml",
        "status",
        "--dry-run",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("does not exist"), "stderr: {stderr}");
}

#[test]
fn invalid_config_fails_with_code_2() {
    let path =
        std::env::temp_dir().join(format!("vitalguard-rs-invalid-{}.toml", std::process::id()));
    std::fs::write(&path, "[policy]\npsi_high = 1.0\npsi_low = 5.0\n").expect("write temp config");
    let out = run(&["--config", path.to_str().unwrap(), "doctor"]);
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("psi_low"), "stderr: {stderr}");
}

#[test]
fn multiple_config_files_are_merged_via_short_flag() {
    let dir = std::env::temp_dir().join(format!("vitalguard-rs-cli-merge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.toml");
    let b = dir.join("b.toml");
    std::fs::write(
        &a,
        "[monitor]\ninterval_ms = 1500\n[protection]\ncritical_processes = [\"alpha\"]\n",
    )
    .unwrap();
    std::fs::write(
        &b,
        "[monitor]\ninterval_ms = 700\n[protection]\ncritical_processes = [\"beta\"]\n",
    )
    .unwrap();
    let a_str = a.to_str().unwrap();
    let b_str = b.to_str().unwrap();

    // `-c fileA fileB` (single -c, multiple values) before the subcommand.
    let out = run(&["-c", a_str, b_str, "doctor", "--json"]);
    let code = out.status.code().unwrap_or(-1);
    assert!(code == 0 || code == 4, "unexpected exit code {code}");
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("doctor --json should print JSON");
    let config = value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "config")
        .expect("config check");
    let detail = config["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("a.toml") && detail.contains("b.toml"),
        "detail: {detail}"
    );

    // Repeated `-c` form.
    let out = run(&["-c", a_str, "-c", b_str, "status", "--dry-run", "--json"]);
    if has_psi() {
        assert!(
            out.status.success(),
            "status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["mode"], "local-dry-run");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_any_config_file_fails_with_code_2() {
    let out = run(&[
        "-c",
        "/nonexistent/vitalguard-rs-a.toml",
        "/nonexistent/vitalguard-rs-b.toml",
        "doctor",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("does not exist"), "stderr: {stderr}");
}

#[test]
fn config_directory_is_expanded_by_cli() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config");
    let out = run(&["-c", dir.to_str().unwrap(), "doctor", "--json"]);
    let code = out.status.code().unwrap_or(-1);
    assert!(code == 0 || code == 4, "unexpected exit code {code}");
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("doctor --json should print JSON");
    let config = value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "config")
        .expect("config check");
    let detail = config["detail"].as_str().unwrap_or("");
    for expected in ["10-system.toml", "20-desktop.toml"] {
        assert!(
            detail.contains(expected),
            "missing {expected} in detail: {detail}"
        );
    }
}
