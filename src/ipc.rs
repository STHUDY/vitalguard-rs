//! Read-only IPC server for GUI clients.
//!
//! Protocol: Unix domain stream socket (default `/run/vitalguard-rs.sock`),
//! JSON Lines requests and responses.
//!
//! Request examples:
//! - `{"cmd":"status"}`
//! - `{"cmd":"history","limit":5000}`
//! - `{"cmd":"ping"}`
//!
//! Response:
//! - `{"ok":true,"protocol_version":1,"data":...}`
//! - `{"ok":false,"protocol_version":1,"error":"..."}`
//!
//! Only read-only status/history queries are exposed; no control commands.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::collector::SystemProbe;
use crate::gui_config::{self, GuiSurvivalConfig};
use crate::telemetry::{HistoryRecord, ProcessInfoStatus, RuntimeStatus, STATUS_SCHEMA_VERSION};

pub const IPC_PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_MAX_HISTORY_RECORDS: usize = 20_000;
const MAX_REQUEST_LINE_BYTES: u64 = 256 * 1024;
/// Upper bound on concurrent IPC client connections. The socket is world
/// readable for read-only queries; this prevents an unprivileged local user
/// from exhausting daemon threads/file descriptors with idle connections.
const MAX_IPC_CONNECTIONS: usize = 32;

/// Pending GUI configuration change processed by the daemon main loop.
#[allow(clippy::large_enum_variant)]
pub enum ControlRequestKind {
    Protection {
        processes: Option<Vec<String>>,
        throttle_processes: Option<Vec<String>>,
        survival: Option<GuiSurvivalConfig>,
    },
    WriteConfigFile {
        path: String,
        content: String,
    },
    ProcessRules {
        path: String,
        critical_processes: Vec<String>,
        throttle_processes: Vec<String>,
    },
}

pub struct ControlRequest {
    pub kind: ControlRequestKind,
    pub reply: SyncSender<Result<String, String>>,
}

#[derive(Clone, Default)]
pub struct IpcState {
    inner: Arc<Mutex<IpcData>>,
}

#[derive(Default)]
struct IpcData {
    status: Option<RuntimeStatus>,
    status_json: Option<Arc<str>>,
    history: VecDeque<HistoryRecord>,
    history_json: Option<(usize, Arc<str>)>,
    processes: Vec<ProcessInfoStatus>,
    processes_json: Option<Arc<str>>,
    config_roots: Vec<PathBuf>,
    gui_config_path: Option<PathBuf>,
    control: VecDeque<ControlRequest>,
}

impl IpcState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_config_roots(&self, roots: Vec<PathBuf>) {
        if let Ok(mut data) = self.inner.lock() {
            data.config_roots = roots;
        }
    }

    pub fn set_gui_config_path(&self, path: PathBuf) {
        if let Ok(mut data) = self.inner.lock() {
            data.gui_config_path = Some(path);
        }
    }

    fn config_roots(&self) -> Vec<PathBuf> {
        self.inner
            .lock()
            .ok()
            .map(|data| data.config_roots.clone())
            .unwrap_or_default()
    }

    fn list_config_files(&self) -> Vec<String> {
        gui_config::list_config_files(&self.config_roots())
    }

    fn read_config_file(&self, path: &str) -> Result<String, String> {
        let roots = self.config_roots();
        gui_config::read_config_file(&roots, path)
    }

    fn list_process_rules(&self) -> Result<Vec<gui_config::FileProcessRules>, String> {
        let roots = self.config_roots();
        let mut files = gui_config::list_config_files(&roots);
        let gui_path = self
            .inner
            .lock()
            .ok()
            .and_then(|data| data.gui_config_path.clone());
        if let Some(gui_path) = gui_path
            && let Ok(target) =
                gui_config::validate_config_file_path(&roots, &gui_path.display().to_string())
        {
            let target = target.display().to_string();
            if !files.contains(&target) {
                files.push(target);
                files.sort();
            }
        }
        let mut out = Vec::new();
        for path in files {
            match gui_config::read_process_rules_from_path(Path::new(&path)) {
                Ok(rules) => out.push(rules),
                Err(e) => warn!(path, error = %e, "failed to read per-file process rules; skipped"),
            }
        }
        Ok(out)
    }

    pub fn update_status(&self, status: RuntimeStatus) {
        if let Ok(mut data) = self.inner.lock() {
            data.status = Some(status);
            data.status_json = None;
        }
    }

    /// Cheaply refresh the volatile system fields (PSI/memory/timestamp) from
    /// the high-frequency probe without rebuilding the whole status object.
    pub fn refresh_system_status(&self, probe: &SystemProbe, now_unix_ms: u64) {
        let Ok(mut data) = self.inner.lock() else {
            return;
        };
        let Some(status) = data.status.as_mut() else {
            return;
        };
        status.updated_at_unix_ms = now_unix_ms;
        if let Some(mem) = &probe.memory {
            status.system.mem_total_kb = mem.total_kb;
            status.system.mem_available_kb = mem.available_kb;
            status.system.mem_free_kb = mem.free_kb;
            status.system.dirty_kb = mem.dirty_kb;
            status.system.writeback_kb = mem.writeback_kb;
            status.system.swap_total_kb = mem.swap_total_kb;
            status.system.swap_free_kb = mem.swap_free_kb;
        }
        status.system.io_psi_some_avg10 = probe.psi.some.avg10;
        status.system.io_psi_full_avg10 = probe.psi.full.avg10;
        status.system.cpu_psi_some_avg10 = probe.cpu_pressure.as_ref().map(|p| p.some.avg10);
        status.system.cpu_psi_full_avg10 = probe.cpu_pressure.as_ref().map(|p| p.full.avg10);
        status.system.memory_psi_some_avg10 = probe.memory_pressure.as_ref().map(|p| p.some.avg10);
        status.system.memory_psi_full_avg10 = probe.memory_pressure.as_ref().map(|p| p.full.avg10);
        data.status_json = None;
    }

    pub fn push_history(&self, record: HistoryRecord) {
        if let Ok(mut data) = self.inner.lock() {
            data.history.push_back(record);
            while data.history.len() > DEFAULT_MAX_HISTORY_RECORDS {
                data.history.pop_front();
            }
            data.history_json = None;
        }
    }

    fn status_json(&self) -> Result<Option<Arc<str>>, String> {
        let mut data = self
            .inner
            .lock()
            .map_err(|_| "IPC state lock poisoned".to_string())?;
        let Some(status) = &data.status else {
            return Ok(None);
        };
        if data.status_json.is_none() {
            let json = serde_json::to_string(status)
                .map_err(|e| format!("failed to serialize status: {e}"))?;
            data.status_json = Some(Arc::from(json));
        }
        Ok(data.status_json.clone())
    }

    fn history_json(&self, limit: usize) -> Result<Arc<str>, String> {
        let mut data = self
            .inner
            .lock()
            .map_err(|_| "IPC state lock poisoned".to_string())?;
        let take = limit.max(1).min(data.history.len());
        if let Some((cached_limit, cached)) = &data.history_json
            && *cached_limit == take
        {
            return Ok(cached.clone());
        }
        let records: Vec<&HistoryRecord> = data
            .history
            .iter()
            .skip(data.history.len() - take)
            .collect();
        let json = serde_json::to_string(&records)
            .map_err(|e| format!("failed to serialize history: {e}"))?;
        let json: Arc<str> = Arc::from(json);
        data.history_json = Some((take, json.clone()));
        Ok(json)
    }

    fn processes_json(&self) -> Result<Arc<str>, String> {
        let mut data = self
            .inner
            .lock()
            .map_err(|_| "IPC state lock poisoned".to_string())?;
        if data.processes_json.is_none() {
            let json = serde_json::to_string(&data.processes)
                .map_err(|e| format!("failed to serialize processes: {e}"))?;
            data.processes_json = Some(Arc::from(json));
        }
        Ok(data
            .processes_json
            .clone()
            .expect("processes_json just populated"))
    }

    pub fn status(&self) -> Option<RuntimeStatus> {
        self.inner.lock().ok().and_then(|data| data.status.clone())
    }

    pub fn history(&self, limit: usize) -> Vec<HistoryRecord> {
        let Ok(data) = self.inner.lock() else {
            return Vec::new();
        };
        let take = limit.max(1).min(data.history.len());
        data.history
            .iter()
            .skip(data.history.len() - take)
            .cloned()
            .collect()
    }

    pub fn update_processes(&self, processes: Vec<ProcessInfoStatus>) {
        if let Ok(mut data) = self.inner.lock() {
            data.processes = processes;
            data.processes_json = None;
        }
    }

    pub fn processes(&self) -> Vec<ProcessInfoStatus> {
        self.inner
            .lock()
            .ok()
            .map(|data| data.processes.clone())
            .unwrap_or_default()
    }

    /// Queue a GUI config change and wait for the daemon main loop to apply it.
    pub fn submit_set_protected_processes(&self, processes: Vec<String>) -> Result<String, String> {
        self.submit_set_protection_settings(Some(processes), None, None)
    }

    /// Queue protected-process, optional throttle-level, and optional
    /// survival-parameter updates.
    pub fn submit_set_protection_settings(
        &self,
        processes: Option<Vec<String>>,
        throttle_processes: Option<Vec<String>>,
        survival: Option<GuiSurvivalConfig>,
    ) -> Result<String, String> {
        self.submit_control(ControlRequestKind::Protection {
            processes,
            throttle_processes,
            survival,
        })
    }

    pub fn submit_write_config_file(
        &self,
        path: String,
        content: String,
    ) -> Result<String, String> {
        self.submit_control(ControlRequestKind::WriteConfigFile { path, content })
    }

    pub fn submit_set_process_rules(
        &self,
        path: String,
        critical_processes: Vec<String>,
        throttle_processes: Vec<String>,
    ) -> Result<String, String> {
        self.submit_control(ControlRequestKind::ProcessRules {
            path,
            critical_processes,
            throttle_processes,
        })
    }

    fn submit_control(&self, kind: ControlRequestKind) -> Result<String, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut data = self
                .inner
                .lock()
                .map_err(|_| "IPC state lock poisoned".to_string())?;
            if data.control.len() >= 16 {
                return Err("too many pending configuration requests".to_string());
            }
            data.control.push_back(ControlRequest { kind, reply: tx });
        }
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("daemon did not process the configuration request in time".to_string())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("daemon closed the configuration channel".to_string())
            }
        }
    }

    pub fn take_control_requests(&self) -> Vec<ControlRequest> {
        self.inner
            .lock()
            .ok()
            .map(|mut data| data.control.drain(..).collect())
            .unwrap_or_default()
    }
}

#[derive(Debug, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum IpcRequest {
    Status,
    History {
        #[serde(default)]
        limit: Option<usize>,
    },
    Processes,
    SetProtectedProcesses {
        processes: Vec<String>,
    },
    SetProtectionSettings {
        #[serde(default)]
        processes: Option<Vec<String>>,
        #[serde(default)]
        throttle_processes: Option<Vec<String>>,
        #[serde(default)]
        survival: Option<GuiSurvivalConfig>,
    },
    ListConfigFiles,
    ReadConfigFile {
        path: String,
    },
    WriteConfigFile {
        path: String,
        content: String,
    },
    ListProcessRules,
    SetProcessRules {
        path: String,
        critical_processes: Vec<String>,
        #[serde(default)]
        throttle_processes: Vec<String>,
    },
    Ping,
}

#[derive(Debug)]
struct IpcResponse {
    ok: bool,
    protocol_version: u32,
    data_json: Option<Arc<str>>,
    error: Option<String>,
}

impl IpcResponse {
    fn ok_json(data_json: Arc<str>) -> Self {
        Self {
            ok: true,
            protocol_version: IPC_PROTOCOL_VERSION,
            data_json: Some(data_json),
            error: None,
        }
    }

    fn ok_value(value: &Value) -> Self {
        match serde_json::to_string(value) {
            Ok(json) => Self::ok_json(Arc::from(json)),
            Err(e) => Self::error(format!("failed to serialize response: {e}")),
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            protocol_version: IPC_PROTOCOL_VERSION,
            data_json: None,
            error: Some(message.into()),
        }
    }

    fn encode(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"ok\":");
        out.push_str(if self.ok { "true" } else { "false" });
        out.push_str(",\"protocol_version\":");
        out.push_str(&self.protocol_version.to_string());
        if let Some(data) = &self.data_json {
            out.push_str(",\"data\":");
            out.push_str(data);
        }
        if let Some(error) = &self.error {
            out.push_str(",\"error\":");
            match serde_json::to_string(error) {
                Ok(escaped) => out.push_str(&escaped),
                Err(_) => out.push_str("\"internal error\""),
            }
        }
        out.push_str("}\n");
        out
    }
}

fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

/// Configuration changes are only accepted from root. The GUI authenticates
/// through pkexec and applies changes via a root helper, ensuring an
/// administrator password is required before writing system configuration.
fn control_allowed_uid(uid: Option<u32>) -> bool {
    uid == Some(0)
}

fn handle_request(state: &IpcState, line: &str, peer: Option<u32>) -> IpcResponse {
    let request: IpcRequest = match serde_json::from_str(line.trim()) {
        Ok(request) => request,
        Err(e) => return IpcResponse::error(format!("invalid request: {e}")),
    };
    match request {
        IpcRequest::Status => match state.status_json() {
            Ok(Some(json)) => IpcResponse::ok_json(json),
            Ok(None) => IpcResponse::error("status snapshot is not available yet"),
            Err(e) => IpcResponse::error(e),
        },
        IpcRequest::History { limit } => {
            let limit = limit.unwrap_or(5000).clamp(1, DEFAULT_MAX_HISTORY_RECORDS);
            match state.history_json(limit) {
                Ok(json) => IpcResponse::ok_json(json),
                Err(e) => IpcResponse::error(e),
            }
        }
        IpcRequest::Processes => match state.processes_json() {
            Ok(json) => IpcResponse::ok_json(json),
            Err(e) => IpcResponse::error(e),
        },
        IpcRequest::SetProtectedProcesses { processes } => {
            if !control_allowed_uid(peer) {
                return IpcResponse::error(
                    "permission denied: configuration changes require root authentication (pkexec)",
                );
            }
            match state.submit_set_protected_processes(processes) {
                Ok(message) => IpcResponse::ok_value(&json!({ "message": message })),
                Err(e) => IpcResponse::error(e),
            }
        }
        IpcRequest::SetProtectionSettings {
            processes,
            throttle_processes,
            survival,
        } => {
            if !control_allowed_uid(peer) {
                return IpcResponse::error(
                    "permission denied: configuration changes require root authentication (pkexec)",
                );
            }
            match state.submit_set_protection_settings(processes, throttle_processes, survival) {
                Ok(message) => IpcResponse::ok_value(&json!({ "message": message })),
                Err(e) => IpcResponse::error(e),
            }
        }
        IpcRequest::ListConfigFiles => {
            let files = state.list_config_files();
            IpcResponse::ok_value(&json!({ "files": files }))
        }
        IpcRequest::ReadConfigFile { path } => match state.read_config_file(&path) {
            Ok(content) => IpcResponse::ok_value(&json!({ "path": path, "content": content })),
            Err(e) => IpcResponse::error(e),
        },
        IpcRequest::WriteConfigFile { path, content } => {
            if !control_allowed_uid(peer) {
                return IpcResponse::error(
                    "permission denied: configuration changes require root authentication (pkexec)",
                );
            }
            match state.submit_write_config_file(path, content) {
                Ok(message) => IpcResponse::ok_value(&json!({ "message": message })),
                Err(e) => IpcResponse::error(e),
            }
        }
        IpcRequest::ListProcessRules => match state.list_process_rules() {
            Ok(files) => IpcResponse::ok_value(&json!({ "files": files })),
            Err(e) => IpcResponse::error(e),
        },
        IpcRequest::SetProcessRules {
            path,
            critical_processes,
            throttle_processes,
        } => {
            if !control_allowed_uid(peer) {
                return IpcResponse::error(
                    "permission denied: configuration changes require root authentication (pkexec)",
                );
            }
            match state.submit_set_process_rules(path, critical_processes, throttle_processes) {
                Ok(message) => IpcResponse::ok_value(&json!({ "message": message })),
                Err(e) => IpcResponse::error(e),
            }
        }
        IpcRequest::Ping => IpcResponse::ok_value(&json!({
            "version": env!("CARGO_PKG_VERSION"),
            "protocol_version": IPC_PROTOCOL_VERSION,
            "schema_version": STATUS_SCHEMA_VERSION,
        })),
    }
}

fn handle_connection(mut stream: UnixStream, state: IpcState) {
    let peer = peer_uid(&stream);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    // Bound the request line size for safety against malformed clients.
    let mut reader = BufReader::new(read_half.take(MAX_REQUEST_LINE_BYTES));
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let response = handle_request(&state, &line, peer);
                let text = response.encode();
                if stream.write_all(text.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Unlink a stale socket; refuse to steal a socket that is still accepting
/// connections (another daemon is already running).
fn prepare_socket_path(path: &Path) -> io::Result<()> {
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!(
                    "IPC socket {} is already in use by another daemon",
                    path.display()
                ),
            ));
        }
        fs::remove_file(path)?;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

struct ConnectionGuard(Arc<AtomicUsize>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug)]
pub struct IpcServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// Bind `path` and serve read-only IPC queries on a background thread.
    ///
    /// Socket permissions are 0666 because the exposed protocol is read-only
    /// (no control commands). A future control socket should use restricted
    /// permissions.
    pub fn start(path: &Path, state: IpcState) -> io::Result<Self> {
        prepare_socket_path(path)?;
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_path = path.to_path_buf();
        let active_connections = Arc::new(AtomicUsize::new(0));
        let thread = thread::Builder::new()
            .name("vitalguard-rs-ipc".to_string())
            .spawn(move || {
                debug!(path = %thread_path.display(), "read-only IPC socket listening");
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if active_connections.fetch_add(1, Ordering::AcqRel)
                                >= MAX_IPC_CONNECTIONS
                            {
                                active_connections.fetch_sub(1, Ordering::AcqRel);
                                debug!("IPC connection limit reached; rejecting new client");
                                drop(stream);
                                continue;
                            }
                            let state = state.clone();
                            let guard_count = Arc::clone(&active_connections);
                            let spawned = thread::Builder::new()
                                .name("vitalguard-rs-ipc-conn".to_string())
                                .spawn(move || {
                                    let _guard = ConnectionGuard(guard_count);
                                    handle_connection(stream, state);
                                });
                            if spawned.is_err() {
                                active_connections.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            warn!(error = %e, "IPC accept failed");
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })?;

        Ok(Self {
            path: path.to_path_buf(),
            stop,
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_socket(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        std::env::temp_dir().join(format!(
            "vitalguard-rs-ipc-{label}-{}-{id}.sock",
            std::process::id()
        ))
    }

    fn sample_status() -> RuntimeStatus {
        RuntimeStatus {
            schema_version: STATUS_SCHEMA_VERSION,
            updated_at_unix_ms: 123,
            daemon: crate::telemetry::DaemonStatus {
                pid: 42,
                started_at_unix_ms: 100,
                dry_run: false,
                interval_ms: 1000,
                socket: "/run/vitalguard-rs.sock".to_string(),
                gui_config_path: "/etc/vitalguard-rs/50-gui.toml".to_string(),
                config_files: vec!["/etc/vitalguard-rs/10-system.toml".to_string()],
            },
            system: crate::telemetry::SystemStatus {
                mem_total_kb: 1000,
                mem_available_kb: 500,
                mem_free_kb: 300,
                dirty_kb: 1,
                writeback_kb: 0,
                swap_total_kb: 0,
                swap_free_kb: 0,
                io_psi_some_avg10: 0.1,
                io_psi_full_avg10: 0.0,
                cpu_psi_some_avg10: Some(2.0),
                cpu_psi_full_avg10: Some(0.0),
                memory_psi_some_avg10: Some(0.0),
                memory_psi_full_avg10: Some(0.0),
                devices: vec![],
            },
            survival: crate::telemetry::SurvivalStatus {
                state: "idle".to_string(),
                reasons: vec![],
                active_since_unix_ms: None,
                rearm_remaining_secs: 0,
                enabled: true,
            },
            protected_cgroups: vec!["/system.slice/ssh.service".to_string()],
            protection: vec![],
            protected_limits: vec![],
            offenders: vec![],
            applied_limits: vec![],
            configured_processes: vec!["sshd".to_string()],
            managed_processes: vec!["sshd".to_string()],
            managed_throttle_processes: vec![],
            survival_settings: crate::telemetry::SurvivalSettingsStatus::default(),
        }
    }

    fn request(path: &Path, request: Value) -> Value {
        let mut stream = UnixStream::connect(path).expect("connect socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let line = serde_json::to_string(&request).unwrap();
        stream.write_all(line.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        reader.read_line(&mut response).unwrap();
        serde_json::from_str(response.trim()).expect("parse response")
    }

    #[test]
    fn config_file_queries_are_restricted_and_writes_require_root() {
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vitalguard-rs-ipc-config-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("10-test.toml");
        fs::write(&file, "[monitor]\ninterval_ms = 1000\n").unwrap();
        let state = IpcState::new();
        state.set_config_roots(vec![fs::canonicalize(&dir).unwrap()]);
        let list = handle_request(&state, r#"{"cmd":"list_config_files"}"#, Some(1000));
        let list_value: Value = serde_json::from_str(&list.encode()).unwrap();
        assert_eq!(list_value["ok"], true);
        assert_eq!(
            list_value["data"]["files"][0],
            file.display().to_string().as_str()
        );
        let read = handle_request(
            &state,
            &json!({"cmd": "read_config_file", "path": file.display().to_string()}).to_string(),
            Some(1000),
        );
        let read_value: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(read_value["ok"], true);
        assert!(
            read_value["data"]["content"]
                .as_str()
                .unwrap()
                .contains("interval_ms")
        );
        // Unprivileged peer cannot write.
        let write = handle_request(
            &state,
            &json!({
                "cmd": "write_config_file",
                "path": file.display().to_string(),
                "content": "[monitor]\ninterval_ms = 500\n"
            })
            .to_string(),
            Some(1000),
        );
        let write_value: Value = serde_json::from_str(&write.encode()).unwrap();
        assert_eq!(write_value["ok"], false);
        assert!(
            write_value["error"]
                .as_str()
                .unwrap()
                .contains("permission denied")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_process_rules_reports_per_file_rules_and_set_requires_root() {
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vitalguard-rs-ipc-rules-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("10-rules.toml");
        fs::write(
            &file,
            "[protection]\ncritical_processes = [\"sshd\"]\n\n[[priority.rules]]\nclass = \"bulk\"\ncomm = [\"heavy\"]\n\n[[priority.rules]]\nclass = \"interactive\"\ncomm = [\"keep\"]\n",
        )
        .unwrap();
        let state = IpcState::new();
        state.set_config_roots(vec![fs::canonicalize(&dir).unwrap()]);
        let gui_path = dir.join("50-gui.toml");
        state.set_gui_config_path(gui_path.clone());
        let list = handle_request(&state, r#"{"cmd":"list_process_rules"}"#, Some(1000));
        let list_value: Value = serde_json::from_str(&list.encode()).unwrap();
        assert_eq!(list_value["ok"], true);
        let files = list_value["data"]["files"].as_array().unwrap();
        let rules = files
            .iter()
            .find(|f| f["path"] == file.display().to_string().as_str())
            .expect("rules file present");
        assert_eq!(rules["critical_processes"], json!(["sshd"]));
        assert_eq!(rules["throttle_processes"], json!(["heavy"]));
        assert!(
            files
                .iter()
                .any(|f| f["path"] == gui_path.display().to_string().as_str())
        );
        let denied = handle_request(
            &state,
            &json!({
                "cmd": "set_process_rules",
                "path": file.display().to_string(),
                "critical_processes": ["sshd"],
                "throttle_processes": []
            })
            .to_string(),
            Some(1000),
        );
        let denied_value: Value = serde_json::from_str(&denied.encode()).unwrap();
        assert_eq!(denied_value["ok"], false);
        assert!(
            denied_value["error"]
                .as_str()
                .unwrap()
                .contains("permission denied")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serves_status_and_history_over_unix_socket() {
        let path = temp_socket("status");
        let state = IpcState::new();
        state.update_status(sample_status());
        state.push_history(HistoryRecord::event(
            "engaged",
            "active",
            vec!["psi_cpu_some=50%".to_string()],
            vec!["/system.slice/job.service".to_string()],
            None,
        ));
        state.push_history(HistoryRecord::Event {
            ts: 2,
            event: "released".to_string(),
            state: "idle".to_string(),
            reasons: vec![],
            offenders: vec![],
            message: None,
        });
        let server = IpcServer::start(&path, state).expect("start IPC server");
        assert_eq!(server.path(), path.as_path());

        let status = request(&path, json!({"cmd": "status"}));
        assert_eq!(status["ok"], true);
        assert_eq!(status["data"]["survival"]["state"], "idle");
        assert_eq!(status["data"]["daemon"]["pid"], 42);

        let history = request(&path, json!({"cmd": "history", "limit": 10}));
        assert_eq!(history["ok"], true);
        assert_eq!(history["data"].as_array().unwrap().len(), 2);
        assert_eq!(history["data"][0]["event"], "engaged");

        let limited = request(&path, json!({"cmd": "history", "limit": 1}));
        assert_eq!(limited["data"].as_array().unwrap().len(), 1);
        assert_eq!(limited["data"][0]["event"], "released");

        let ping = request(&path, json!({"cmd": "ping"}));
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["data"]["protocol_version"], IPC_PROTOCOL_VERSION);

        drop(server);
        assert!(!path.exists(), "socket file should be removed on drop");
    }

    #[test]
    fn live_probe_refreshes_system_fields_and_serializes_once() {
        use crate::collector::SystemProbe;
        use crate::core::model::{MemoryStats, PsiLine, PsiStats};

        let state = IpcState::new();
        state.update_status(sample_status());
        let line = |avg10: f64| PsiLine {
            avg10,
            avg60: 0.0,
            avg300: 0.0,
            total: 0,
        };
        let psi = |avg10: f64| PsiStats {
            some: line(avg10),
            full: line(0.0),
        };
        let probe = SystemProbe {
            psi: psi(1.5),
            cpu_pressure: Some(psi(12.5)),
            memory_pressure: Some(psi(0.25)),
            memory: Some(MemoryStats {
                total_kb: 2048,
                available_kb: 1024,
                free_kb: 512,
                dirty_kb: 7,
                writeback_kb: 3,
                swap_total_kb: 0,
                swap_free_kb: 0,
            }),
        };
        state.refresh_system_status(&probe, 456);
        let json = state.status_json().unwrap().expect("status json");
        let cached = state.status_json().unwrap().expect("cached status json");
        assert!(Arc::ptr_eq(&json, &cached), "status JSON should be cached");
        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["updated_at_unix_ms"], 456);
        assert_eq!(parsed["system"]["mem_available_kb"], 1024);
        assert_eq!(parsed["system"]["cpu_psi_some_avg10"], 12.5);
        assert_eq!(parsed["system"]["io_psi_some_avg10"], 1.5);
        assert_eq!(
            parsed["system"]["devices"].as_array().unwrap().len(),
            sample_status().system.devices.len()
        );
    }

    #[test]
    fn rejects_invalid_request_and_unavailable_status() {
        let path = temp_socket("invalid");
        let state = IpcState::new();
        let server = IpcServer::start(&path, state).expect("start IPC server");

        let bad = request(&path, json!({"cmd": "bogus"}));
        assert_eq!(bad["ok"], false);
        assert!(bad["error"].as_str().unwrap().contains("invalid request"));

        let status = request(&path, json!({"cmd": "status"}));
        assert_eq!(status["ok"], false);
        assert!(status["error"].as_str().unwrap().contains("not available"));

        drop(server);
    }

    #[test]
    fn refuses_to_replace_live_socket() {
        let path = temp_socket("live");
        let first = IpcServer::start(&path, IpcState::new()).expect("first server");
        let err = IpcServer::start(&path, IpcState::new()).expect_err("must refuse live socket");
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        drop(first);
        let _ = fs::remove_file(&path);
    }
    #[test]
    fn control_requests_are_queued_and_answered() {
        let state = IpcState::new();
        let sender = state.clone();
        let handle = thread::spawn(move || {
            sender.submit_set_protected_processes(vec!["my-app".to_string()])
        });
        let mut request = None;
        for _ in 0..100 {
            let mut pending = state.take_control_requests();
            if let Some(req) = pending.pop() {
                request = Some(req);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let request = request.expect("control request queued");
        match request.kind {
            ControlRequestKind::Protection { processes, .. } => {
                assert_eq!(processes, Some(vec!["my-app".to_string()]));
            }
            _ => panic!("expected protection request"),
        }
        request.reply.send(Ok("saved".to_string())).unwrap();
        assert_eq!(handle.join().unwrap(), Ok("saved".to_string()));
    }

    #[test]
    fn control_requires_root() {
        assert!(control_allowed_uid(Some(0)));
        assert!(!control_allowed_uid(None));
        assert!(!control_allowed_uid(Some(1000)));
        assert!(!control_allowed_uid(Some(u32::MAX)));
        let denied = handle_request(
            &IpcState::new(),
            r#"{"cmd":"set_protected_processes","processes":["x"]}"#,
            Some(1000),
        );
        assert!(!denied.ok);
        assert!(denied.error.unwrap().contains("permission denied"));
        let denied = handle_request(
            &IpcState::new(),
            r#"{"cmd":"set_protection_settings","processes":["x"],"survival":{"max_offenders":4}}"#,
            Some(1000),
        );
        assert!(!denied.ok);
        assert!(denied.error.unwrap().contains("permission denied"));
    }
}
