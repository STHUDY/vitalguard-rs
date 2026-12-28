use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{HistoryRecord, ProcessInfoStatus, RuntimeStatus};

pub fn socket_path() -> PathBuf {
    env::var_os("VITALGUARD_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/vitalguard-rs.sock"))
}

fn ipc_call(request: Value) -> Result<Value, String> {
    let path = socket_path();
    let mut stream =
        UnixStream::connect(&path).map_err(|e| format!("无法连接 {}: {e}", path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));

    let mut line =
        serde_json::to_string(&request).map_err(|e| format!("序列化 IPC 请求失败: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("发送 IPC 请求失败: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut response_line = String::new();
    reader
        .read_line(&mut response_line)
        .map_err(|e| format!("读取 IPC 响应失败: {e}"))?;
    if response_line.trim().is_empty() {
        return Err("守护进程关闭了连接且没有响应".to_string());
    }
    let response: Value = serde_json::from_str(response_line.trim())
        .map_err(|e| format!("IPC 响应不是合法 JSON: {e}"))?;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("未知 IPC 错误");
        return Err(message.to_string());
    }
    Ok(response.get("data").cloned().unwrap_or(Value::Null))
}

pub fn fetch_status() -> Result<RuntimeStatus, String> {
    let data = ipc_call(json!({ "cmd": "status" }))?;
    serde_json::from_value(data).map_err(|e| format!("解析状态数据失败: {e}"))
}

pub fn fetch_history(limit: usize) -> Result<Vec<HistoryRecord>, String> {
    let data = ipc_call(json!({ "cmd": "history", "limit": limit }))?;
    serde_json::from_value(data).map_err(|e| format!("解析历史数据失败: {e}"))
}

pub fn fetch_processes() -> Result<Vec<ProcessInfoStatus>, String> {
    let data = ipc_call(json!({ "cmd": "processes" }))?;
    serde_json::from_value(data).map_err(|e| format!("解析进程列表失败: {e}"))
}

pub fn save_protected_processes(processes: Vec<String>) -> Result<String, String> {
    let data = ipc_call(json!({ "cmd": "set_protected_processes", "processes": processes }))?;
    Ok(data
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("已保存并热加载")
        .to_string())
}
