use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{
    FileProcessRules, HistoryRecord, ProcessInfoStatus, RuntimeStatus, SurvivalSettingsStatus,
};

pub fn socket_path() -> PathBuf {
    env::var_os("VITALGUARD_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/vitalguard-rs.sock"))
}

fn ipc_call_at(path: &Path, request: Value) -> Result<Value, String> {
    let mut stream =
        UnixStream::connect(path).map_err(|e| format!("无法连接 {}: {e}", path.display()))?;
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

fn ipc_call(request: Value) -> Result<Value, String> {
    ipc_call_at(&socket_path(), request)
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

/// Save per-file process strategy rules ("关键保护" / "优先限制") into the
/// chosen config file through pkexec; the root daemon validates and hot-reloads.
pub fn save_process_rules(
    path: String,
    critical_processes: Vec<String>,
    throttle_processes: Vec<String>,
) -> Result<String, String> {
    let request = json!({
        "cmd": "set_process_rules",
        "path": path,
        "critical_processes": critical_processes,
        "throttle_processes": throttle_processes,
    });
    let payload =
        serde_json::to_string(&request).map_err(|e| format!("序列化进程策略失败: {e}"))?;
    run_authenticated_helper(&payload)
}

/// List process rules currently stored in every editable config file.
pub fn fetch_process_rules() -> Result<Vec<FileProcessRules>, String> {
    let data = ipc_call(json!({ "cmd": "list_process_rules" }))?;
    serde_json::from_value(data.get("files").cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("解析配置文件进程规则失败: {e}"))
}

/// Save only the global survival strategy / parameters through pkexec.
pub fn save_survival(survival: SurvivalSettingsStatus) -> Result<String, String> {
    let request = json!({
        "cmd": "set_protection_settings",
        "survival": survival,
    });
    let payload =
        serde_json::to_string(&request).map_err(|e| format!("序列化保活策略失败: {e}"))?;
    run_authenticated_helper(&payload)
}

/// List all editable `.toml` configuration files known to the daemon.
pub fn fetch_config_files() -> Result<Vec<String>, String> {
    let data = ipc_call(json!({ "cmd": "list_config_files" }))?;
    serde_json::from_value(data.get("files").cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("解析配置文件列表失败: {e}"))
}

/// Read one allowed configuration file via the daemon IPC.
pub fn read_config_file(path: &str) -> Result<String, String> {
    let data = ipc_call(json!({ "cmd": "read_config_file", "path": path }))?;
    data.get("content")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| "守护进程响应缺少 content 字段".to_string())
}

/// Write one configuration file atomically through the root daemon after
/// pkexec authentication. The daemon validates the whole merged config and
/// rolls back on failure.
pub fn write_config_file(path: &str, content: &str) -> Result<String, String> {
    let request = json!({
        "cmd": "write_config_file",
        "path": path,
        "content": content,
    });
    let payload =
        serde_json::to_string(&request).map_err(|e| format!("序列化配置内容失败: {e}"))?;
    run_authenticated_helper(&payload)
}

fn verify_helper_executable(exe: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(exe).map_err(|e| format!("无法检查 GUI 可执行文件权限: {e}"))?;
    if meta.uid() != 0 || (meta.mode() & 0o022) != 0 {
        return Err(format!(
            "出于安全考虑，管理员认证只允许使用系统安装的 vitalguard-rs-gui（由 root 拥有且普通用户不可修改）；当前可执行文件 {} 可被普通用户修改。请安装 vitalguard-rs-gui 软件包，并从应用菜单或 /usr/bin/vitalguard-rs-gui 启动。",
            exe.display()
        ));
    }
    if let Some(parent) = exe.parent() {
        let pmeta =
            std::fs::metadata(parent).map_err(|e| format!("无法检查 GUI 所在目录权限: {e}"))?;
        if pmeta.uid() != 0 || (pmeta.mode() & 0o022) != 0 {
            return Err(format!(
                "出于安全考虑，管理员认证只允许从 root 拥有且不可被普通用户修改的目录运行 GUI；当前目录 {} 不满足要求。请安装 vitalguard-rs-gui 软件包后从 /usr/bin/vitalguard-rs-gui 启动。",
                parent.display()
            ));
        }
    }
    Ok(())
}

fn run_authenticated_helper(payload: &str) -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| format!("无法定位当前 GUI 可执行文件: {e}"))?;
    verify_helper_executable(&exe)?;
    let socket = socket_path();
    let mut child = Command::new("pkexec")
        .arg(&exe)
        .arg("--apply-protection")
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "未找到 pkexec，请安装 polkit（例如 polkit-kde-agent / polkit-gnome）后再试"
                    .to_string()
            } else {
                format!("启动管理员认证失败: {e}")
            }
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        stdin
            .write_all(payload.as_bytes())
            .map_err(|e| format!("向认证助手发送配置失败: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("等待管理员认证结果失败: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        return Ok(if stdout.is_empty() {
            "已保存并热加载".to_string()
        } else {
            stdout
        });
    }
    let code = output.status.code();
    let raw = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("退出码 {code:?}")
    };
    let lower = raw.to_lowercase();
    if code == Some(126)
        || code == Some(127)
        || lower.contains("dismissed")
        || lower.contains("not authorized")
    {
        Err(format!("管理员认证已取消或未授权（{raw}）"))
    } else {
        Err(raw)
    }
}

/// Entry point used by the pkexec helper mode:
/// `vitalguard-rs-gui --apply-protection <socket>` with the IPC JSON request
/// on stdin. Returns Some(exit_code) when invoked in helper mode.
pub fn run_protection_helper_if_requested() -> Option<i32> {
    let mut args = env::args().skip(1);
    let mode = args.next()?;
    if mode != "--apply-protection" {
        return None;
    }
    let socket = args.next().map(PathBuf::from).unwrap_or_else(socket_path);
    let mut input = String::new();
    if let Err(e) = io::stdin().read_to_string(&mut input) {
        eprintln!("读取配置失败: {e}");
        return Some(1);
    }
    let request: Value = match serde_json::from_str(&input) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("配置格式无效: {e}");
            return Some(1);
        }
    };
    match ipc_call_at(&socket, request) {
        Ok(data) => {
            let message = data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("已保存并热加载");
            println!("{message}");
            Some(0)
        }
        Err(e) => {
            eprintln!("{e}");
            Some(1)
        }
    }
}
