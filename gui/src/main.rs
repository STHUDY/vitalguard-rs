mod ipc;
mod model;
mod settings;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::theme::Palette;
use iced::widget::canvas::{self, Frame, Path, Stroke};
use iced::widget::{
    button, canvas as canvas_widget, checkbox, column, container, mouse_area, progress_bar, row,
    rule, scrollable, space, text, text_input,
};
use iced::{
    Alignment, Border, Color, Element, Fill, Font, Length, Point, Rectangle, Size, Subscription,
    Task, Theme, mouse, window,
};

use model::{
    AppliedLimitStatus, HistoryRecord, HistorySample, OffenderStatus, ProcessInfoStatus,
    ProtectedLimitStatus, RuntimeStatus, SurvivalSettingsStatus,
};
use settings::NotifySettings;

type El<'a> = Element<'a, Message>;
type Card<'a> = iced::widget::Container<'a, Message>;

// Neutral dark palette: minimal blue cast, unified across sidebar and pages.
const C_BG: Color = Color::from_rgb(0.070, 0.072, 0.077);
const C_PANEL: Color = Color::from_rgb(0.108, 0.111, 0.118);
const C_PANEL_2: Color = Color::from_rgb(0.141, 0.145, 0.154);
const C_BORDER: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.10);
const C_TEXT: Color = Color::from_rgb(0.910, 0.916, 0.925);
const C_MUTED: Color = Color::from_rgb(0.608, 0.624, 0.646);
const C_MUTED_2: Color = Color::from_rgb(0.447, 0.467, 0.494);
const C_ACCENT: Color = Color::from_rgb(0.30, 0.78, 0.74);
const C_CYAN: Color = Color::from_rgb(0.30, 0.78, 0.74);
const C_GREEN: Color = Color::from_rgb(0.29, 0.76, 0.55);
const C_AMBER: Color = Color::from_rgb(0.93, 0.72, 0.24);
const C_RED: Color = Color::from_rgb(0.92, 0.43, 0.46);
const C_VIOLET: Color = Color::from_rgb(0.66, 0.58, 0.92);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Limits,
    Processes,
    History,
    Settings,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "总览",
            Tab::Limits => "当前限制",
            Tab::Processes => "保活进程",
            Tab::History => "历史记录",
            Tab::Settings => "通知设置",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ParamField {
    SampleMs,
    MemRatioPct,
    MemMinMiB,
    CpuPsiPct,
    TriggerSamples,
    ReleaseSamples,
    CooldownSecs,
    RearmSecs,
    ReleaseMarginPct,
    ReleasePressurePct,
    MaxOffenders,
    ReserveCpus,
    IoReadMiB,
    IoWriteMiB,
    IoReadIops,
    IoWriteIops,
}

impl ParamField {
    const ALL: [Self; 16] = [
        Self::SampleMs,
        Self::MemRatioPct,
        Self::MemMinMiB,
        Self::CpuPsiPct,
        Self::TriggerSamples,
        Self::ReleaseSamples,
        Self::CooldownSecs,
        Self::RearmSecs,
        Self::ReleaseMarginPct,
        Self::ReleasePressurePct,
        Self::MaxOffenders,
        Self::ReserveCpus,
        Self::IoReadMiB,
        Self::IoWriteMiB,
        Self::IoReadIops,
        Self::IoWriteIops,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::SampleMs => "采样周期",
            Self::MemRatioPct => "内存触发比例",
            Self::MemMinMiB => "最小可用内存",
            Self::CpuPsiPct => "CPU PSI 阈值",
            Self::TriggerSamples => "连续触发次数",
            Self::ReleaseSamples => "连续释放确认",
            Self::CooldownSecs => "最短保活时间",
            Self::RearmSecs => "重新触发冷却",
            Self::ReleaseMarginPct => "释放内存迟滞",
            Self::ReleasePressurePct => "PSI 释放阈值",
            Self::MaxOffenders => "最大限制对象数",
            Self::ReserveCpus => "保留 CPU 核数",
            Self::IoReadMiB => "限制读速率",
            Self::IoWriteMiB => "限制写速率",
            Self::IoReadIops => "限制读 IOPS",
            Self::IoWriteIops => "限制写 IOPS",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::SampleMs => "ms",
            Self::MemRatioPct
            | Self::CpuPsiPct
            | Self::ReleaseMarginPct
            | Self::ReleasePressurePct => "%",
            Self::MemMinMiB => "MiB",
            Self::IoReadMiB | Self::IoWriteMiB => "MiB/s",
            Self::CooldownSecs | Self::RearmSecs => "秒",
            Self::ReserveCpus => "核",
            _ => "数值",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::SampleMs => "Active 期全量复核周期（200–5000 ms）",
            Self::MemRatioPct => "MemAvailable 低于 此比例×总内存 时触发",
            Self::MemMinMiB => "内存触发阈值的绝对下限",
            Self::CpuPsiPct => "CPU PSI some avg10 高于此值触发",
            Self::TriggerSamples => "连续满足多少次后才进入保活",
            Self::ReleaseSamples => "连续 calm 多少次后开始分级释放",
            Self::CooldownSecs => "进入保活后的最短持续时间",
            Self::RearmSecs => "释放后至少等待多久才可再次进入",
            Self::ReleaseMarginPct => "释放需高于触发阈值 1.5%×总内存（迟滞）",
            Self::ReleasePressurePct => "PSI 需降到触发阈值的此比例以下才算 calm",
            Self::MaxOffenders => "每次最多限制的重负载 cgroup 数",
            Self::ReserveCpus => "为系统/SSH 保留的 CPU 核数",
            Self::IoReadMiB => "offender 读带宽上限（MiB/s）",
            Self::IoWriteMiB => "offender 写带宽上限（MiB/s）",
            Self::IoReadIops => "offender 读 IOPS 上限",
            Self::IoWriteIops => "offender 写 IOPS 上限",
        }
    }

    fn format_value(self, s: &SurvivalSettingsStatus) -> String {
        match self {
            Self::SampleMs => s.sample_ms.to_string(),
            Self::MemRatioPct => fmt_num(s.mem_available_min_ratio * 100.0),
            Self::MemMinMiB => (s.mem_available_min_bytes / (1024 * 1024)).to_string(),
            Self::CpuPsiPct => fmt_num(s.cpu_pressure_high),
            Self::TriggerSamples => s.trigger_samples.to_string(),
            Self::ReleaseSamples => s.release_samples.to_string(),
            Self::CooldownSecs => s.cooldown_secs.to_string(),
            Self::RearmSecs => s.rearm_secs.to_string(),
            Self::ReleaseMarginPct => fmt_num(s.release_mem_margin_ratio * 100.0),
            Self::ReleasePressurePct => fmt_num(s.release_pressure_ratio * 100.0),
            Self::MaxOffenders => s.max_offenders.to_string(),
            Self::ReserveCpus => fmt_num(s.reserve_cpus),
            Self::IoReadMiB => fmt_num(s.offender_io_read_bps as f64 / (1024.0 * 1024.0)),
            Self::IoWriteMiB => fmt_num(s.offender_io_write_bps as f64 / (1024.0 * 1024.0)),
            Self::IoReadIops => s.offender_io_read_iops.to_string(),
            Self::IoWriteIops => s.offender_io_write_iops.to_string(),
        }
    }
}

fn fmt_num(v: f64) -> String {
    if (v.fract()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectionLevel {
    Light,
    Balanced,
    Strict,
    Custom,
}

impl ProtectionLevel {
    const PRESETS: [Self; 3] = [Self::Light, Self::Balanced, Self::Strict];

    fn label(self) -> &'static str {
        match self {
            Self::Light => "轻度保护",
            Self::Balanced => "均衡保护",
            Self::Strict => "严格保护",
            Self::Custom => "自定义",
        }
    }

    fn desc(self) -> &'static str {
        match self {
            Self::Light => "更晚触发、更宽松的限制；适合高性能桌面或对性能最敏感的场景。",
            Self::Balanced => "默认推荐值：在响应速度、平滑退出与系统开销之间平衡。",
            Self::Strict => "更早触发、更紧的限制与更长的平滑退出；适合小内存或高压力主机。",
            Self::Custom => "当前参数由你手动调整，保存后由守护进程校验并生效。",
        }
    }

    fn values(self) -> SurvivalSettingsStatus {
        let mut s = SurvivalSettingsStatus::default();
        match self {
            Self::Light => {
                s.mem_available_min_ratio = 0.07;
                s.mem_available_min_bytes = 64 * 1024 * 1024;
                s.cpu_pressure_high = 55.0;
                s.trigger_samples = 3;
                s.release_samples = 6;
                s.cooldown_secs = 4;
                s.rearm_secs = 8;
                s.release_mem_margin_ratio = 0.010;
                s.release_pressure_ratio = 0.70;
                s.max_offenders = 2;
                s.reserve_cpus = 1.0;
                s.offender_io_read_bps = 30 * 1024 * 1024;
                s.offender_io_write_bps = 10 * 1024 * 1024;
                s.offender_io_read_iops = 1000;
                s.offender_io_write_iops = 500;
            }
            Self::Balanced => {}
            Self::Strict => {
                s.mem_available_min_ratio = 0.15;
                s.mem_available_min_bytes = 256 * 1024 * 1024;
                s.cpu_pressure_high = 30.0;
                s.trigger_samples = 1;
                s.release_samples = 12;
                s.cooldown_secs = 8;
                s.rearm_secs = 15;
                s.release_mem_margin_ratio = 0.020;
                s.release_pressure_ratio = 0.70;
                s.max_offenders = 5;
                s.reserve_cpus = 1.5;
                s.offender_io_read_bps = 25 * 1024 * 1024;
                s.offender_io_write_bps = 10 * 1024 * 1024;
                s.offender_io_read_iops = 1000;
                s.offender_io_write_iops = 500;
            }
            Self::Custom => {}
        }
        s
    }
}

fn editable_settings_equal(a: &SurvivalSettingsStatus, b: &SurvivalSettingsStatus) -> bool {
    a.sample_ms == b.sample_ms
        && (a.mem_available_min_ratio - b.mem_available_min_ratio).abs() < 1e-9
        && a.mem_available_min_bytes == b.mem_available_min_bytes
        && (a.cpu_pressure_high - b.cpu_pressure_high).abs() < 1e-9
        && a.trigger_samples == b.trigger_samples
        && a.release_samples == b.release_samples
        && a.cooldown_secs == b.cooldown_secs
        && a.rearm_secs == b.rearm_secs
        && (a.release_mem_margin_ratio - b.release_mem_margin_ratio).abs() < 1e-9
        && (a.release_pressure_ratio - b.release_pressure_ratio).abs() < 1e-9
        && a.max_offenders == b.max_offenders
        && (a.reserve_cpus - b.reserve_cpus).abs() < 1e-9
        && a.apply_io_limits == b.apply_io_limits
        && a.offender_io_read_bps == b.offender_io_read_bps
        && a.offender_io_write_bps == b.offender_io_write_bps
        && a.offender_io_read_iops == b.offender_io_read_iops
        && a.offender_io_write_iops == b.offender_io_write_iops
        && a.enable_memory_max == b.enable_memory_max
}

fn detect_level(s: &SurvivalSettingsStatus) -> ProtectionLevel {
    for level in ProtectionLevel::PRESETS {
        if editable_settings_equal(s, &level.values()) {
            return level;
        }
    }
    ProtectionLevel::Custom
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum Message {
    Tick,
    Refresh,
    Tab(Tab),
    StatusLoaded(Result<RuntimeStatus, String>),
    HistoryLoaded(Result<Vec<HistoryRecord>, String>),
    ProcessesLoaded(Result<Vec<ProcessInfoStatus>, String>),
    SearchChanged(String),
    ShowSkipped(bool),
    CustomChanged(String),
    AddCustom,
    ToggleProcess(String),
    RemoveSelected(String),
    ResetSelection,
    SaveProcesses,
    Saved(Result<String, String>),
    SelectProtectionLevel(ProtectionLevel),
    ParamChanged(ParamField, String),
    ToggleApplyIoLimits(bool),
    ToggleMemoryMax(bool),
    ResetParams,
    RangeSelected(usize),
    NotifyEnabled(bool),
    NotifyDesktop(bool),
    NotifyEngage(bool),
    NotifyRelease(bool),
    SaveNotify,
    ReloadNotify,
    NotifySaved(Result<PathBuf, String>),
    WindowId(Option<window::Id>),
    WindowOpened(window::Id),
    DragWindow,
    MinimizeWindow,
    ToggleMaximize,
    CloseWindow,
    ResizeWindow,
}

struct Feedback {
    ok: bool,
    text: String,
}

struct App {
    tab: Tab,
    status: Option<RuntimeStatus>,
    status_error: Option<String>,
    history: Vec<HistoryRecord>,
    history_error: Option<String>,
    processes: Vec<ProcessInfoStatus>,
    processes_error: Option<String>,
    online: bool,
    now_ms: u64,
    search: String,
    show_skipped: bool,
    custom_pattern: String,
    selected: BTreeSet<String>,
    dirty: bool,
    synced_managed: Vec<String>,
    saving: bool,
    feedback: Option<Feedback>,
    params: BTreeMap<ParamField, String>,
    apply_io_limits: bool,
    enable_memory_max: bool,
    protection_level: ProtectionLevel,
    params_dirty: bool,
    range_idx: usize,
    status_inflight: bool,
    history_inflight: bool,
    processes_inflight: bool,
    last_history: Instant,
    last_processes: Instant,
    notify: NotifySettings,
    notify_path: PathBuf,
    notify_exists: bool,
    notify_dirty: bool,
    notify_saving: bool,
    notify_feedback: Option<Feedback>,
    notify_error: Option<String>,
    window_id: Option<window::Id>,
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let now = Instant::now();
        let loaded_settings = settings::load();
        let defaults = SurvivalSettingsStatus::default();
        let params = ParamField::ALL
            .iter()
            .map(|field| (*field, field.format_value(&defaults)))
            .collect();
        let state = Self {
            tab: Tab::Overview,
            status: None,
            status_error: None,
            history: Vec::new(),
            history_error: None,
            processes: Vec::new(),
            processes_error: None,
            online: false,
            now_ms: now_unix_ms(),
            search: String::new(),
            show_skipped: false,
            custom_pattern: String::new(),
            selected: BTreeSet::new(),
            dirty: false,
            synced_managed: Vec::new(),
            saving: false,
            feedback: None,
            params,
            apply_io_limits: defaults.apply_io_limits,
            enable_memory_max: defaults.enable_memory_max,
            protection_level: ProtectionLevel::Balanced,
            params_dirty: false,
            range_idx: 1,
            status_inflight: true,
            history_inflight: true,
            processes_inflight: true,
            last_history: now,
            last_processes: now,
            notify: loaded_settings.settings,
            notify_path: loaded_settings.path,
            notify_exists: loaded_settings.exists,
            notify_dirty: false,
            notify_saving: false,
            notify_feedback: None,
            notify_error: loaded_settings.error,
            window_id: None,
        };
        let tasks = Task::batch([
            Task::perform(async { ipc::fetch_status() }, Message::StatusLoaded),
            Task::perform(async { ipc::fetch_history(4000) }, Message::HistoryLoaded),
            Task::perform(async { ipc::fetch_processes() }, Message::ProcessesLoaded),
            window::latest().map(Message::WindowId),
        ]);
        (state, tasks)
    }

    fn subscription(_state: &Self) -> Subscription<Message> {
        Subscription::batch([
            iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick),
            window::open_events().map(Message::WindowOpened),
        ])
    }

    fn sync_managed(&mut self, status: &RuntimeStatus) {
        if !self.dirty && status.managed_processes != self.synced_managed {
            self.synced_managed = status.managed_processes.clone();
            self.selected = status.managed_processes.iter().cloned().collect();
        }
    }

    fn apply_survival_to_form(&mut self, settings: &SurvivalSettingsStatus) {
        self.params = ParamField::ALL
            .iter()
            .map(|field| (*field, field.format_value(settings)))
            .collect();
        self.apply_io_limits = settings.apply_io_limits;
        self.enable_memory_max = settings.enable_memory_max;
        self.protection_level = detect_level(settings);
    }

    fn sync_survival_form(&mut self, status: &RuntimeStatus) {
        if !self.params_dirty && !self.saving {
            self.apply_survival_to_form(&status.survival_settings);
        }
    }

    fn has_unsaved_changes(&self) -> bool {
        self.dirty || self.params_dirty
    }

    fn build_survival_settings(&self) -> Result<SurvivalSettingsStatus, String> {
        let raw = |field: ParamField| self.params.get(&field).map(|s| s.trim()).unwrap_or("");
        let parse_u64 = |field: ParamField| -> Result<u64, String> {
            raw(field)
                .parse::<u64>()
                .map_err(|_| format!("{} 必须是非负整数", field.label()))
        };
        let parse_f64 = |field: ParamField| -> Result<f64, String> {
            let value = raw(field)
                .parse::<f64>()
                .map_err(|_| format!("{} 必须是数字", field.label()))?;
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{} 必须是非负有限数字", field.label()));
            }
            Ok(value)
        };
        let mem_ratio_pct = parse_f64(ParamField::MemRatioPct)?;
        if mem_ratio_pct > 100.0 {
            return Err("内存触发比例必须在 0–100% 之间".to_string());
        }
        let cpu_psi = parse_f64(ParamField::CpuPsiPct)?;
        if cpu_psi > 100.0 {
            return Err("CPU PSI 阈值必须在 0–100% 之间".to_string());
        }
        let release_margin_pct = parse_f64(ParamField::ReleaseMarginPct)?;
        if release_margin_pct > 25.0 {
            return Err("释放内存迟滞必须在 0–25% 之间".to_string());
        }
        let release_pressure_pct = parse_f64(ParamField::ReleasePressurePct)?;
        if release_pressure_pct > 100.0 {
            return Err("PSI 释放阈值必须在 0–100% 之间".to_string());
        }
        let sample_ms = parse_u64(ParamField::SampleMs)?;
        if !(200..=5000).contains(&sample_ms) {
            return Err("采样周期必须在 200–5000 ms 之间".to_string());
        }
        let trigger_samples = parse_u64(ParamField::TriggerSamples)?;
        if !(1..=1000).contains(&trigger_samples) {
            return Err("连续触发次数必须在 1–1000 之间".to_string());
        }
        let release_samples = parse_u64(ParamField::ReleaseSamples)?;
        if !(1..=10000).contains(&release_samples) {
            return Err("连续释放确认必须在 1–10000 之间".to_string());
        }
        let cooldown_secs = parse_u64(ParamField::CooldownSecs)?;
        let rearm_secs = parse_u64(ParamField::RearmSecs)?;
        if cooldown_secs > 86400 || rearm_secs > 86400 {
            return Err("冷却/最短保活时间不能超过 86400 秒".to_string());
        }
        let max_offenders = parse_u64(ParamField::MaxOffenders)?;
        if !(1..=64).contains(&max_offenders) {
            return Err("最大限制对象数必须在 1–64 之间".to_string());
        }
        let reserve_cpus = parse_f64(ParamField::ReserveCpus)?;
        if reserve_cpus > 1024.0 {
            return Err("保留 CPU 核数过大".to_string());
        }
        let mem_min_mib = parse_u64(ParamField::MemMinMiB)?;
        let mem_available_min_bytes = mem_min_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| "最小可用内存数值过大".to_string())?;
        let io_read_mib = parse_f64(ParamField::IoReadMiB)?;
        let io_write_mib = parse_f64(ParamField::IoWriteMiB)?;
        let mib = 1024.0 * 1024.0;
        let to_bps = |v: f64, label: &str| -> Result<u64, String> {
            let bytes = (v * mib).round();
            if bytes > 1099511627776.0 {
                return Err(format!("{label} 数值过大"));
            }
            Ok(bytes as u64)
        };
        Ok(SurvivalSettingsStatus {
            sample_ms,
            mem_available_min_ratio: mem_ratio_pct / 100.0,
            mem_available_min_bytes,
            cpu_pressure_high: cpu_psi,
            trigger_samples: trigger_samples as u32,
            release_samples: release_samples as u32,
            cooldown_secs,
            rearm_secs,
            release_mem_margin_ratio: release_margin_pct / 100.0,
            release_pressure_ratio: release_pressure_pct / 100.0,
            max_offenders: max_offenders as usize,
            reserve_cpus,
            apply_io_limits: self.apply_io_limits,
            offender_io_read_bps: to_bps(io_read_mib, "限制读速率")?,
            offender_io_write_bps: to_bps(io_write_mib, "限制写速率")?,
            offender_io_read_iops: parse_u64(ParamField::IoReadIops)?,
            offender_io_write_iops: parse_u64(ParamField::IoWriteIops)?,
            enable_memory_max: self.enable_memory_max,
        })
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                self.now_ms = now_unix_ms();
                self.online = self
                    .status
                    .as_ref()
                    .is_some_and(|s| is_online(s, self.now_ms));
                let mut tasks = Vec::new();
                if !self.status_inflight {
                    self.status_inflight = true;
                    tasks.push(Task::perform(
                        async { ipc::fetch_status() },
                        Message::StatusLoaded,
                    ));
                }
                if matches!(self.tab, Tab::History | Tab::Overview)
                    && !self.history_inflight
                    && self.last_history.elapsed() >= Duration::from_secs(10)
                {
                    self.history_inflight = true;
                    self.last_history = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_history(4000) },
                        Message::HistoryLoaded,
                    ));
                }
                if self.tab == Tab::Processes
                    && !self.processes_inflight
                    && self.last_processes.elapsed() >= Duration::from_secs(10)
                {
                    self.processes_inflight = true;
                    self.last_processes = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_processes() },
                        Message::ProcessesLoaded,
                    ));
                }
                Task::batch(tasks)
            }
            Message::Refresh => {
                let mut tasks = Vec::new();
                if !self.status_inflight {
                    self.status_inflight = true;
                    tasks.push(Task::perform(
                        async { ipc::fetch_status() },
                        Message::StatusLoaded,
                    ));
                }
                if !self.history_inflight {
                    self.history_inflight = true;
                    self.last_history = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_history(4000) },
                        Message::HistoryLoaded,
                    ));
                }
                if !self.processes_inflight {
                    self.processes_inflight = true;
                    self.last_processes = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_processes() },
                        Message::ProcessesLoaded,
                    ));
                }
                Task::batch(tasks)
            }
            Message::Tab(tab) => {
                self.tab = tab;
                if tab == Tab::Settings && !self.notify_dirty {
                    let loaded = settings::load();
                    self.notify = loaded.settings;
                    self.notify_path = loaded.path;
                    self.notify_exists = loaded.exists;
                    self.notify_error = loaded.error;
                    self.notify_feedback = None;
                }
                let mut tasks = Vec::new();
                let want_history = tab == Tab::History
                    || (tab == Tab::Overview
                        && self.last_history.elapsed() >= Duration::from_secs(10));
                if want_history && !self.history_inflight {
                    self.history_inflight = true;
                    self.last_history = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_history(4000) },
                        Message::HistoryLoaded,
                    ));
                }
                if tab == Tab::Processes && !self.processes_inflight {
                    self.processes_inflight = true;
                    self.last_processes = Instant::now();
                    tasks.push(Task::perform(
                        async { ipc::fetch_processes() },
                        Message::ProcessesLoaded,
                    ));
                }
                Task::batch(tasks)
            }
            Message::StatusLoaded(result) => {
                self.status_inflight = false;
                self.now_ms = now_unix_ms();
                match result {
                    Ok(status) => {
                        self.online = is_online(&status, self.now_ms);
                        self.status_error = None;
                        self.sync_survival_form(&status);
                        self.sync_managed(&status);
                        self.status = Some(status);
                    }
                    Err(e) => {
                        self.status_error = Some(e);
                        if let Some(status) = &self.status {
                            self.online = is_online(status, self.now_ms);
                        } else {
                            self.online = false;
                        }
                    }
                }
                Task::none()
            }
            Message::HistoryLoaded(result) => {
                self.history_inflight = false;
                match result {
                    Ok(mut records) => {
                        records.sort_by_key(HistoryRecord::ts);
                        self.history = records;
                        self.history_error = None;
                    }
                    Err(e) => self.history_error = Some(e),
                }
                Task::none()
            }
            Message::ProcessesLoaded(result) => {
                self.processes_inflight = false;
                match result {
                    Ok(list) => {
                        self.processes = list;
                        self.processes_error = None;
                    }
                    Err(e) => self.processes_error = Some(e),
                }
                Task::none()
            }
            Message::SearchChanged(value) => {
                self.search = value;
                Task::none()
            }
            Message::ShowSkipped(value) => {
                self.show_skipped = value;
                Task::none()
            }
            Message::CustomChanged(value) => {
                self.custom_pattern = value;
                Task::none()
            }
            Message::AddCustom => {
                let value = self.custom_pattern.trim().to_string();
                if value.is_empty() {
                    return Task::none();
                }
                if value.chars().count() > 200 || value.chars().any(char::is_control) {
                    self.feedback = Some(Feedback {
                        ok: false,
                        text: "匹配规则不能超过 200 个字符，且不能包含控制字符".to_string(),
                    });
                    return Task::none();
                }
                if !value.chars().any(|c| c.is_alphanumeric()) {
                    self.feedback = Some(Feedback {
                        ok: false,
                        text: "匹配规则必须包含至少一个字母/数字/汉字等实际进程名字符，不能只填通配符或路径分隔符（如 *、?、/*）".to_string(),
                    });
                    return Task::none();
                }
                self.selected.insert(value);
                self.custom_pattern.clear();
                self.dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::ToggleProcess(comm) => {
                if !self.selected.remove(&comm) {
                    self.selected.insert(comm);
                }
                self.dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::RemoveSelected(pattern) => {
                self.selected.remove(&pattern);
                self.dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::ResetSelection => {
                if let Some(status) = &self.status {
                    self.selected = status.managed_processes.iter().cloned().collect();
                    self.dirty = false;
                    self.feedback = None;
                }
                Task::none()
            }
            Message::SaveProcesses => {
                if self.saving {
                    return Task::none();
                }
                let survival = match self.build_survival_settings() {
                    Ok(settings) => settings,
                    Err(e) => {
                        self.feedback = Some(Feedback { ok: false, text: e });
                        return Task::none();
                    }
                };
                self.saving = true;
                self.feedback = None;
                let list: Vec<String> = self.selected.iter().cloned().collect();
                Task::perform(
                    async move { ipc::save_protection_settings(list, survival) },
                    Message::Saved,
                )
            }
            Message::Saved(result) => {
                self.saving = false;
                match result {
                    Ok(msg) => {
                        self.dirty = false;
                        self.params_dirty = false;
                        self.feedback = Some(Feedback {
                            ok: true,
                            text: msg,
                        });
                        Task::perform(async { ipc::fetch_status() }, Message::StatusLoaded)
                    }
                    Err(e) => {
                        self.feedback = Some(Feedback { ok: false, text: e });
                        Task::none()
                    }
                }
            }
            Message::SelectProtectionLevel(level) => {
                if !matches!(level, ProtectionLevel::Custom) {
                    let values = level.values();
                    self.apply_survival_to_form(&values);
                    self.protection_level = level;
                    self.params_dirty = true;
                    self.feedback = None;
                }
                Task::none()
            }
            Message::ParamChanged(field, value) => {
                self.params.insert(field, value);
                self.protection_level = ProtectionLevel::Custom;
                self.params_dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::ToggleApplyIoLimits(value) => {
                self.apply_io_limits = value;
                self.protection_level = ProtectionLevel::Custom;
                self.params_dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::ToggleMemoryMax(value) => {
                self.enable_memory_max = value;
                self.protection_level = ProtectionLevel::Custom;
                self.params_dirty = true;
                self.feedback = None;
                Task::none()
            }
            Message::ResetParams => {
                let defaults = self
                    .status
                    .as_ref()
                    .map(|s| s.survival_settings.clone())
                    .unwrap_or_default();
                self.apply_survival_to_form(&defaults);
                self.params_dirty = false;
                self.feedback = None;
                Task::none()
            }
            Message::RangeSelected(idx) => {
                self.range_idx = idx;
                Task::none()
            }
            Message::NotifyEnabled(value) => {
                self.notify.enabled = value;
                self.notify_dirty = true;
                self.notify_feedback = None;
                Task::none()
            }
            Message::NotifyDesktop(value) => {
                self.notify.desktop = value;
                self.notify_dirty = true;
                self.notify_feedback = None;
                Task::none()
            }
            Message::NotifyEngage(value) => {
                self.notify.on_engage = value;
                self.notify_dirty = true;
                self.notify_feedback = None;
                Task::none()
            }
            Message::NotifyRelease(value) => {
                self.notify.on_release = value;
                self.notify_dirty = true;
                self.notify_feedback = None;
                Task::none()
            }
            Message::ReloadNotify => {
                let loaded = settings::load();
                self.notify = loaded.settings;
                self.notify_path = loaded.path;
                self.notify_exists = loaded.exists;
                self.notify_error = loaded.error;
                self.notify_dirty = false;
                self.notify_feedback = None;
                Task::none()
            }
            Message::SaveNotify => {
                if self.notify_saving {
                    return Task::none();
                }
                self.notify_saving = true;
                self.notify_feedback = None;
                let settings = self.notify;
                Task::perform(
                    async move { settings::save(&settings) },
                    Message::NotifySaved,
                )
            }
            Message::NotifySaved(result) => {
                self.notify_saving = false;
                match result {
                    Ok(path) => {
                        self.notify_path = path.clone();
                        self.notify_exists = true;
                        self.notify_dirty = false;
                        self.notify_error = None;
                        self.notify_feedback = Some(Feedback {
                            ok: true,
                            text: format!("已保存通知设置到 {}", path.display()),
                        });
                    }
                    Err(e) => {
                        self.notify_feedback = Some(Feedback { ok: false, text: e });
                    }
                }
                Task::none()
            }
            Message::WindowId(id) => {
                if self.window_id.is_none() {
                    self.window_id = id;
                }
                Task::none()
            }
            Message::WindowOpened(id) => {
                self.window_id = Some(id);
                Task::none()
            }
            Message::DragWindow => match self.window_id {
                Some(id) => window::drag(id),
                None => Task::none(),
            },
            Message::MinimizeWindow => match self.window_id {
                Some(id) => window::minimize(id, true),
                None => Task::none(),
            },
            Message::ToggleMaximize => match self.window_id {
                Some(id) => window::toggle_maximize(id),
                None => Task::none(),
            },
            Message::CloseWindow => match self.window_id {
                Some(id) => window::close(id),
                None => Task::none(),
            },
            Message::ResizeWindow => match self.window_id {
                Some(id) => window::drag_resize(id, window::Direction::SouthEast),
                None => Task::none(),
            },
        }
    }

    fn view(&self) -> El<'_> {
        let content: El<'_> = match self.tab {
            Tab::Overview => self.view_overview(),
            Tab::Limits => self.view_limits(),
            Tab::Processes => self.view_processes(),
            Tab::History => self.view_history(),
            Tab::Settings => self.view_settings(),
        };

        container(
            column![
                self.view_topbar(),
                container(scrollable(container(content).padding([16, 24]).width(Fill)))
                    .height(Fill)
                    .width(Fill)
                    .style(main_content_style),
                self.view_statusbar(),
            ]
            .width(Fill)
            .height(Fill),
        )
        .width(Fill)
        .height(Fill)
        .style(root_style)
        .into()
    }

    fn nav_button(&self, tab: Tab) -> El<'_> {
        let active = self.tab == tab;
        button(
            text(tab.label())
                .size(13)
                .color(if active { C_TEXT } else { C_MUTED }),
        )
        .padding([8, 14])
        .style(move |theme, status| nav_button_style(theme, status, active))
        .on_press(Message::Tab(tab))
        .into()
    }

    fn view_topbar(&self) -> El<'_> {
        let state_label = if self.status.is_none() {
            "未检测到守护进程"
        } else if self.online {
            "守护进程在线"
        } else {
            "数据已过期"
        };
        let pill_tone = if self.status.is_none() {
            C_AMBER
        } else if self.online {
            C_GREEN
        } else {
            C_RED
        };
        let pill = container(
            row![
                text("●").size(11).color(pill_tone),
                text(state_label).size(12).color(C_MUTED),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 11])
        .style(move |_| pill_style(pill_tone));

        let brand = mouse_area(
            row![
                container(text("◆").size(16).color(Color::from_rgb(0.06, 0.08, 0.08)))
                    .padding([5, 7])
                    .style(mark_style),
                text("vitalguard-rs").size(16).color(C_TEXT),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .on_press(Message::DragWindow)
        .on_double_click(Message::ToggleMaximize)
        .interaction(mouse::Interaction::Grab);

        let tabs = row![
            self.nav_button(Tab::Overview),
            self.nav_button(Tab::Limits),
            self.nav_button(Tab::Processes),
            self.nav_button(Tab::History),
            self.nav_button(Tab::Settings),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let drag_spacer = mouse_area(
            container(space::horizontal().width(Fill))
                .width(Fill)
                .height(32),
        )
        .on_press(Message::DragWindow)
        .on_double_click(Message::ToggleMaximize)
        .interaction(mouse::Interaction::Grab);

        let window_controls = row![
            window_button("—", Message::MinimizeWindow, false),
            window_button("□", Message::ToggleMaximize, false),
            window_button("✕", Message::CloseWindow, true),
        ]
        .spacing(2)
        .align_y(Alignment::Center);

        container(
            row![
                brand,
                space::horizontal().width(18),
                tabs,
                drag_spacer,
                row![
                    pill,
                    button(text("刷新").size(12).color(C_TEXT))
                        .padding([7, 12])
                        .style(secondary_button)
                        .on_press(Message::Refresh),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                space::horizontal().width(6),
                window_controls,
            ]
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .padding([8, 14])
        .width(Fill)
        .style(topbar_style)
        .into()
    }

    fn view_statusbar(&self) -> El<'_> {
        let socket = self
            .status
            .as_ref()
            .map(|s| s.daemon.socket.clone())
            .unwrap_or_else(|| "/run/vitalguard-rs.sock".to_string());
        let mut items: Vec<El<'_>> = vec![
            text(format!("IPC Socket: {socket}"))
                .size(11)
                .color(C_MUTED_2)
                .into(),
        ];
        if let Some(status) = &self.status {
            items.push(text("  ·  ").size(11).color(C_MUTED_2).into());
            items.push(
                text(format!(
                    "PID {}  ·  更新于 {}  ·  采样间隔 {} ms",
                    status.daemon.pid,
                    format_clock(status.updated_at_unix_ms),
                    status.daemon.interval_ms
                ))
                .size(11)
                .color(C_MUTED_2)
                .into(),
            );
        }
        items.push(space::horizontal().width(Fill).into());
        if let Some(status) = &self.status {
            let active = status.survival.state == "active";
            items.push(
                text(if active {
                    "● 保活中"
                } else {
                    "● 空闲"
                })
                .size(11)
                .color(if active { C_AMBER } else { C_MUTED })
                .into(),
            );
            items.push(space::horizontal().width(8).into());
        }
        items.push(
            mouse_area(container(text("◢").size(10).color(C_MUTED_2)).padding([0, 2]))
                .on_press(Message::ResizeWindow)
                .interaction(mouse::Interaction::ResizingDiagonallyDown)
                .into(),
        );
        container(row(items).spacing(2).align_y(Alignment::Center))
            .padding([5, 16])
            .width(Fill)
            .style(statusbar_style)
            .into()
    }

    fn view_overview(&self) -> El<'_> {
        let Some(status) = &self.status else {
            return self.empty_status_view("还没有收到守护进程的遥测数据", "请确认 vitalguard-rs.service 正在运行。GUI 通过 Unix socket 只读查询守护进程状态，不需要 root 权限。");
        };
        let active = status.survival.state == "active";
        let mem_total = status.system.mem_total_kb as f64;
        let mem_avail = status.system.mem_available_kb as f64;
        let avail_pct = if mem_total > 0.0 {
            (mem_avail / mem_total * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let used_pct = 100.0 - avail_pct;
        let avail_tone = if avail_pct < 10.0 {
            C_RED
        } else if avail_pct < 20.0 {
            C_AMBER
        } else {
            C_GREEN
        };

        let reasons = status.survival.reasons.join("、");
        let hero = container(
            row![
                column![
                    text(if active {
                        "SURVIVAL GUARD · ACTIVE"
                    } else {
                        "SURVIVAL GUARD · IDLE"
                    })
                    .size(11)
                    .color(if active { C_AMBER } else { C_CYAN }),
                    text(if active {
                        "保活模式运行中"
                    } else {
                        "系统空闲，保护待命"
                    })
                    .size(21)
                    .color(C_TEXT),
                    text(if active {
                        format!(
                            "检测到资源压力，正在保护关键服务并限制重负载任务；原因：{}",
                            if reasons.is_empty() {
                                "系统压力"
                            } else {
                                reasons.as_str()
                            }
                        )
                    } else {
                        "当前没有触发保活；守护进程持续观察系统压力，达到阈值后自动介入。"
                            .to_string()
                    })
                    .size(12.5)
                    .color(C_MUTED),
                ]
                .spacing(4)
                .width(Fill),
                column![
                    text(if active {
                        format!(
                            "已持续 {}",
                            format_duration(
                                status
                                    .survival
                                    .active_since_unix_ms
                                    .map(|t| (self.now_ms.saturating_sub(t)) / 1000)
                                    .unwrap_or(0)
                            )
                        )
                    } else {
                        format!("最后一次更新 {}", format_clock(status.updated_at_unix_ms))
                    })
                    .size(12)
                    .color(C_TEXT),
                    text(format!(
                        "PID {}  ·  已运行 {}",
                        status.daemon.pid,
                        format_duration(
                            self.now_ms.saturating_sub(status.daemon.started_at_unix_ms) / 1000
                        )
                    ))
                    .size(11.5)
                    .color(C_MUTED),
                ]
                .spacing(4)
                .align_x(Alignment::End),
            ]
            .spacing(18)
            .align_y(Alignment::Center),
        )
        .padding([18, 20])
        .width(Fill)
        .style(move |_| hero_style(active));

        let cards = row![
            stat_card(
                "可用内存",
                format_kib(status.system.mem_available_kb),
                format!(
                    "总计 {} · 已用 {:.1}%",
                    format_kib(status.system.mem_total_kb),
                    used_pct
                ),
                Some(avail_pct as f32),
                avail_tone,
            ),
            stat_card(
                "CPU 压力",
                format_pressure(status.system.cpu_psi_some_avg10),
                "CPU PSI some avg10".to_string(),
                Some(status.system.cpu_psi_some_avg10.unwrap_or(0.0) as f32),
                C_CYAN,
            ),
            stat_card(
                "I/O 压力",
                format_pressure(Some(status.system.io_psi_some_avg10)),
                format!(
                    "内存压力 PSI：{}",
                    format_pressure(status.system.memory_psi_some_avg10)
                ),
                Some(status.system.io_psi_some_avg10 as f32),
                C_AMBER,
            ),
            stat_card(
                "当前限制",
                format!("{} 项", status.applied_limits.len()),
                format!(
                    "{} 个 offender · {} 个受保护 cgroup",
                    status.offenders.len(),
                    status.protected_cgroups.len()
                ),
                None,
                C_VIOLET,
            ),
        ]
        .spacing(12)
        .width(Fill);

        let pressure_card = card(
            column![
                text("系统压力信号").size(14).color(C_TEXT),
                text("some avg10 表示至少一个任务因资源等待而停顿的时间比例")
                    .size(11.5)
                    .color(C_MUTED_2),
                space::vertical().height(8),
                pressure_row(
                    "CPU PSI (some avg10)",
                    status.system.cpu_psi_some_avg10.unwrap_or(0.0) as f32,
                    C_CYAN
                ),
                pressure_row(
                    "内存 PSI (some avg10)",
                    status.system.memory_psi_some_avg10.unwrap_or(0.0) as f32,
                    C_VIOLET
                ),
                pressure_row(
                    "I/O PSI (some avg10)",
                    status.system.io_psi_some_avg10 as f32,
                    C_AMBER
                ),
                space::vertical().height(6),
                container(
                    text(format!(
                        "保活触发主要依据 MemAvailable 余量和 CPU PSI；当前可用内存占总量 {:.1}%，脏页 {}，回写 {}。",
                        avail_pct,
                        format_bytes(status.system.dirty_kb * 1024),
                        format_bytes(status.system.writeback_kb * 1024)
                    ))
                    .size(11.5)
                    .color(C_MUTED)
                )
                .padding(10)
                .width(Fill)
                .style(info_box_style),
            ]
            .spacing(8)
            .width(Fill),
        );

        let mut device_col = column![].spacing(6);
        if status.system.devices.is_empty() {
            device_col = device_col.push(text("未解析到受管块设备").size(12).color(C_MUTED_2));
        } else {
            for dev in &status.system.devices {
                device_col = device_col.push(
                    container(
                        row![
                            column![
                                text(dev.name.clone().unwrap_or_else(|| dev.id.clone()))
                                    .size(12.5)
                                    .color(C_TEXT),
                                text(format!(
                                    "{} · 挂载 {}",
                                    dev.id,
                                    if dev.mountpoints.is_empty() {
                                        "显式配置".to_string()
                                    } else {
                                        dev.mountpoints.join(", ")
                                    }
                                ))
                                .size(10.5)
                                .color(C_MUTED_2),
                            ]
                            .width(Fill),
                            badge(
                                match dev.rotational {
                                    Some(true) => "机械盘",
                                    Some(false) => "固态/NVMe",
                                    None => "未知",
                                },
                                if dev.rotational == Some(true) {
                                    C_AMBER
                                } else {
                                    C_CYAN
                                }
                            ),
                        ]
                        .width(Fill),
                    )
                    .padding([8, 10])
                    .width(Fill)
                    .style(row_box_style),
                );
            }
        }
        let device_card = card(
            column![
                text("设备与保护概况").size(14).color(C_TEXT),
                text("块设备、保护对象与内存写回状态")
                    .size(11.5)
                    .color(C_MUTED_2),
                space::vertical().height(6),
                device_col,
                space::vertical().height(6),
                row![
                    badge(
                        &format!("受保护 cgroup {}", status.protected_cgroups.len()),
                        C_GREEN
                    ),
                    badge(&format!("保护配置 {}", status.protection.len()), C_CYAN),
                    badge(
                        &format!("保护性上限 {}", status.protected_limits.len()),
                        C_VIOLET
                    ),
                ]
                .spacing(6),
            ]
            .spacing(7)
            .width(Fill),
        );

        let recent_events: Vec<&HistoryRecord> = self
            .history
            .iter()
            .filter(|r| matches!(r, HistoryRecord::Event { .. }))
            .rev()
            .take(8)
            .collect();
        let mut event_col = column![].spacing(0).width(Fill);
        if recent_events.is_empty() {
            event_col = event_col.push(
                text("暂无历史事件（守护进程启动、触发保活、释放限制时会自动记录）")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            event_col = event_col.push(event_table_header());
            for record in recent_events {
                if let HistoryRecord::Event {
                    ts,
                    event,
                    reasons,
                    offenders,
                    ..
                } = record
                {
                    event_col = event_col.push(event_table_row(*ts, event, reasons, offenders));
                }
            }
        }
        let events_card = card(
            column![
                row![
                    column![
                        text("最近事件").size(14).color(C_TEXT),
                        text("最近 8 条状态变化；原因已翻译、限制对象折叠为进程名，完整列表见“查看全部事件”")
                            .size(11.5)
                            .color(C_MUTED_2),
                    ]
                    .spacing(3)
                    .width(Fill),
                    button(text("查看全部事件 →").size(12).color(C_TEXT))
                        .padding([7, 12])
                        .style(secondary_button)
                        .on_press(Message::Tab(Tab::History)),
                ]
                .align_y(Alignment::Center)
                .width(Fill),
                space::vertical().height(6),
                event_col,
            ]
            .spacing(4)
            .width(Fill),
        );

        column![
            hero,
            cards,
            row![pressure_card, device_card]
                .spacing(14)
                .width(Fill)
                .align_y(Alignment::Start),
            events_card,
        ]
        .spacing(14)
        .width(Fill)
        .into()
    }

    fn empty_status_view(&self, title: &str, desc: &str) -> El<'_> {
        let mut body = column![
            text(title.to_string()).size(18).color(C_TEXT),
            text(desc.to_string()).size(13).color(C_MUTED),
            space::vertical().height(6),
            text("IPC Socket：/run/vitalguard-rs.sock")
                .size(11.5)
                .color(C_MUTED_2),
            text("sudo systemctl start vitalguard-rs")
                .size(11.5)
                .color(C_CYAN),
        ]
        .spacing(6)
        .align_x(Alignment::Center);
        if let Some(err) = &self.status_error {
            body = body.push(space::vertical().height(4));
            body = body.push(text(err).size(12).color(C_RED));
        }
        container(container(body).padding(28).max_width(720))
            .center(Fill)
            .width(Fill)
            .height(Fill)
            .into()
    }

    fn view_limits(&self) -> El<'_> {
        let Some(status) = &self.status else {
            return self.empty_status_view(
                "暂无实时状态",
                "启动 vitalguard-rs 服务后，这里会显示当前实际写入 cgroup 的限制。",
            );
        };
        let active = status.survival.state == "active";
        let mut col = column![].spacing(14).width(Fill);
        col = col.push(
            container(
                text(if active && status.applied_limits.is_empty() {
                    "保活状态已激活，但执行器当前没有记录到成功施加的限制。可能是 cgroup 写入失败或目标 cgroup 不存在，请检查 journalctl -u vitalguard-rs。"
                } else if active {
                    "保活模式正在生效：以下限制由 daemon 写入 cgroup，压力解除后会自动还原。"
                } else {
                    "当前处于 Idle（空闲）状态，没有对任何 cgroup 施加临时限制；下方仍展示受保护名单。"
                })
                .size(12)
                .color(if active { C_AMBER } else { C_GREEN }),
            )
            .padding([10, 13])
            .width(Fill)
            .style(move |_| notice_style(if active { C_AMBER } else { C_GREEN })),
        );

        // Applied limits table
        let mut applied_col = column![
            text(format!("已施加的限制 · {}", status.applied_limits.len()))
                .size(14)
                .color(C_TEXT),
            text("来自执行器 journal 的真实写入结果：当前值 → 原始值（释放时还原）")
                .size(11.5)
                .color(C_MUTED_2),
            space::vertical().height(4),
        ]
        .spacing(4)
        .width(Fill);
        if status.applied_limits.is_empty() {
            applied_col = applied_col.push(
                text("当前没有已施加的 cgroup 文件修改")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            applied_col = applied_col.push(table_header(vec![
                ("类型", 14),
                ("资源组 (cgroup)", 34),
                ("控制文件", 12),
                ("当前值", 20),
                ("原始值", 20),
            ]));
            for limit in &status.applied_limits {
                let (kind, tone) = limit_kind(status, limit);
                applied_col = applied_col.push(table_row(vec![
                    badge_el(kind, tone),
                    mono_el(truncate(&limit.cgroup, 72), 34),
                    badge_el(&limit.file, file_tone(&limit.file)),
                    mono_el(format_limit_value(&limit.file, &limit.current), 20),
                    mono_el(format_limit_value(&limit.file, &limit.original), 20),
                ]));
                applied_col = applied_col.push(container(rule::horizontal::<Theme>(1)));
            }
        }
        col = col.push(card(applied_col));

        // Offenders
        let mut off_col = column![
            text(format!("重负载限制对象 · {}", status.offenders.len()))
                .size(14)
                .color(C_TEXT),
            text("被识别为 offender 的 cgroup 及其目标上限")
                .size(11.5)
                .color(C_MUTED_2),
            space::vertical().height(4),
        ]
        .spacing(4)
        .width(Fill);
        if status.offenders.is_empty() {
            off_col = off_col.push(
                text("当前没有 offender（未进入保活或没有满足阈值的 cgroup）")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            off_col = off_col.push(table_header(vec![
                ("资源组 (cgroup)", 36),
                ("CPU 配额", 16),
                ("memory.high", 15),
                ("memory.max", 15),
                ("I/O 限制", 18),
            ]));
            for off in &status.offenders {
                off_col = off_col.push(offender_row(off));
                off_col = off_col.push(container(rule::horizontal::<Theme>(1)));
            }
        }
        col = col.push(card(off_col));

        if !status.protected_limits.is_empty() {
            let mut prot_col = column![
                text(format!(
                    "受保护 cgroup 的保护性上限 · {}",
                    status.protected_limits.len()
                ))
                .size(14)
                .color(C_TEXT),
                text("受保护对象自身超高占用时，仅对触发维度施加硬上限")
                    .size(11.5)
                    .color(C_MUTED_2),
                space::vertical().height(4),
            ]
            .spacing(4)
            .width(Fill);
            prot_col = prot_col.push(table_header(vec![
                ("资源组 (cgroup)", 36),
                ("cpu.max", 16),
                ("memory.high", 15),
                ("memory.max", 15),
                ("I/O 限制", 18),
            ]));
            for p in &status.protected_limits {
                prot_col = prot_col.push(protected_limit_row(p));
                prot_col = prot_col.push(container(rule::horizontal::<Theme>(1)));
            }
            col = col.push(card(prot_col));
        }

        // Protection
        let mut prot = column![
            text(format!(
                "受保护目标（cpu.weight / memory.low） · {}",
                status.protection.len()
            ))
            .size(14)
            .color(C_TEXT),
            text("保活期间会提高关键 cgroup 的调度权重和内存保护值")
                .size(11.5)
                .color(C_MUTED_2),
            space::vertical().height(4),
        ]
        .spacing(4)
        .width(Fill);
        if status.protection.is_empty() {
            prot = prot.push(
                text("当前没有正在生效的保护配置（Idle 时保护值不写入）")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            prot = prot.push(table_header(vec![
                ("资源组 (cgroup)", 58),
                ("cpu.weight", 20),
                ("memory.low", 22),
            ]));
            for p in &status.protection {
                prot = prot.push(table_row(vec![
                    mono_el(truncate(&p.cgroup, 90), 58),
                    mono_el(p.cpu_weight.to_string(), 20),
                    mono_el(format_bytes(p.memory_low_bytes), 22),
                ]));
                prot = prot.push(container(rule::horizontal::<Theme>(1)));
            }
        }
        col = col.push(card(prot));

        // Protected cgroups list
        let mut cgroups = column![
            text(format!(
                "受保护 Cgroup 名单 · {}",
                status.protected_cgroups.len()
            ))
            .size(14)
            .color(C_TEXT),
            text("来自分类器：关键进程所在 cgroup、祖先闭包及显式保护名单，不会被选作 offender")
                .size(11.5)
                .color(C_MUTED_2),
            space::vertical().height(4),
        ]
        .spacing(4)
        .width(Fill);
        if status.protected_cgroups.is_empty() {
            cgroups = cgroups.push(text("当前没有受保护 cgroup").size(12).color(C_MUTED_2));
        } else {
            let list = column(
                status
                    .protected_cgroups
                    .iter()
                    .map(|cg| mono_el(cg.clone(), 100))
                    .collect::<Vec<_>>(),
            )
            .spacing(4);
            cgroups = cgroups.push(
                scrollable(container(list).padding(10).style(row_box_style))
                    .height(Length::Fixed(180.0)),
            );
        }
        col = col.push(card(cgroups));
        col.into()
    }

    fn view_processes(&self) -> El<'_> {
        let Some(status) = &self.status else {
            return self.empty_status_view(
                "暂无守护进程状态",
                "启动 vitalguard-rs 服务后，这里会显示运行中的进程并允许选择需要保护的进程。",
            );
        };
        let mut col = column![].spacing(14).width(Fill);

        col = col.push(
            container(
                row![
                    column![
                        text("PROTECTED PROCESSES").size(11).color(C_CYAN),
                        text("选择需要保活的进程").size(21).color(C_TEXT),
                        text(format!(
                            "勾选需要保护的进程、选择保护等级并调整详细参数；点击保存后需要输入管理员密码，通过 pkexec 由 root 身份的守护进程校验并写入 {} 后热加载。",
                            status.daemon.gui_config_path
                        ))
                        .size(12)
                        .color(C_MUTED),
                    ]
                    .spacing(4)
                    .width(Fill),
                    column![
                        text(format!("GUI 已选 {} 条", self.selected.len())).size(12).color(C_TEXT),
                        text(format!(
                            "基础配置 {} 条 · 合并后 {} 条",
                            status
                                .configured_processes
                                .len()
                                .saturating_sub(status.managed_processes.len()),
                            status.configured_processes.len()
                        ))
                        .size(11.5)
                        .color(C_MUTED),
                    ]
                    .spacing(4)
                    .align_x(Alignment::End),
                ]
                .spacing(18)
                .align_y(Alignment::Center),
            )
            .padding([18, 20])
            .width(Fill)
            .style(|_| hero_style(false)),
        );

        col = col.push(
            container(
                text("基础配置中的保护规则来自 10-system.toml、20-desktop.toml 等其他文件，在这里只能查看、不能移除；本页面管理独立的 GUI 配置文件。保存时需要管理员授权（pkexec 系统密码框），认证通过后由 root 守护进程原子写入并立即重新加载配置。")
                    .size(12)
                    .color(C_MUTED),
            )
            .padding([10, 13])
            .width(Fill)
            .style(|_| notice_style(C_CYAN)),
        );

        if let Some(feedback) = &self.feedback {
            col = col.push(
                container(text(feedback.text.clone()).size(12).color(if feedback.ok {
                    C_GREEN
                } else {
                    C_RED
                }))
                .padding([10, 13])
                .width(Fill)
                .style(move |_| notice_style(if feedback.ok { C_GREEN } else { C_RED })),
            );
        }

        let mut selected_col = column![
            row![
                text(format!("GUI 管理的保活规则 · {}", self.selected.len()))
                    .size(14)
                    .color(C_TEXT),
                if self.has_unsaved_changes() {
                    badge("未保存", C_AMBER)
                } else {
                    space::horizontal().width(0).into()
                },
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(format!(
                "保存后写入 {} 的 [protection].critical_processes",
                status.daemon.gui_config_path
            ))
            .size(11.5)
            .color(C_MUTED_2),
            space::vertical().height(6),
            row![
                text_input(
                    "添加自定义匹配规则（支持 * 和 ?，例如 kwin_* 或 /usr/bin/my-app）",
                    &self.custom_pattern
                )
                .on_input(Message::CustomChanged)
                .on_submit(Message::AddCustom)
                .padding([8, 10])
                .size(12)
                .width(Fill),
                button(text("添加规则").size(12).color(C_TEXT))
                    .padding([8, 12])
                    .style(secondary_button)
                    .on_press(Message::AddCustom),
                button(text("撤销修改").size(12).color(C_TEXT))
                    .padding([8, 12])
                    .style(secondary_button)
                    .on_press_maybe(if self.dirty {
                        Some(Message::ResetSelection)
                    } else {
                        None
                    }),
                button(
                    text(if self.saving {
                        "认证/保存中…"
                    } else {
                        "保存并应用（需管理员密码）"
                    })
                    .size(12)
                    .color(Color::from_rgb(0.06, 0.08, 0.08)),
                )
                .padding([8, 14])
                .style(primary_button)
                .on_press_maybe(if self.has_unsaved_changes() && !self.saving {
                    Some(Message::SaveProcesses)
                } else {
                    None
                }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            space::vertical().height(8),
        ]
        .spacing(4)
        .width(Fill);
        if self.selected.is_empty() {
            selected_col = selected_col.push(
                text("GUI 还没有选择任何保活进程；可以在下方列表中勾选，或输入自定义规则。")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            let selected_text = self
                .selected
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("   ·   ");
            selected_col = selected_col.push(text(selected_text).size(12).color(C_CYAN));
            let mut remove_row: Vec<El<'_>> = Vec::new();
            for pattern in &self.selected {
                remove_row.push(
                    button(
                        row![
                            text(pattern.clone())
                                .size(11)
                                .color(C_CYAN)
                                .font(Font::MONOSPACE),
                            text(" ×").size(12).color(C_MUTED),
                        ]
                        .align_y(Alignment::Center),
                    )
                    .padding([3, 8])
                    .style(chip_button)
                    .on_press(Message::RemoveSelected(pattern.clone()))
                    .into(),
                );
            }
            selected_col = selected_col.push(
                scrollable(row(remove_row).spacing(6).wrap())
                    .height(Length::Fixed(54.0))
                    .width(Fill),
            );
        }
        col = col.push(card(selected_col));
        col = col.push(card(self.view_protection_params(status)));

        // Process list card
        let mut proc_col = column![
            row![
                column![
                    text(format!("运行中的进程 · {}", self.grouped_processes().len()))
                        .size(14)
                        .color(C_TEXT),
                    text("按进程名（comm）聚合显示；勾选后会以该进程名作为保护规则")
                        .size(11.5)
                        .color(C_MUTED_2),
                ]
                .spacing(3)
                .width(Fill),
                checkbox(self.show_skipped)
                    .label("显示跳过项")
                    .on_toggle(Message::ShowSkipped)
                    .size(14)
                    .text_size(12),
                text_input("搜索进程名 / 可执行文件 / cgroup", &self.search)
                    .on_input(Message::SearchChanged)
                    .padding([8, 10])
                    .size(12)
                    .width(Length::Fixed(260.0)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Fill),
            space::vertical().height(9),
        ]
        .spacing(4)
        .width(Fill);

        if let Some(err) = &self.processes_error {
            proc_col = proc_col.push(text(err.clone()).size(12).color(C_RED));
        } else if self.processes.is_empty() {
            proc_col = proc_col.push(
                text("守护进程尚未返回进程列表；请确认 vitalguard-rs 已更新到支持 IPC processes 命令的版本并正在运行。")
                    .size(12)
                    .color(C_MUTED_2),
            );
        } else {
            proc_col = proc_col.push(table_header(vec![
                ("选择", 7),
                ("进程名 (comm)", 22),
                ("可执行文件", 21),
                ("分类", 11),
                ("数量", 7),
                ("所在 cgroup", 32),
            ]));
            let groups = self.grouped_processes();
            if groups.is_empty() {
                proc_col =
                    proc_col.push(text("没有匹配当前搜索条件的进程").size(12).color(C_MUTED_2));
            } else {
                let mut rows_col = column![].spacing(0).width(Fill);
                for group in groups {
                    let checked = self.selected.contains(&group.comm);
                    let comm_for_toggle = group.comm.clone();
                    rows_col = rows_col.push(
                        container(
                            row![
                                checkbox(checked)
                                    .on_toggle(move |_| Message::ToggleProcess(
                                        comm_for_toggle.clone()
                                    ))
                                    .size(14)
                                    .width(7),
                                text(group.comm.clone())
                                    .size(12)
                                    .color(if checked { C_CYAN } else { C_TEXT })
                                    .font(Font::MONOSPACE)
                                    .width(Length::FillPortion(22)),
                                text(exe_basename(group.exe.as_deref()))
                                    .size(11.5)
                                    .color(C_MUTED)
                                    .width(Length::FillPortion(21)),
                                container(badge(&kind_label(&group.kind), kind_tone(&group.kind)))
                                    .width(Length::FillPortion(11)),
                                text(group.count.to_string())
                                    .size(11.5)
                                    .color(C_MUTED_2)
                                    .width(Length::FillPortion(7)),
                                text(short_cgroup(&group.cgroups[0]))
                                    .size(11)
                                    .color(C_MUTED_2)
                                    .font(Font::MONOSPACE)
                                    .width(Length::FillPortion(32)),
                            ]
                            .align_y(Alignment::Center)
                            .spacing(6)
                            .width(Fill),
                        )
                        .padding([7, 10])
                        .width(Fill)
                        .style(move |theme| {
                            if checked {
                                row_selected_style()
                            } else {
                                row_box_style(theme)
                            }
                        }),
                    );
                }
                proc_col = proc_col.push(
                    scrollable(rows_col)
                        .height(Length::Fixed(430.0))
                        .width(Fill),
                );
            }
        }
        col = col.push(card(proc_col));

        // Base rules read-only
        let base_patterns: Vec<String> = status
            .configured_processes
            .iter()
            .filter(|p| !status.managed_processes.contains(p))
            .cloned()
            .collect();
        let mut base_col = column![
            text(format!("基础配置中的规则（只读） · {}", base_patterns.len()))
                .size(14)
                .color(C_TEXT),
            text("来自系统基础配置文件和其它手工配置；如需修改请编辑对应 TOML 文件，GUI 保存不会删除它们")
                .size(11.5)
                .color(C_MUTED_2),
            space::vertical().height(6),
        ]
        .spacing(4)
        .width(Fill);
        if base_patterns.is_empty() {
            base_col = base_col.push(text("没有额外的只读基础规则").size(12).color(C_MUTED_2));
        } else {
            base_col = base_col.push(
                container(
                    text(base_patterns.join("   ·   "))
                        .size(11.5)
                        .color(C_MUTED)
                        .font(Font::MONOSPACE),
                )
                .padding(10)
                .width(Fill)
                .style(row_box_style),
            );
        }
        col = col.push(card(base_col));
        col.into()
    }

    fn param_grid(&self, fields: &[ParamField]) -> El<'_> {
        let mut grid = column![].spacing(10).width(Fill);
        for chunk in fields.chunks(3) {
            let mut cards: Vec<El<'_>> = Vec::new();
            for field in chunk {
                let field = *field;
                let value = self.params.get(&field).cloned().unwrap_or_default();
                cards.push(
                    container(
                        column![
                            row![
                                text(field.label()).size(12).color(C_TEXT),
                                space::horizontal().width(Fill),
                                text(field.unit()).size(10.5).color(C_MUTED_2),
                            ]
                            .align_y(Alignment::Center)
                            .width(Fill),
                            text_input("", &value)
                                .on_input(move |v| Message::ParamChanged(field, v))
                                .padding([7, 9])
                                .size(12)
                                .width(Fill),
                            text(field.hint()).size(10.5).color(C_MUTED_2),
                        ]
                        .spacing(4)
                        .width(Fill),
                    )
                    .width(Length::FillPortion(1))
                    .into(),
                );
            }
            while cards.len() < 3 {
                cards.push(space::horizontal().width(Length::FillPortion(1)).into());
            }
            grid = grid.push(row(cards).spacing(10).width(Fill).align_y(Alignment::Start));
        }
        grid.into()
    }

    fn view_protection_params(&self, status: &RuntimeStatus) -> El<'_> {
        let mut col = column![].spacing(10).width(Fill);

        col = col.push(
            row![
                column![
                    text("保护等级与详细参数").size(14).color(C_TEXT),
                    text(format!(
                        "当前：{} · 保存后写入 {} 的 [survival]，由守护进程校验并热加载",
                        self.protection_level.label(),
                        status.daemon.gui_config_path
                    ))
                    .size(11.5)
                    .color(C_MUTED_2),
                ]
                .spacing(3)
                .width(Fill),
                if self.params_dirty {
                    badge("参数未保存", C_AMBER)
                } else {
                    badge("参数与生效值一致", C_GREEN)
                },
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Fill),
        );

        let mut level_buttons: Vec<El<'_>> = Vec::new();
        for level in ProtectionLevel::PRESETS {
            let selected = self.protection_level == level;
            level_buttons.push(
                button(
                    text(level.label())
                        .size(12)
                        .color(if selected { C_TEXT } else { C_MUTED }),
                )
                .padding([7, 13])
                .style(move |theme, status| range_button_style(theme, status, selected))
                .on_press(Message::SelectProtectionLevel(level))
                .into(),
            );
        }
        if self.protection_level == ProtectionLevel::Custom {
            level_buttons.push(badge("自定义", C_VIOLET));
        }
        col = col.push(
            container(
                column![
                    row![
                        text("预设保护等级").size(12).color(C_TEXT),
                        space::horizontal().width(Fill),
                        text(self.protection_level.label()).size(12).color(C_ACCENT),
                    ]
                    .width(Fill)
                    .align_y(Alignment::Center),
                    row(level_buttons).spacing(6),
                    text(self.protection_level.desc()).size(11.5).color(C_MUTED),
                ]
                .spacing(7)
                .width(Fill),
            )
            .padding([10, 12])
            .width(Fill)
            .style(row_box_style),
        );

        let sections: [(&str, &[ParamField]); 3] = [
            (
                "触发与采样",
                &[
                    ParamField::SampleMs,
                    ParamField::MemRatioPct,
                    ParamField::MemMinMiB,
                    ParamField::CpuPsiPct,
                    ParamField::TriggerSamples,
                ],
            ),
            (
                "平滑退出（迟滞、分级释放与抖动退避）",
                &[
                    ParamField::ReleaseSamples,
                    ParamField::CooldownSecs,
                    ParamField::RearmSecs,
                    ParamField::ReleaseMarginPct,
                    ParamField::ReleasePressurePct,
                ],
            ),
            (
                "限制强度与 I/O 上限",
                &[
                    ParamField::MaxOffenders,
                    ParamField::ReserveCpus,
                    ParamField::IoReadMiB,
                    ParamField::IoWriteMiB,
                    ParamField::IoReadIops,
                    ParamField::IoWriteIops,
                ],
            ),
        ];
        for (title, fields) in sections {
            col = col.push(
                container(
                    column![
                        text(title).size(12.5).color(C_CYAN),
                        self.param_grid(fields),
                    ]
                    .spacing(8)
                    .width(Fill),
                )
                .padding([10, 12])
                .width(Fill)
                .style(row_box_style),
            );
        }

        col = col.push(
            container(
                column![
                    text("限制开关").size(12.5).color(C_CYAN),
                    checkbox(self.apply_io_limits)
                        .label("启用 I/O 限速（offender 的 io.max 读写带宽/IOPS 上限）")
                        .on_toggle(Message::ToggleApplyIoLimits)
                        .size(15)
                        .text_size(12.5),
                    checkbox(self.enable_memory_max)
                        .label("启用 memory.max 硬上限（可能 OOM-kill 重负载任务，仅在极限保活场景开启）")
                        .on_toggle(Message::ToggleMemoryMax)
                        .size(15)
                        .text_size(12.5),
                ]
                .spacing(8)
                .width(Fill),
            )
            .padding([10, 12])
            .width(Fill)
            .style(row_box_style),
        );

        col = col.push(
            row![
                button(text("恢复当前生效值").size(12).color(C_TEXT))
                    .padding([8, 12])
                    .style(secondary_button)
                    .on_press_maybe(if self.params_dirty && !self.saving {
                        Some(Message::ResetParams)
                    } else {
                        None
                    }),
                space::horizontal().width(Fill),
                button(
                    text(if self.saving {
                        "认证/保存中…"
                    } else {
                        "保存全部修改（需管理员密码）"
                    })
                    .size(12)
                    .color(Color::from_rgb(0.06, 0.08, 0.08)),
                )
                .padding([8, 14])
                .style(primary_button)
                .on_press_maybe(if self.has_unsaved_changes() && !self.saving {
                    Some(Message::SaveProcesses)
                } else {
                    None
                }),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Fill),
        );

        column![
            col,
            text("提示：保护等级只是快捷预设，选择后仍可手动修改任意详细参数；手动修改会切换为“自定义”。所有修改都需管理员密码认证后由 root 守护进程校验并原子写入，不会直接由 GUI 写入系统配置。")
                .size(11)
                .color(C_MUTED_2),
        ]
        .spacing(8)
        .width(Fill)
        .into()
    }

    fn view_settings(&self) -> El<'_> {
        let mut col = column![].spacing(14).width(Fill);

        let exists_label = if self.notify_exists {
            "文件已存在"
        } else {
            "文件尚未创建"
        };
        col = col.push(
            container(
                row![
                    column![
                        text("PER-USER SETTINGS").size(11).color(C_ACCENT),
                        text("通知设置").size(21).color(C_TEXT),
                        text("配置当前用户桌面通知行为；保存后直接写入你的用户配置文件，下次守护进程触发事件时生效。")
                            .size(12)
                            .color(C_MUTED),
                    ]
                    .spacing(4)
                    .width(Fill),
                    column![
                        text(exists_label).size(12).color(C_TEXT),
                        text(if self.notify_dirty { "有未保存修改" } else { "已与磁盘同步" })
                            .size(11.5)
                            .color(if self.notify_dirty { C_AMBER } else { C_MUTED }),
                    ]
                    .spacing(4)
                    .align_x(Alignment::End),
                ]
                .spacing(18)
                .align_y(Alignment::Center),
            )
            .padding([18, 20])
            .width(Fill)
            .style(|_| hero_style(false)),
        );

        col = col.push(
            container(
                column![
                    text(format!("配置文件：{}", self.notify_path.display()))
                        .size(12)
                        .color(C_TEXT)
                        .font(Font::MONOSPACE),
                    text("属于用户设置，由 GUI 以当前用户身份读写（不会写入 /etc，也不需要 root 权限）。daemon 只读取 notify 中的布尔开关，不会执行文件中的任何命令。")
                        .size(11.5)
                        .color(C_MUTED),
                ]
                .spacing(4),
            )
            .padding([10, 13])
            .width(Fill)
            .style(|_| notice_style(C_ACCENT)),
        );

        if let Some(err) = &self.notify_error {
            col = col.push(
                container(text(err.clone()).size(12).color(C_RED))
                    .padding([10, 13])
                    .width(Fill)
                    .style(|_| notice_style(C_RED)),
            );
        }
        if let Some(feedback) = &self.notify_feedback {
            let ok = feedback.ok;
            col = col.push(
                container(text(feedback.text.clone()).size(12).color(if ok {
                    C_GREEN
                } else {
                    C_RED
                }))
                .padding([10, 13])
                .width(Fill)
                .style(move |_| notice_style(if ok { C_GREEN } else { C_RED })),
            );
        }

        let master = container(
            row![
                column![
                    text("启用桌面通知").size(13.5).color(C_TEXT),
                    text("总开关。关闭后无论下面如何设置，daemon 都不会发送通知。")
                        .size(11.5)
                        .color(C_MUTED_2),
                ]
                .spacing(3)
                .width(Fill),
                checkbox(self.notify.enabled)
                    .on_toggle(Message::NotifyEnabled)
                    .size(16),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .padding([12, 14])
        .width(Fill)
        .style(row_box_style);

        let event_rows = container(
            column![
                checkbox(self.notify.desktop)
                    .label("发送桌面通知（通过 notify-send 显示到当前桌面会话）")
                    .on_toggle(Message::NotifyDesktop)
                    .size(15)
                    .text_size(12.5),
                checkbox(self.notify.on_engage)
                    .label("进入保活并施加限制时通知")
                    .on_toggle(Message::NotifyEngage)
                    .size(15)
                    .text_size(12.5),
                checkbox(self.notify.on_release)
                    .label("退出保活并还原限制时通知")
                    .on_toggle(Message::NotifyRelease)
                    .size(15)
                    .text_size(12.5),
            ]
            .spacing(10),
        )
        .padding([12, 14])
        .width(Fill)
        .style(row_box_style);

        let actions = row![
            button(
                text(if self.notify_saving {
                    "保存中…"
                } else {
                    "保存设置"
                })
                .size(12)
                .color(Color::from_rgb(0.06, 0.08, 0.08)),
            )
            .padding([8, 14])
            .style(primary_button)
            .on_press_maybe(if !self.notify_saving {
                Some(Message::SaveNotify)
            } else {
                None
            }),
            button(text("重新读取").size(12).color(C_TEXT))
                .padding([8, 12])
                .style(secondary_button)
                .on_press(Message::ReloadNotify),
            if self.notify_dirty {
                badge("有未保存修改", C_AMBER)
            } else {
                space::horizontal().width(0).into()
            },
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        col =
            col.push(card(
                column![
                text("通知选项").size(14).color(C_TEXT),
                text("写入 setting.json 的 notify 对象：enabled / desktop / on_engage / on_release")
                    .size(11.5)
                    .color(C_MUTED_2),
                space::vertical().height(8),
                master,
                space::vertical().height(10),
                event_rows,
                space::vertical().height(12),
                actions,
            ]
                .spacing(4)
                .width(Fill),
            ));

        col = col.push(card(
            column![
                text("说明").size(14).color(C_TEXT),
                text("• 通知由 root 守护进程扫描 /run/user/*/bus 后，以对应用户身份调用 notify-send 发送。")
                    .size(11.5)
                    .color(C_MUTED),
                text("• 需要系统已安装 libnotify（提供 notify-send 命令）且该用户有活跃的图形桌面会话。")
                    .size(11.5)
                    .color(C_MUTED),
                text("• 如果 setting.json 缺失或不是合法 JSON，daemon 会静默禁用该用户的通知；在这里保存一次即可生成合法文件。")
                    .size(11.5)
                    .color(C_MUTED),
                text("• 保存时会保留文件中其他未知字段；“重新读取”会丢弃未保存的修改并从磁盘恢复。")
                    .size(11.5)
                    .color(C_MUTED),
            ]
            .spacing(6)
            .width(Fill),
        ));

        col.into()
    }

    fn grouped_processes(&self) -> Vec<ProcessGroup> {
        let mut map: BTreeMap<String, ProcessGroupAcc> = BTreeMap::new();
        let q = self.search.trim().to_lowercase();
        for proc in &self.processes {
            if !self.show_skipped && proc.kind == "skip" {
                continue;
            }
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {}",
                    proc.comm.to_lowercase(),
                    proc.exe.clone().unwrap_or_default().to_lowercase(),
                    proc.cgroup.to_lowercase()
                );
                if !hay.contains(&q) {
                    continue;
                }
            }
            let entry = map
                .entry(proc.comm.clone())
                .or_insert_with(|| ProcessGroupAcc {
                    count: 0,
                    exe: proc.exe.clone(),
                    cgroups: BTreeSet::new(),
                    kind: proc.kind.clone(),
                });
            entry.count += 1;
            if entry.exe.is_none() {
                entry.exe = proc.exe.clone();
            }
            entry.cgroups.insert(proc.cgroup.clone());
            if kind_rank(&proc.kind) > kind_rank(&entry.kind) {
                entry.kind = proc.kind.clone();
            }
        }
        let mut groups: Vec<ProcessGroup> = map
            .into_iter()
            .map(|(comm, acc)| ProcessGroup {
                comm,
                count: acc.count,
                exe: acc.exe,
                cgroups: acc.cgroups.into_iter().collect(),
                kind: acc.kind,
            })
            .collect();
        groups.sort_by(|a, b| {
            kind_rank(&b.kind)
                .cmp(&kind_rank(&a.kind))
                .then_with(|| a.comm.cmp(&b.comm))
        });
        groups
    }

    fn view_history(&self) -> El<'_> {
        let mut col = column![].spacing(14).width(Fill);
        let ranges: [(&str, Option<u64>); 5] = [
            ("15 分钟", Some(15 * 60 * 1000)),
            ("1 小时", Some(60 * 60 * 1000)),
            ("6 小时", Some(6 * 60 * 60 * 1000)),
            ("24 小时", Some(24 * 60 * 60 * 1000)),
            ("全部", None),
        ];
        let latest_ts = self
            .history
            .iter()
            .map(HistoryRecord::ts)
            .max()
            .unwrap_or(0);
        let range = ranges[self.range_idx.min(ranges.len() - 1)].1;
        let samples: Vec<HistorySample> = self
            .history
            .iter()
            .filter_map(|r| match r {
                HistoryRecord::Sample {
                    ts,
                    state,
                    cpu_psi_some_avg10,
                    memory_psi_some_avg10,
                    io_psi_some_avg10,
                    mem_available_kb,
                    mem_total_kb,
                    protected_cgroups,
                    offenders,
                    applied_limits,
                } => Some(HistorySample {
                    ts: *ts,
                    state: state.clone(),
                    cpu_psi_some_avg10: *cpu_psi_some_avg10,
                    memory_psi_some_avg10: *memory_psi_some_avg10,
                    io_psi_some_avg10: *io_psi_some_avg10,
                    mem_available_kb: *mem_available_kb,
                    mem_total_kb: *mem_total_kb,
                    protected_cgroups: *protected_cgroups,
                    offenders: *offenders,
                    applied_limits: *applied_limits,
                }),
                _ => None,
            })
            .filter(|s| range.is_none_or(|ms| s.ts >= latest_ts.saturating_sub(ms)))
            .collect();
        let events: Vec<(&u64, &String, &Vec<String>, &Vec<String>)> = self
            .history
            .iter()
            .filter_map(|r| match r {
                HistoryRecord::Event {
                    ts,
                    event,
                    reasons,
                    offenders,
                    ..
                } => Some((ts, event, reasons, offenders)),
                _ => None,
            })
            .filter(|(ts, ..)| range.is_none_or(|ms| **ts >= latest_ts.saturating_sub(ms)))
            .collect();

        if let Some(err) = &self.history_error {
            col = col.push(
                container(text(err.clone()).size(12).color(C_RED))
                    .padding([10, 13])
                    .width(Fill)
                    .style(|_| notice_style(C_RED)),
            );
        }

        let mut range_row: Vec<El<'_>> = Vec::new();
        for (idx, (label, _)) in ranges.iter().enumerate() {
            range_row.push(
                button(text(*label).size(12).color(if idx == self.range_idx {
                    C_TEXT
                } else {
                    C_MUTED
                }))
                .padding([6, 11])
                .style(move |theme, status| {
                    range_button_style(theme, status, idx == self.range_idx)
                })
                .on_press(Message::RangeSelected(idx))
                .into(),
            );
        }
        let engaged = events.iter().filter(|(_, e, ..)| *e == "engaged").count();
        let released = events.iter().filter(|(_, e, ..)| *e == "released").count();
        col = col.push(card(
            column![
                row![
                    column![
                        text("观察区间").size(14).color(C_TEXT),
                        text(format!(
                            "以最新记录时间 {} 为终点；曲线数据来自历史采样",
                            if latest_ts > 0 {
                                format_datetime(latest_ts)
                            } else {
                                "—".to_string()
                            }
                        ))
                        .size(11.5)
                        .color(C_MUTED_2),
                    ]
                    .spacing(3)
                    .width(Fill),
                    row(range_row).spacing(6),
                ]
                .align_y(Alignment::Center)
                .width(Fill),
                space::vertical().height(8),
                row![
                    mini_stat("进入保活次数", engaged.to_string()),
                    mini_stat("退出并还原次数", released.to_string()),
                    mini_stat("采样点数量", samples.len().to_string()),
                ]
                .spacing(10)
                .width(Fill),
            ]
            .spacing(6)
            .width(Fill),
        ));

        // Pressure chart
        let cpu: Vec<(u64, f32)> = samples
            .iter()
            .map(|s| (s.ts, s.cpu_psi_some_avg10.unwrap_or(0.0) as f32))
            .collect();
        let mem: Vec<(u64, f32)> = samples
            .iter()
            .map(|s| (s.ts, s.memory_psi_some_avg10.unwrap_or(0.0) as f32))
            .collect();
        let io: Vec<(u64, f32)> = samples
            .iter()
            .map(|s| (s.ts, s.io_psi_some_avg10 as f32))
            .collect();
        let pressure_chart: El<'_> = if samples.is_empty() {
            text("当前时间范围没有采样点")
                .size(12)
                .color(C_MUTED_2)
                .into()
        } else {
            canvas_widget(ChartProgram {
                series: vec![
                    ChartSeries {
                        color: C_CYAN,
                        points: cpu,
                    },
                    ChartSeries {
                        color: C_VIOLET,
                        points: mem,
                    },
                    ChartSeries {
                        color: C_AMBER,
                        points: io,
                    },
                ],
                y_max: 100.0,
            })
            .width(Fill)
            .height(Length::Fixed(230.0))
            .into()
        };
        col = col.push(card(
            column![
                row![
                    column![
                        text("压力曲线（PSI some avg10）").size(14).color(C_TEXT),
                        text("CPU、内存、I/O 的停顿时间比例；越高说明任务等待资源越明显")
                            .size(11.5)
                            .color(C_MUTED_2),
                    ]
                    .spacing(3)
                    .width(Fill),
                    row![
                        legend_dot(C_CYAN, "CPU"),
                        legend_dot(C_VIOLET, "内存"),
                        legend_dot(C_AMBER, "I/O"),
                    ]
                    .spacing(10),
                ]
                .align_y(Alignment::Center)
                .width(Fill),
                space::vertical().height(8),
                pressure_chart,
            ]
            .spacing(4)
            .width(Fill),
        ));

        // Memory chart
        let avail_gib: Vec<(u64, f32)> = samples
            .iter()
            .map(|s| (s.ts, s.mem_available_kb as f32 / 1024.0 / 1024.0))
            .collect();
        let total_gib = samples
            .last()
            .map(|s| s.mem_total_kb as f32 / 1024.0 / 1024.0)
            .unwrap_or(1.0)
            .max(1.0);
        let mem_chart: El<'_> = if samples.is_empty() {
            text("当前时间范围没有采样点")
                .size(12)
                .color(C_MUTED_2)
                .into()
        } else {
            canvas_widget(ChartProgram {
                series: vec![ChartSeries {
                    color: C_GREEN,
                    points: avail_gib,
                }],
                y_max: total_gib,
            })
            .width(Fill)
            .height(Length::Fixed(190.0))
            .into()
        };
        col = col.push(card(
            column![
                row![
                    column![
                        text("可用内存变化").size(14).color(C_TEXT),
                        text("MemAvailable（GiB）随时间变化，纵轴上限为当前总内存")
                            .size(11.5)
                            .color(C_MUTED_2),
                    ]
                    .spacing(3)
                    .width(Fill),
                    legend_dot(C_GREEN, "可用内存"),
                ]
                .align_y(Alignment::Center)
                .width(Fill),
                space::vertical().height(8),
                mem_chart,
            ]
            .spacing(4)
            .width(Fill),
        ));

        // Timeline
        let mut timeline = column![].spacing(0).width(Fill);
        if events.is_empty() {
            timeline = timeline.push(text("当前时间范围内暂无事件").size(12).color(C_MUTED_2));
        } else {
            for (ts, event, reasons, offenders) in events.iter().rev() {
                timeline = timeline.push(event_table_row(**ts, event.as_str(), reasons, offenders));
            }
        }
        col = col.push(card(
            column![
                text(format!("事件时间线 · 当前区间全部 {} 条", events.len()))
                    .size(14)
                    .color(C_TEXT),
                text("按时间倒序显示当前区间的全部事件；长名称折叠为进程名并使用表格列展示")
                    .size(11.5)
                    .color(C_MUTED_2),
                space::vertical().height(4),
                event_table_header(),
                scrollable(timeline)
                    .height(Length::Fixed(380.0))
                    .width(Fill),
            ]
            .spacing(4)
            .width(Fill),
        ));
        col.into()
    }
}

#[derive(Default)]
struct ProcessGroupAcc {
    count: usize,
    exe: Option<String>,
    cgroups: BTreeSet<String>,
    kind: String,
}

struct ProcessGroup {
    comm: String,
    count: usize,
    exe: Option<String>,
    cgroups: Vec<String>,
    kind: String,
}

struct ChartSeries {
    color: Color,
    points: Vec<(u64, f32)>,
}

struct ChartProgram {
    series: Vec<ChartSeries>,
    y_max: f32,
}

impl canvas::Program<Message> for ChartProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let left = 44.0;
        let right = bounds.width - 14.0;
        let top = 12.0;
        let bottom = bounds.height - 18.0;
        let plot_w = (right - left).max(1.0);
        let plot_h = (bottom - top).max(1.0);

        // Horizontal grid lines.
        for i in 0..=4 {
            let y = top + plot_h * i as f32 / 4.0;
            let path = Path::line(Point::new(left, y), Point::new(right, y));
            frame.stroke(
                &path,
                Stroke::default()
                    .with_color(Color::from_rgba(0.58, 0.64, 0.72, 0.12))
                    .with_width(1.0),
            );
        }
        // Y-axis labels as simple tick marks on the left.
        for i in 0..=4 {
            let y = top + plot_h * i as f32 / 4.0;
            let _ = i;
            let tick = Path::line(Point::new(left - 4.0, y), Point::new(left, y));
            frame.stroke(
                &tick,
                Stroke::default()
                    .with_color(Color::from_rgba(0.56, 0.63, 0.74, 0.4))
                    .with_width(1.0),
            );
        }
        let axis = Path::line(Point::new(left, top), Point::new(left, bottom));
        frame.stroke(
            &axis,
            Stroke::default()
                .with_color(Color::from_rgba(0.58, 0.64, 0.72, 0.25))
                .with_width(1.0),
        );

        let Some((min_ts, max_ts)) = self
            .series
            .iter()
            .flat_map(|s| s.points.iter().map(|(ts, _)| *ts))
            .fold(None::<(u64, u64)>, |acc, ts| match acc {
                None => Some((ts, ts)),
                Some((min, max)) => Some((min.min(ts), max.max(ts))),
            })
        else {
            return vec![frame.into_geometry()];
        };
        let span = max_ts.saturating_sub(min_ts).max(1) as f32;

        for series in &self.series {
            if series.points.is_empty() {
                continue;
            }
            let path = Path::new(|builder| {
                for (idx, (ts, val)) in series.points.iter().enumerate() {
                    let x = left + ((ts.saturating_sub(min_ts)) as f32 / span) * plot_w;
                    let norm = (val / self.y_max.max(0.001)).clamp(0.0, 1.0);
                    let y = bottom - norm * plot_h;
                    if idx == 0 {
                        builder.move_to(Point::new(x, y));
                    } else {
                        builder.line_to(Point::new(x, y));
                    }
                }
            });
            frame.stroke(
                &path,
                Stroke::default().with_color(series.color).with_width(2.0),
            );
        }
        vec![frame.into_geometry()]
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_online(status: &RuntimeStatus, now_ms: u64) -> bool {
    let allowed = status.daemon.interval_ms.saturating_mul(3).max(3000);
    now_ms.saturating_sub(status.updated_at_unix_ms) <= allowed
}

fn format_clock(ts_ms: u64) -> String {
    let t = (ts_ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn format_datetime(ts_ms: u64) -> String {
    let t = (ts_ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    format!(
        "{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分 {} 秒", secs / 60, secs % 60)
    } else {
        format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60)
    }
}

fn format_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GiB", b / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MiB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.1} KiB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_kib(kb: u64) -> String {
    format_bytes(kb.saturating_mul(1024))
}

fn format_rate(bps: u64) -> String {
    let b = bps as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MiB/s", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.1} KiB/s", b / 1024.0)
    } else {
        format!("{bps} B/s")
    }
}

fn format_pressure(v: Option<f64>) -> String {
    match v {
        Some(v) => format!("{v:.2}%"),
        None => "—".to_string(),
    }
}

fn format_cpu_quota(quota: u64, period: u64) -> String {
    if period == 0 {
        return "—".to_string();
    }
    let cores = quota as f64 / period as f64;
    if cores >= 1.0 {
        format!("{cores:.2} 核")
    } else {
        format!("{:.0}% 单核", cores * 100.0)
    }
}

fn format_io(io: &Option<model::IoLimitStatus>) -> String {
    match io {
        Some(io) => format!(
            "读 {} / {} IOPS · 写 {} / {} IOPS",
            format_rate(io.read_bps),
            io.read_iops,
            format_rate(io.write_bps),
            io.write_iops
        ),
        None => "未限制".to_string(),
    }
}

fn format_limit_value(file: &str, value: &str) -> String {
    let v = value.trim();
    if v.is_empty() || v == "max" {
        return "max".to_string();
    }
    if file == "cpu.max" {
        let parts: Vec<&str> = v.split_whitespace().collect();
        if parts.len() >= 2
            && parts[0] != "max"
            && let (Ok(q), Ok(p)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>())
        {
            return format!("{v}（{}）", format_cpu_quota(q, p));
        }
        return v.to_string();
    }
    if matches!(file, "memory.high" | "memory.max" | "memory.low")
        && let Ok(n) = v.parse::<u64>()
    {
        return format_bytes(n);
    }
    v.to_string()
}

fn truncate(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        text.to_string()
    } else {
        let mut out: String = chars.into_iter().take(max.saturating_sub(1)).collect();
        out.push('~');
        out
    }
}

fn short_cgroup(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        format!("…/{}", parts[parts.len() - 2..].join("/"))
    }
}

fn exe_basename(path: Option<&str>) -> String {
    let Some(path) = path else {
        return "—".to_string();
    };
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn event_label(event: &str) -> &str {
    match event {
        "daemon_started" => "守护进程启动",
        "daemon_stopped" => "守护进程停止",
        "engaged" => "进入保活并施加限制",
        "released" => "退出保活并还原限制",
        "targets_changed" => "限制对象发生变化",
        other => other,
    }
}

fn event_tone(event: &str) -> Color {
    match event {
        "engaged" => C_AMBER,
        "released" => C_GREEN,
        "targets_changed" => C_CYAN,
        _ => C_MUTED_2,
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "critical" => 4,
        "isolate_pid" => 3,
        "throttle_group" => 2,
        _ => 1,
    }
}

fn kind_label(kind: &str) -> String {
    match kind {
        "critical" => "关键进程".to_string(),
        "isolate_pid" => "同组隔离".to_string(),
        "throttle_group" => "可限流".to_string(),
        "skip" => "跳过".to_string(),
        other => other.to_string(),
    }
}

fn kind_tone(kind: &str) -> Color {
    match kind {
        "critical" => C_CYAN,
        "isolate_pid" => C_VIOLET,
        "throttle_group" => C_AMBER,
        _ => C_MUTED_2,
    }
}

fn limit_kind(status: &RuntimeStatus, limit: &AppliedLimitStatus) -> (&'static str, Color) {
    if status.offenders.iter().any(|o| o.cgroup == limit.cgroup) {
        ("重负载限制", C_AMBER)
    } else if status
        .protected_limits
        .iter()
        .any(|p| p.cgroup == limit.cgroup)
    {
        ("保护性上限", C_VIOLET)
    } else if status.protection.iter().any(|p| p.cgroup == limit.cgroup) {
        ("关键服务保护", C_CYAN)
    } else {
        ("cgroup", C_MUTED_2)
    }
}

fn file_tone(file: &str) -> Color {
    match file {
        "cpu.max" => C_CYAN,
        "memory.high" | "memory.max" => C_AMBER,
        "memory.low" | "cpu.weight" => C_GREEN,
        "io.max" => C_VIOLET,
        _ => C_MUTED_2,
    }
}

// ---------- UI helpers ----------

fn text_widget(s: impl Into<String>, size: f32, color: Color) -> iced::widget::Text<'static> {
    text(s.into()).size(size).color(color)
}

fn panel_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_PANEL.into()),
        border: Border {
            color: C_BORDER,
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

fn root_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_BG.into()),
        ..Default::default()
    }
}

fn main_content_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_BG.into()),
        ..Default::default()
    }
}

fn topbar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_BG.into()),
        ..Default::default()
    }
}

fn statusbar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_BG.into()),
        border: Border {
            color: C_BORDER,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

fn mark_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(C_ACCENT.into()),
        border: Border {
            color: C_ACCENT,
            width: 0.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

fn pill_style(tone: Color) -> container::Style {
    container::Style {
        background: Some(Color { a: 0.10, ..tone }.into()),
        border: Border {
            color: Color { a: 0.32, ..tone },
            width: 1.0,
            radius: 99.0.into(),
        },
        ..Default::default()
    }
}

fn notice_style(tone: Color) -> container::Style {
    container::Style {
        background: Some(Color { a: 0.08, ..tone }.into()),
        border: Border {
            color: Color { a: 0.28, ..tone },
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

fn info_box_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.30, 0.78, 0.74, 0.06).into()),
        border: Border {
            color: Color::from_rgba(0.30, 0.78, 0.74, 0.2),
            width: 1.0,
            radius: 9.0.into(),
        },
        ..Default::default()
    }
}

fn row_box_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.58, 0.64, 0.72, 0.05).into()),
        border: Border {
            color: Color::from_rgba(0.58, 0.64, 0.72, 0.1),
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

fn row_selected_style() -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.30, 0.78, 0.74, 0.09).into()),
        border: Border {
            color: Color::from_rgba(0.30, 0.78, 0.74, 0.22),
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

fn hero_style(active: bool) -> container::Style {
    container::Style {
        background: Some(
            if active {
                Color::from_rgb(0.145, 0.128, 0.098)
            } else {
                C_PANEL_2
            }
            .into(),
        ),
        border: Border {
            color: if active {
                Color::from_rgba(0.98, 0.75, 0.14, 0.32)
            } else {
                C_BORDER
            },
            width: 1.0,
            radius: 14.0.into(),
        },
        ..Default::default()
    }
}

fn nav_button_style(_theme: &Theme, status: button::Status, active: bool) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            if active {
                C_PANEL_2
            } else if hovered {
                Color::from_rgba(1.0, 1.0, 1.0, 0.05)
            } else {
                Color::TRANSPARENT
            }
            .into(),
        ),
        text_color: C_TEXT,
        border: Border {
            color: if active {
                Color::from_rgba(0.30, 0.78, 0.74, 0.45)
            } else {
                Color::TRANSPARENT
            },
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => Color::from_rgb(0.42, 0.86, 0.82),
        button::Status::Disabled => Color::from_rgba(0.30, 0.78, 0.74, 0.35),
        button::Status::Active => C_CYAN,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: Color::from_rgb(0.02, 0.08, 0.14),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 9.0.into(),
        },
        ..Default::default()
    }
}

fn secondary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            if hovered {
                Color::from_rgba(0.22, 0.74, 0.97, 0.14)
            } else {
                Color::from_rgba(0.14, 0.145, 0.155, 0.92)
            }
            .into(),
        ),
        text_color: C_TEXT,
        border: Border {
            color: Color::from_rgba(0.58, 0.64, 0.72, 0.25),
            width: 1.0,
            radius: 9.0.into(),
        },
        ..Default::default()
    }
}

fn chip_button(_theme: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            if hovered {
                Color::from_rgba(0.98, 0.44, 0.52, 0.16)
            } else {
                Color::from_rgba(0.22, 0.74, 0.97, 0.09)
            }
            .into(),
        ),
        text_color: C_TEXT,
        border: Border {
            color: Color::from_rgba(0.22, 0.74, 0.97, 0.24),
            width: 1.0,
            radius: 99.0.into(),
        },
        ..Default::default()
    }
}

fn range_button_style(_theme: &Theme, status: button::Status, active: bool) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            if active {
                Color::from_rgba(0.22, 0.74, 0.97, 0.16)
            } else if hovered {
                Color::from_rgba(0.58, 0.64, 0.72, 0.09)
            } else {
                Color::from_rgba(0.12, 0.125, 0.135, 0.85)
            }
            .into(),
        ),
        text_color: if active { C_TEXT } else { C_MUTED },
        border: Border {
            color: if active {
                Color::from_rgba(0.22, 0.74, 0.97, 0.36)
            } else {
                C_BORDER
            },
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

fn progress_style(color: Color) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_theme| progress_bar::Style {
        background: Color::from_rgba(0.58, 0.64, 0.72, 0.12).into(),
        bar: color.into(),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 4.0.into(),
        },
    }
}

fn window_button<'a>(label: &'a str, message: Message, close: bool) -> El<'a> {
    button(text(label).size(13).color(C_MUTED))
        .padding([5, 10])
        .style(move |theme, status| window_button_style(theme, status, close))
        .on_press(message)
        .into()
}

fn window_button_style(_theme: &Theme, status: button::Status, close: bool) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let bg = if hovered {
        if close {
            Color::from_rgba(0.92, 0.43, 0.46, 0.85)
        } else {
            Color::from_rgba(1.0, 1.0, 1.0, 0.12)
        }
    } else {
        Color::TRANSPARENT
    };
    button::Style {
        background: Some(bg.into()),
        text_color: if hovered && close {
            Color::WHITE
        } else {
            C_TEXT
        },
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

fn card<'a>(content: impl Into<El<'a>>) -> Card<'a> {
    container(content)
        .padding(16)
        .width(Fill)
        .style(panel_style)
}

fn badge<'a>(label: &str, tone: Color) -> El<'a> {
    container(text(label.to_string()).size(10.5).color(tone))
        .padding([2, 7])
        .style(move |_| container::Style {
            background: Some(Color { a: 0.12, ..tone }.into()),
            border: Border {
                color: Color { a: 0.26, ..tone },
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn badge_el<'a>(label: &str, tone: Color) -> El<'a> {
    badge(label, tone)
}

fn stat_card<'a>(
    label: &'a str,
    value: String,
    sub: String,
    ratio: Option<f32>,
    tone: Color,
) -> El<'a> {
    let mut col = column![
        text(label.to_string()).size(11.5).color(C_MUTED),
        text(value).size(23).color(C_TEXT),
        text(sub).size(11).color(C_MUTED_2),
    ]
    .spacing(6)
    .width(Fill);
    if let Some(ratio) = ratio {
        col = col.push(
            progress_bar(0.0..=100.0, ratio.clamp(0.0, 100.0))
                .girth(6)
                .style(progress_style(tone)),
        );
    }
    container(col)
        .padding(15)
        .width(Length::FillPortion(1))
        .style(panel_style)
        .into()
}

fn pressure_row<'a>(label: &str, value: f32, tone: Color) -> El<'a> {
    column![
        row![
            text(label.to_string()).size(12).color(C_TEXT),
            space::horizontal().width(Fill),
            text(format!("{value:.2}%")).size(12).color(C_TEXT),
        ]
        .width(Fill),
        progress_bar(0.0..=100.0, value.clamp(0.0, 100.0))
            .girth(7)
            .style(progress_style(tone)),
    ]
    .spacing(4)
    .width(Fill)
    .into()
}

fn mini_stat<'a>(label: &str, value: String) -> El<'a> {
    container(
        column![
            text(label.to_string()).size(11).color(C_MUTED_2),
            text(value).size(19).color(C_TEXT),
        ]
        .spacing(4),
    )
    .padding([10, 13])
    .width(Length::FillPortion(1))
    .style(row_box_style)
    .into()
}

fn legend_dot<'a>(color: Color, label: &str) -> El<'a> {
    row![
        text("●").size(11).color(color),
        text(label.to_string()).size(11.5).color(C_MUTED),
    ]
    .spacing(4)
    .align_y(Alignment::Center)
    .into()
}

fn translate_reason(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("mem_available=") {
        if let Some((avail, threshold)) = rest.split_once('<') {
            let avail = avail.trim_end_matches("MiB");
            let threshold = threshold
                .trim_start_matches("release=")
                .trim_end_matches("MiB");
            return format!("内存 {avail} < {threshold} MiB");
        }
        return truncate(raw, 26);
    }
    if let Some(v) = raw.strip_prefix("psi_cpu_some=") {
        return format!("CPU PSI {}", truncate(v, 16));
    }
    if let Some(v) = raw.strip_prefix("psi_mem_some=") {
        return format!("内存 PSI {}", truncate(v, 16));
    }
    if let Some(v) = raw.strip_prefix("psi_io_some=") {
        return format!("I/O PSI {}", truncate(v, 16));
    }
    truncate(raw, 26)
}

fn summarize_reasons(event: &str, reasons: &[String]) -> String {
    if reasons.is_empty() {
        return match event {
            "released" => "压力解除，渐进恢复限制".to_string(),
            "daemon_started" => "服务启动".to_string(),
            "daemon_stopped" => "服务停止".to_string(),
            _ => "—".to_string(),
        };
    }
    let translated: Vec<String> = reasons.iter().map(|r| translate_reason(r)).collect();
    let joined = if translated.len() > 2 {
        format!("{} 等 {} 项", translated[..2].join("；"), translated.len())
    } else {
        translated.join("；")
    };
    truncate(&joined, 30)
}

fn friendly_offender_name(path: &str) -> String {
    let raw = path.rsplit('/').next().unwrap_or(path);
    let mut name = raw
        .trim_end_matches(".service")
        .trim_end_matches(".scope")
        .trim_end_matches(".slice");
    if let Some(stripped) = name.strip_prefix("app-") {
        name = stripped;
        if let Some((base, _)) = name.split_once('@') {
            name = base;
        }
        if let Some(last) = name.rsplit('.').next() {
            name = last;
        }
        while let Some((head, tail)) = name.rsplit_once('-') {
            if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
                name = head;
            } else {
                break;
            }
        }
        if let Some(idx) = name.rfind("-app")
            && name[idx + 4..].chars().all(|c| c.is_ascii_digit())
            && idx > 0
        {
            name = &name[..idx];
        }
    }
    if name.is_empty() {
        name = raw;
    }
    truncate(name, 16)
}

fn summarize_offenders(offenders: &[String]) -> String {
    if offenders.is_empty() {
        return "—".to_string();
    }
    let mut names: Vec<String> = Vec::new();
    for path in offenders {
        let name = friendly_offender_name(path);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let joined = if names.len() <= 2 {
        names.join("、")
    } else {
        format!("{}、{} 等 {} 个", names[0], names[1], names.len())
    };
    truncate(&joined, 32)
}

fn event_table_header<'a>() -> El<'a> {
    table_header(vec![
        ("时间", 15),
        ("事件", 19),
        ("触发原因 / 状态", 32),
        ("限制对象（进程名）", 34),
    ])
}

fn event_table_row<'a>(ts: u64, event: &str, reasons: &[String], offenders: &[String]) -> El<'a> {
    let tone = event_tone(event);
    let reason = summarize_reasons(event, reasons);
    let objects = summarize_offenders(offenders);
    let cols = vec![
        text(format_datetime(ts))
            .size(11)
            .color(C_MUTED_2)
            .font(Font::MONOSPACE)
            .width(Length::FillPortion(15))
            .into(),
        container(badge(event_label(event), tone))
            .width(Length::FillPortion(19))
            .into(),
        text(reason)
            .size(11.5)
            .color(C_MUTED)
            .width(Length::FillPortion(32))
            .into(),
        text(objects)
            .size(11.5)
            .color(if offenders.is_empty() {
                C_MUTED_2
            } else {
                C_CYAN
            })
            .font(Font::MONOSPACE)
            .width(Length::FillPortion(34))
            .into(),
    ];
    container(row(cols).spacing(8).align_y(Alignment::Center).width(Fill))
        .padding([7, 10])
        .width(Fill)
        .style(|_| container::Style {
            border: Border {
                color: Color::from_rgba(1.0, 1.0, 1.0, 0.05),
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn table_header<'a>(cols: Vec<(&'static str, u16)>) -> El<'a> {
    let mut row_items: Vec<El<'a>> = Vec::new();
    for (label, portion) in cols {
        row_items.push(
            text(label.to_string())
                .size(11)
                .color(C_MUTED)
                .width(Length::FillPortion(portion))
                .into(),
        );
    }
    container(row(row_items).spacing(8).width(Fill))
        .padding([7, 10])
        .width(Fill)
        .style(|_| container::Style {
            background: Some(Color::from_rgba(0.58, 0.64, 0.72, 0.06).into()),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn table_row<'a>(cols: Vec<El<'a>>) -> El<'a> {
    container(row(cols).spacing(8).align_y(Alignment::Center).width(Fill))
        .padding([8, 10])
        .width(Fill)
        .into()
}

fn mono_el<'a>(value: String, portion: u16) -> El<'a> {
    text_widget(value, 11.5, C_TEXT)
        .font(Font::MONOSPACE)
        .width(Length::FillPortion(portion))
        .into()
}

fn offender_row<'a>(off: &'a OffenderStatus) -> El<'a> {
    table_row(vec![
        mono_el(truncate(&off.cgroup, 76), 36),
        mono_el(
            format!(
                "{}（{}/{}）",
                format_cpu_quota(off.cpu_quota_usec, off.cpu_period_usec),
                off.cpu_quota_usec,
                off.cpu_period_usec
            ),
            16,
        ),
        mono_el(format_bytes(off.memory_high_bytes), 15),
        mono_el(
            off.memory_max_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "未启用".to_string()),
            15,
        ),
        mono_el(format_io(&off.io), 18),
    ])
}

fn protected_limit_row<'a>(p: &'a ProtectedLimitStatus) -> El<'a> {
    table_row(vec![
        mono_el(truncate(&p.cgroup, 76), 36),
        mono_el(
            p.cpu_max
                .as_ref()
                .map(|c| {
                    format!(
                        "{}（{}/{}）",
                        format_cpu_quota(c.quota_usec, c.period_usec),
                        c.quota_usec,
                        c.period_usec
                    )
                })
                .unwrap_or_else(|| "未触发".to_string()),
            16,
        ),
        mono_el(
            p.memory_high_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "未触发".to_string()),
            15,
        ),
        mono_el(
            p.memory_max_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "未启用".to_string()),
            15,
        ),
        mono_el(format_io(&p.io), 18),
    ])
}

fn load_cjk_font() -> Option<Vec<u8>> {
    const PATHS: [&str; 5] = [
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Medium.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Light.ttc",
        "/usr/share/fonts/adobe-source-han-sans/SourceHanSansCN-Regular.otf",
        "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
    ];
    for path in PATHS {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(bytes);
        }
    }
    None
}

fn app_theme() -> Theme {
    Theme::custom(
        "vitalguard-neutral",
        Palette {
            background: C_BG,
            text: C_TEXT,
            primary: C_ACCENT,
            success: C_GREEN,
            warning: C_AMBER,
            danger: C_RED,
        },
    )
}

fn window_icon() -> Option<window::Icon> {
    const ICON_RGBA: &[u8] = include_bytes!("../assets/icon-256.rgba");
    window::icon::from_rgba(ICON_RGBA.to_vec(), 256, 256).ok()
}

fn main() -> iced::Result {
    if let Some(code) = ipc::run_protection_helper_if_requested() {
        std::process::exit(code);
    }
    // Prefer Vulkan for GPU rendering. Without this, wgpu initializes its GL
    // backend on Wayland and panics inside khronos-egl when EGL is unavailable.
    // If Vulkan has no usable adapter, Iced falls back to tiny-skia software rendering.
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: executed at the start of main before any threads are spawned.
        unsafe {
            std::env::set_var("WGPU_BACKEND", "vulkan");
        }
    }

    let mut app = iced::application(App::new, App::update, App::view)
        .settings(iced::Settings {
            id: Some("vitalguard-rs-gui".to_string()),
            ..Default::default()
        })
        .title("vitalguard-rs")
        .subscription(App::subscription)
        .theme(|_: &App| app_theme())
        .window_size(Size::new(1240.0, 820.0))
        .window(window::Settings {
            size: Size::new(1240.0, 820.0),
            min_size: Some(Size::new(960.0, 640.0)),
            decorations: false,
            icon: window_icon(),
            platform_specific: window::settings::PlatformSpecific {
                application_id: "vitalguard-rs-gui".to_string(),
                ..Default::default()
            },
            ..Default::default()
        });
    if let Some(font) = load_cjk_font() {
        app = app.font(font);
    }
    app.run()
}
