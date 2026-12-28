#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
struct StatusPayload {
    path: String,
    exists: bool,
    data: Option<Value>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct HistoryPayload {
    path: String,
    exists: bool,
    records: Vec<Value>,
    error: Option<String>,
}

fn state_dir() -> PathBuf {
    env::var_os("VITALGUARD_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/vitalguard-rs"))
}

fn history_path() -> PathBuf {
    env::var_os("VITALGUARD_HISTORY_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/vitalguard-rs/history.jsonl"))
}

#[tauri::command]
fn get_status() -> StatusPayload {
    let path = state_dir().join("status.json");
    let path_string = path.display().to_string();
    if !path.exists() {
        return StatusPayload {
            path: path_string,
            exists: false,
            data: None,
            error: None,
        };
    }
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(data) => StatusPayload {
                path: path_string,
                exists: true,
                data: Some(data),
                error: None,
            },
            Err(e) => StatusPayload {
                path: path_string,
                exists: true,
                data: None,
                error: Some(format!("invalid status JSON: {e}")),
            },
        },
        Err(e) => StatusPayload {
            path: path_string,
            exists: true,
            data: None,
            error: Some(format!("failed to read status file: {e}")),
        },
    }
}

fn read_history_file(path: &Path, records: &mut Vec<Value>) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            records.push(value);
        }
    }
    Ok(())
}

#[tauri::command]
fn get_history(limit: Option<usize>) -> HistoryPayload {
    let path = history_path();
    let path_string = path.display().to_string();
    let mut records: Vec<Value> = Vec::new();
    let rotated = path.with_extension("jsonl.1");
    let mut errors: Vec<String> = Vec::new();

    if let Err(e) = read_history_file(&rotated, &mut records) {
        errors.push(e);
    }
    if let Err(e) = read_history_file(&path, &mut records) {
        errors.push(e);
    }

    let limit = limit.unwrap_or(20_000).max(1);
    if records.len() > limit {
        records = records.split_off(records.len() - limit);
    }

    let exists = path.exists() || rotated.exists();
    HistoryPayload {
        path: path_string,
        exists,
        records,
        error: if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        },
    }
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_status, get_history])
        .run(tauri::generate_context!())
        .expect("error while running vitalguard-rs-gui");
}
