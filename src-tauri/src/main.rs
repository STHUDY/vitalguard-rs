#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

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

fn socket_path() -> PathBuf {
    env::var_os("VITALGUARD_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/vitalguard-rs.sock"))
}

/// Send one JSON Lines request to the daemon's read-only IPC socket.
fn ipc_call(request: Value) -> Result<Value, String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("failed to connect to {}: {e}", path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let mut line = serde_json::to_string(&request)
        .map_err(|e| format!("failed to serialize IPC request: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("failed to send IPC request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut response_line = String::new();
    reader
        .read_line(&mut response_line)
        .map_err(|e| format!("failed to read IPC response: {e}"))?;
    if response_line.trim().is_empty() {
        return Err("daemon closed the IPC connection without a response".to_string());
    }

    let response: Value = serde_json::from_str(response_line.trim())
        .map_err(|e| format!("invalid IPC response JSON: {e}"))?;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown IPC error");
        return Err(message.to_string());
    }
    Ok(response.get("data").cloned().unwrap_or(Value::Null))
}

#[tauri::command]
fn get_status() -> StatusPayload {
    let path = socket_path();
    let path_string = path.display().to_string();
    match ipc_call(json!({ "cmd": "status" })) {
        Ok(data) => StatusPayload {
            path: path_string,
            exists: true,
            data: Some(data),
            error: None,
        },
        Err(e) => StatusPayload {
            path: path_string,
            exists: path.exists(),
            data: None,
            error: if path.exists() { Some(e) } else { None },
        },
    }
}

#[derive(Debug, Serialize)]
struct ProcessesPayload {
    path: String,
    exists: bool,
    processes: Vec<Value>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct MutationPayload {
    path: String,
    ok: bool,
    message: Option<String>,
    error: Option<String>,
}

#[tauri::command]
fn get_processes() -> ProcessesPayload {
    let path = socket_path();
    let path_string = path.display().to_string();
    match ipc_call(json!({ "cmd": "processes" })) {
        Ok(Value::Array(processes)) => ProcessesPayload {
            path: path_string,
            exists: true,
            processes,
            error: None,
        },
        Ok(_) => ProcessesPayload {
            path: path_string,
            exists: true,
            processes: Vec::new(),
            error: Some("daemon returned an unexpected process payload".to_string()),
        },
        Err(e) => ProcessesPayload {
            path: path_string,
            exists: path.exists(),
            processes: Vec::new(),
            error: if path.exists() { Some(e) } else { None },
        },
    }
}

#[tauri::command]
fn set_protected_processes(processes: Vec<String>) -> MutationPayload {
    let path = socket_path();
    let path_string = path.display().to_string();
    match ipc_call(json!({ "cmd": "set_protected_processes", "processes": processes })) {
        Ok(data) => MutationPayload {
            path: path_string,
            ok: true,
            message: data
                .get("message")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            error: None,
        },
        Err(e) => MutationPayload {
            path: path_string,
            ok: false,
            message: None,
            error: Some(e),
        },
    }
}

#[tauri::command]
fn get_history(limit: Option<usize>) -> HistoryPayload {
    let path = socket_path();
    let path_string = path.display().to_string();
    let limit = limit.unwrap_or(8000).clamp(1, 20_000);
    match ipc_call(json!({ "cmd": "history", "limit": limit })) {
        Ok(Value::Array(records)) => HistoryPayload {
            path: path_string,
            exists: true,
            records,
            error: None,
        },
        Ok(_) => HistoryPayload {
            path: path_string,
            exists: true,
            records: Vec::new(),
            error: Some("daemon returned an unexpected history payload".to_string()),
        },
        Err(e) => HistoryPayload {
            path: path_string,
            exists: path.exists(),
            records: Vec::new(),
            error: if path.exists() { Some(e) } else { None },
        },
    }
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_history,
            get_processes,
            set_protected_processes
        ])
        .run(tauri::generate_context!())
        .expect("error while running vitalguard-rs-gui");
}
