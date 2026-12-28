# 总体架构

> 状态：**架构设计（当前定稿，供实现遵循）**。机制细节见 [design.md](design.md)，接口见 [cli.md](cli.md)，里程碑见 [roadmap.md](roadmap.md)。

## 1. 目标与非目标

### 目标

- 在 CPU/内存充足的前提下，于块设备读/写服务能力被后台任务打满、被保护进程出现卡顿之前/之时，快速识别重负载对象并限流；低速盘与高速盘均适用，最终指标是交互可服务性（UI 合成器帧调度、输入法响应、窗口时延、SSH 响应）。
- 保护桌面 UI、输入法、会话关键服务不被"连坐"限流。
- 压力恢复后自动解除限制，尽量不影响后台任务最终完成。
- 在任意退出路径下可恢复系统原状；默认只做可逆的 cgroup 级操作。

### 非目标（当前版本）

- 不处理磁盘空间耗尽、inode 耗尽（属于磁盘清理工具范畴）。
- 不替代 OOM killer、不调整内存回收策略（实验性 `vm.dirty_*` 调优除外，默认关闭）。
- 不修改 I/O 调度器（如切换到 BFQ），不改 CPU 调度/nice，不使用 SIGSTOP 冻结进程。
- 不支持 cgroup v1、非 systemd 发行版、容器内作为宿主级守护进程运行。
- 不做跨主机的集中管理。

## 2. 设计原则

1. **期望状态 + 协调（desired-state reconciliation）**：策略只计算"应该限流谁、上限多少"，不直接执行；执行层把系统实际状态协调到期望状态，天然幂等、可重试、可恢复。
2. **采集、决策、执行三层分离**：`collector` 只读；`policy` 是纯函数式状态机；`reconciler` + `backend` 是唯一有副作用的层。
3. **保护优先于限流**：无法确认安全时选择不限流（宁可漏限，不可误伤关键进程）。
4. **失败可恢复**：写入前先写日志（write-ahead）；退出、异常、重启时还原。
5. **dry-run 一等公民**：与真实模式共用同一条策略与协调代码路径，只把真实 backend 换成内存模拟 backend。
6. **内核优先、用户态兜底**：能用 cgroup v2 内核接口表达的约束（`io.max`）就不靠用户态轮询猜测；用户态只负责选择对象和计算上限。
7. **最小惊讶**：默认配置保守、可解释，所有阈值和路径可配置。

## 3. 关键架构决策

| 编号 | 决策 | 理由 |
|---|---|---|
| D1 | 主限流手段为 cgroup v2 `io.max`（`blk-throttle`），默认同时限流读/写维度（`rbps`/`wbps`/`riops`/`wiops`） | 目标机器调度器为 `kyber`，`ionice` / `io.weight` 无效；`io.max` 与调度器无关；读或写任一方向饱和均可治理，PSI 判定与设备速度无关 |
| D2 | 分两步交付：**M2 整组限流（cgroupfs）**，**M4 进程级隔离（systemd 临时 scope）**；两者都预留同一 `TargetKey` / 协调接口 | 先用简单机制验证策略效果；PID 迁移有 systemd 语义风险，单独立项验证 |
| D3 | `policy` 纯函数 + `reconciler` 协调期望/实际状态 | 策略可完全离线模拟测试；部分失败、重试、手动/自动冲突都收敛到协调器统一处理 |
| D4 | 单线程控制循环（actor 模型），无 async runtime；IPC 每连接一个短生命周期线程；CLI 轮询 `top` | 状态零锁、行为确定、依赖少；采样 1s 级完全够用 |
| D5 | 整组限流直接写 cgroupfs；仅 PID 隔离使用 systemd D-Bus（`zbus`，M4 引入） | 避免 systemd 外部属性残留；cgroupfs 写入更直接、可回读校验 |
| D6 | 运行日志（write-ahead journal）只放 `/run/vitalguard-rs/survival-journal.json`，MVP 不引入 `/var/lib` | 系统重启后 cgroup 已重建、限制自然消失；tmpfs 足够覆盖"daemon 被杀"场景 |
| D7 | 进程级隔离只依赖能连接到的 systemd manager（system / 当前 uid 的 user manager）；连接失败则告警并跳过该 PID，不做特权 helper | 控制复杂度；helper 方案留作未来扩展 |
| D8 | 依赖精简：`clap`、`serde`/`toml`/`serde_json`、`thiserror`/`anyhow`、`tracing`、`signal-hook`、`libc`；`zbus` 仅 M4 引入 | 缩短编译时间、降低供应链面 |
| D9 | **双作用模型**：① 任意受管对象可设 I/O 占用上限（ceiling）；② 按优先级类实现 I/O 抢占——`critical > interactive > normal > bulk`（可配置），争用时从低优先级到高优先级依次收紧，**每个类（含高优先级）都有可选 `ceiling` 硬上限**防失控程序独占设备；`critical`/受保护类不被争用性收紧 | 在 `kyber` 上由用户态闭环 + `io.max` 实现严格优先级；`io.latency`（延迟抢占）、BFQ `io.weight`/`io.prio.class` 作为可选增强在 M4 验证 |

## 4. 系统上下文与组件图

```
                   +--------------------------------------+
                   |            Linux kernel               |
                   |  PSI  /proc/<pid>/io  /proc/diskstats |
                   |  cgroup v2 (io.max / io.latency ...)  |
                   +------------------^-------------------+
                                      | cgroupfs 写入 / D-Bus
+------------------+   Unix socket   +----------------------+   D-Bus    +--------------------+
|  vitalguard-rs CLI | <-------------> |  vitalguard-rs daemon  | <--------> | systemd (system /  |
|  (用户/管理员)    |  JSON lines     |  (root, 常驻)         |  (M4)      | per-user manager)  |
+------------------+                 +----------------------+            +--------------------+
```

daemon 内部组件与依赖方向（箭头 = 调用/数据流，禁止反向）：

```
                         ┌──────────────────────────────────────────────┐
                         │              daemon (控制线程)                │
  IPC threads ──cmd──▶   │  ① collector.collect(now) ──▶ Snapshot        │
  signal thread ─cmd──▶  │  ② classifier.classify(snapshot) ──▶ Classif. │
                         │  ③ policy.step(snapshot, classif, now)        │
                         │        ──▶ PolicyDecision (auto desired)      │
                         │  ④ merge(manual desired, auto desired)        │
                         │  ⑤ reconciler.reconcile(desired, backend)     │
                         │        ├─ diff desired vs applied             │
                         │        ├─ journal (write-ahead)               │
                         │        └─ backend: cgroupfs / systemd / dry   │
                         │  ⑥ 更新共享只读报告（status / top 缓存）        │
                         └──────────────────────────────────────────────┘
        │
        ├── config（校验后的配置）      ├── state/journal（原始值 + 已施加记录）
        └── model（纯数据结构，被所有模块共享）
```

## 5. 模块划分与目录结构

| 模块 | 职责 | 禁止事项 |
|---|---|---|
| `cli` | 解析命令行参数；调用 IPC 或启动 daemon；`doctor` 的本地检查 | 不直接读写 cgroup |
| `config` | 加载/校验 TOML、默认值、区分可热重载与需重启字段 | 不包含运行时状态 |
| `model` | `Snapshot`、`ProcessKey`、`TargetKey`、`IoLimit`、`DesiredEntry`、`PolicyDecision` 等纯数据 | 无 I/O、无系统调用 |
| `collector` | 采集 PSI、进程 I/O 与身份、cgroup 归属、设备列表、`io.stat`；维护上次采样基线并产出 `Snapshot` | 不写文件、不做策略判断 |
| `classifier` | 根据关键进程名单、手动保护、cgroup 层级输出分类（`Critical` / `ThrottleGroup` / `IsolatePid` / `Skip`），并按 `[priority]` 规则分配优先级类（`critical` / `interactive` / `normal` / `bulk` 或自定义；cgroup 有效类 = 组内最高优先级） | 不直接读系统（输入为 `Snapshot` + 配置 + 覆盖项） |
| `policy` | 纯状态机：决定状态迁移、自动限流目标集合与上限（`Normal`/`Active`/`Releasing`）；始终施加各类 `ceiling` 硬上限，争用时按优先级从低到高选择受害者、动态收紧至 floor | 不做 I/O、不取时钟（时间由调用方传入）、不调用 systemd |
| `reconciler` | 合并手动/自动期望状态，对比已施加状态生成最小操作计划，调用 backend，维护日志记录与重试 | 不决定"该限流谁" |
| `actuator`（backend） | 低层执行：`cgroupfs`（M2）、`systemd` 临时 scope（M4）、`DryRun`（内存模拟）；实现 `Backend` trait | 不参与策略；不操作未在计划中的对象 |
| `state` | journal 文件读写、启动恢复、原子落盘 | 不直接写 cgroup |
| `survival` | 多资源保活（已实现 MVP）：根据内存余量/CPU PSI 触发，保护关键 cgroup（`cpu.weight`/`memory.low`），限制重负载 cgroup（`cpu.max`/`memory.high`/可选 `io.max`），write-ahead journal 还原 | 不处理 I/O 优先级抢占策略（由 policy/reconciler 负责） |
| `daemon` | 控制线程：定时 tick、处理命令/信号、编排上述模块、缓存报告 | 不包含解析/策略/写入细节 |
| `ipc` | 服务端（监听、连接线程、JSON Lines 编解码、命令分发到控制线程）与客户端 | 不直接操作内核接口 |

依赖方向：`cli → ipc(client) → (socket) → daemon → {collector, classifier, policy, reconciler → actuator, state, ipc(server)}`；`config`、`model` 为共享叶子模块，无副作用。

```
vitalguard-rs/
├── Cargo.toml
├── README.md
├── AGENTS.md
├── docs/
│   ├── README.md
│   ├── overview.md              # 项目介绍（功能、现状、安全）
│   ├── install.md               # 安装文件清单与卸载清理
│   ├── performance.md           # 性能开销实测、评价与优化建议
│   ├── architecture.md          # 本文
│   ├── design.md
│   ├── cli.md
│   ├── development.md
│   └── roadmap.md
├── config/                      # 可组合的多份 TOML 配置（代码中不内置默认进程）
│   ├── README.md
│   ├── 10-system.toml           # 系统/会话 + SSH 关键进程、保护 cgroup
│   └── 20-desktop.toml          # 桌面合成器/面板/输入法关键进程
├── locales/                     # 语言包（安装到 /usr/share/vitalguard-rs/locales/）
│   ├── README.md
│   ├── en.toml
│   └── zh-CN.toml
├── packaging/
│   └── vitalguard-rs.service    # systemd unit（随各安装包分发）
├── scripts/
│   └── package.sh               # 打包脚本：arch / deb / rpm / binary
└── src/
    ├── main.rs                  # 入口：解析 CLI，分派
    ├── lib.rs                   # 导出模块供测试
    ├── i18n.rs                  # 语言检测与语言包加载（--lang/配置/LC_ALL/LC_MESSAGES/LANG）
    ├── daemon.rs                # 控制线程主循环（含保活步骤）
    ├── cli/
    │   ├── mod.rs               # clap CLI：doctor/status/daemon、JSON/人类输出
    │   └── doctor.rs            # 环境自检（只读）
    ├── config/
    │   ├── mod.rs               # Config 各节、加载、校验
    │   └── survival.rs          # [survival] 保活配置
    ├── core/                    # 纯领域逻辑（无 I/O）
    │   ├── mod.rs
    │   ├── error.rs             # ConfigError
    │   ├── model.rs             # Snapshot / CgroupSample / MemoryStats / Classification 等
    │   ├── classifier.rs        # 关键进程、优先级规则、保护域判定
    │   └── policy.rs            # PolicyState（I/O QoS 状态机占位，M1 实现）
    ├── collector/
    │   ├── mod.rs               # Collector：编排 + 上次采样缓存
    │   ├── psi.rs               # /proc/pressure/{io,cpu,memory} 解析
    │   ├── procfs.rs            # /proc/<pid>/{stat,io,cgroup,comm,cmdline,exe}
    │   ├── cgroup.rs            # 叶子 cgroup 聚合、cpu.stat / memory.current
    │   ├── vmstat.rs            # /proc/vmstat 写回辅助遥测
    │   ├── meminfo.rs           # /proc/meminfo（MemAvailable/Dirty/Swap）
    │   └── disk.rs              # 设备号解析（mountinfo/sysfs）、整盘归一化、scheduler
    ├── guard/
    │   ├── mod.rs
    │   └── survival.rs          # 多资源保活：决策 + cgroupfs 执行 + write-ahead journal（已实现 MVP）
    ├── reconciler.rs            # （规划）I/O 限流目标 diff、合并、重试、调用 backend + journal
    ├── state.rs                 # （规划）I/O 限流 journal 读写 + 启动恢复
    ├── actuator/                # （规划）I/O 限流 Backend trait、cgroupfs/systemd/dry_run
    └── ipc/                     # （规划）daemon ↔ CLI 的 Unix socket JSON Lines 协议
```

## 6. 核心数据模型

```rust
// ---- 标识 ----
struct ProcessKey { pid: u32, starttime: u64 }          // 防 PID 复用
struct CgroupPath(String);                               // 绝对路径，如 "/system.slice/backup.service"
struct DeviceId { major: u32, minor: u32 }               // 显示/写入格式 "253:0"

// ---- 限制 ----
struct IoLimit {                                         // None = max（不限）
    rbps: Option<u64>, wbps: Option<u64>,
    riops: Option<u64>, wiops: Option<u64>,
}
type DeviceLimits = BTreeMap<DeviceId, IoLimit>;

// ---- 优先级类（有序：rank 越小优先级越高） ----
struct PriorityClassId(String);                          // "critical" | "interactive" | "normal" | "bulk" | 自定义
struct PriorityClass {
    id: PriorityClassId,
    rank: u16,
    ceiling: Option<DeviceLimits>,                       // 硬上限（含抢占上限）；None = 无静态上限
    floor: Option<DeviceLimits>,                         // 动态收紧下限；None = 继承 [limits]
    weight: Option<u32>,                                 // 仅 BFQ 可选
}
// 每个受保护/可限流对象带 `priority: PriorityClassId`；cgroup 取成员最高优先级。

// ---- 限流目标 ----
enum TargetKey {
    Group(CgroupPath),          // 整组限流（M2）
    Process(ProcessKey),        // PID 级隔离（M4 临时 scope）
}
struct DesiredEntry {
    target: TargetKey,
    priority: PriorityClassId,
    limits: DeviceLimits,       // 生效上限 = min(类 ceiling, 当前动态上限)
    source: LimitSource,        // Auto | Manual
    original_cgroup: Option<CgroupPath>, // Process 目标需要：原 cgroup 路径
}
struct AppliedEntry {           // journal 中的一条
    target: TargetKey,
    status: JournalStatus,      // Pending | Applied
    original: OriginalSnapshot, // Group: io.max 原文；Process: 原 unit/scope 信息
    unit: Option<String>,       // Process: 临时 scope unit 名
    applied_limits: DeviceLimits,
    source: LimitSource,
}

// ---- 采样与决策 ----
struct Snapshot {
    now: Instant,
    psi: PsiStats,                                  // some/full × avg10/avg60/avg300/total
    processes: Vec<ProcessSample>,                  // key, comm, uid, cgroup, read_bps, write_bps
    cgroups: BTreeMap<CgroupPath, CgroupSample>,    // 速率聚合、成员 ProcessKey
    devices: Vec<DeviceRef>,                        // id、名称、挂载点
    io_stats: Vec<CgroupIoStat>,                    // 启用 io 后可选
}
enum PolicyState { Normal, Active, Releasing }
struct PolicyDecision {
    state: PolicyState,
    auto_desired: BTreeMap<TargetKey, DesiredEntry>, // 当前期望的自动限流集合
    events: Vec<PolicyEvent>,                        // 进入/收紧/释放原因，用于日志
    summary: PolicySummary,                          // 供 status 展示
}
```

约定：

- 所有返回 `Vec<Action>`/`DesiredEntry` 的结构按 `TargetKey` 排序，保证日志与测试输出确定。
- `PolicyDecision.auto_desired` 是**完整集合**（不是增量），协调器据此增/改/删。删除自动目标时，若同一 `TargetKey` 存在手动目标，则保留手动目标（手动遮蔽自动）。
- `IoLimit` 的 `None` 表示该维度写 `max`；`DeviceLimits` 为空视为"不限"。

## 7. 运行时模型与并发

进程内共三类线程，全部使用标准库 `mpsc` 通信，不引入 async runtime：

```
+------------------+   Command{payload, reply}   +----------------------------------+
| IPC 连接线程 × N  | --------------------------> |         控制线程 (main)           |
| (每连接一个线程)   | <-------------------------- |  recv_timeout(到下一个 tick)      |
+------------------+        Response             |  ├─ 到点：执行 tick                |
+------------------+   Command{Signal(..)}       |  ├─ 收到 Command：立即处理          |
| 信号线程          | --------------------------> |  └─ 维护：policy、manual、报告缓存  |
| (signal-hook)     |                             +----------------------------------+
+------------------+                                        │
                                                            ▼
                                            IPC 线程只访问：reply channel + 只读报告缓存
                                            （status/top 的数据由控制线程每 tick 生成）
```

**控制线程（daemon）**

- 单线程拥有全部可变状态：`PolicyEngine`、手动目标表、运行时保护覆盖、`Reconciler` 的已施加状态、报告缓存。无需互斥锁。
- 循环骨架：

  ```rust
  loop {
      let now = Instant::now();
      if now >= next_tick {
          run_tick(&mut ctx, now);                 // collect → classify → policy → merge → reconcile → 刷新报告
          next_tick = schedule_next(now, interval); // 若落后超过一个周期，直接对齐 now（避免补跑风暴）
      }
      match rx.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
          Ok(cmd) => handle_command(&mut ctx, cmd, Instant::now()), // status/top 读缓存；limit/protect 等修改后立即 reconcile
          Err(RecvTimeoutError::Timeout) => continue,
          Err(RecvTimeoutError::Disconnected) => break,               // 所有发送端已退出 → 优雅关闭
      }
  }
  ```

- 每个 tick 的耗时应远小于采样间隔；单个对象执行失败不阻断其他对象，失败信息记录到报告缓存并在后续 tick 重试。
- 挂起/恢复：若某次采样与上次间隔超过 `interval_ms × 5`，采集器重置速率基线，返回速率 0 的快照并跳过本轮策略推进（避免把休眠时间算入速率）。

**IPC 线程**

- 监听线程 `accept()` 后为每个连接起短线程（或复用固定数量线程；连接是低频短请求）。连接线程逐行读取请求 JSON，解析为 `ipc::Request`，包装成 `Command` 发送给控制线程，等待 `reply` 后写回响应 JSON。
- 只读查询（`status`、`top`）返回控制线程缓存的最近报告，不触发采集；写命令（`limit`、`pause`、`protect`、`reload` 等）由控制线程更新状态并立即 reconcile，再返回结果。
- 连接线程设置读写超时（如 5 秒），防止慢客户端占线程；`shutdown` 命令与全局退出同路径。

**信号线程**

- 使用 `signal-hook` 的 `Signals` 线程监听 `SIGTERM`、`SIGINT`、`SIGHUP`、`SIGUSR1`，转为 `Command::Signal` 发给控制线程；空闲时阻塞在 `recv_timeout` 上，可被信号及时唤醒。

**单实例**

- 启动时对 `/run/vitalguard-rs/daemon.lock` 加 `flock(LOCK_EX | LOCK_NB)`，失败则报错退出（避免两个 daemon 同时改 cgroup）；同时清理无监听的陈旧 socket 文件。

**调度与热重载**

- 配置拆为两部分：`StartupConfig`（`general.socket`、`state_dir`、`general.log_level` 之外的日志级别可热更）与 `ReloadableConfig`（`monitor.interval_ms`、阈值、保护名单、上限、isolation 开关等）。`SIGHUP`/`reload` 重新读取并校验配置：校验失败则保留旧配置并返回错误；成功则原子替换 `ReloadableConfig`，并对已有目标继续沿用原快照（新参数在下一 tick 生效）。需要重启的字段变化时记录警告提示。

## 8. 一次 Tick 的协调流程（核心）

```
run_tick(now):
  snapshot        = collector.collect(now)                       # 只读
  classification  = classifier.classify(&snapshot, config, overrides)
  decision        = policy.step(&snapshot, &classification, now) # 纯逻辑；时间由参数传入
  auto_desired    = if paused { maintained_auto_desired } else { decision.auto_desired }
  manual_desired  = manual_targets (CLI limit 设置，来自控制线程状态)
  desired         = merge(manual_desired, auto_desired)          # 同一 TargetKey 手动优先
  report          = reconciler.reconcile(desired, backend, journal, dry_run)
  cache_status_and_top_reports(snapshot, classification, decision, report, now)
  emit_events(decision.events, report.errors)                    # 限速日志
```

**双作用在 tick 中的体现**

- **静态 ceiling**：对显式配置了 `ceiling` 的优先级类，`policy` 在 `Normal` 状态下也会把其受管对象纳入 `auto_desired`（`limits = min(ceiling, ...)`），持续生效；`ceiling` 对 `critical` 同样适用，用于约束高优先级程序失控（bug）。
- **动态抢占**：`Active` 时 `policy` 按受害者顺序收紧——从最低优先级类开始，类内按速率降序，压到该类 floor 后才上移；`critical` 与受保护对象永不进入争用性受害者集合。`policy` 内部维护每个目标的动态上限与收紧步数，输出的 `limits = min(ceiling, 动态上限)`。
- `Normal`/`Active`/`Releasing` 只描述"是否存在动态抢占限流"；静态 ceiling 是否存在由各目标的 `source/priority` 与 `limits` 区分展示。

**合并规则**

- `TargetKey` 相同：手动优先（自动目标让位，不进入 `desired`；若该手动目标被撤销且自动策略仍需要它，下一 tick 自动目标重新出现）。
- 不同 `TargetKey` 但作用于同一 cgroup（例如 Cgroup 目标与其中的 Process 目标同时存在）：不允许同时存在；`merge` 时若某 cgroup 已有手动 `Group` 目标，则跳过其中的自动 `Process` 目标（反之亦然，记录告警）。正常情况下策略不会为已整组限流的 cgroup 再生成 PID 目标。
- `paused` 时：自动目标冻结为暂停时刻的集合（保持限制不变），`policy.step` 仍可收集展示指标但结果不生效；手动命令照常生效。`pause --release` 清空冻结集合，恢复时策略从 `Normal` 重新开始。
- `isolation.mode = "group"` 时，policy 不产生 `Process` 目标；`"auto"` 时按分类结果产生（M4 前 `IsolatePid` 仅告警跳过，由 backend 返回 `Unsupported`）。

**协调器 diff（每个期望目标 / 已施加目标）**

| 期望 | 已施加 | 动作 |
|---|---|---|
| 无 | 无 | 无 |
| 有（Group） | 无 | 写 journal（Pending，含原始 `io.max`）→ 写 `io.max` → 标 Applied |
| 有（Group，上限变化） | 同 Target | 更新 `io.max`（保留原始快照）→ 标 Applied |
| 有（Process） | 无 | 写 journal（Pending）→ 创建带限制的临时 scope 并迁入 PID → 标 Applied |
| 有（Process，上限变化） | 同 Target | `SetUnitProperties` 更新 scope 上限 |
| 无 | 有（Group） | 写回原始 `io.max`（或 `max`）→ 删除 journal 条目 |
| 无 | 有（Process） | 解除 scope 限流（设为 `max`）；按 `return_on_release` 决定是否迁回；删除条目（scope 留给进程退出自动回收） |
| 任意 | 失败/待重试 | 保持 journal 现场；记录错误；下一 tick 重试（同一目标失败日志限速） |
| 有（目标对应的进程/cgroup 已消失） | 有 | 视同"无"执行释放；释放失败且对象不存在 → 强制清理 journal 条目 |

协调器细节：

- `applied` 与 `desired` 的比较使用结构相等（含完整 `DeviceLimits`），避免无意义写入。
- journal 中保留 `Pending` 条目：启动恢复与运行时都以 journal 为准决定如何回滚。
- 每个目标独立处理，单目标失败不影响其他目标；`ReconcileReport` 汇总成功/失败/跳过列表供 `status` 展示。
- `DryRunBackend` 实现同一 `Backend` trait，在内存中模拟 applied 状态并记录"would do"日志，不写 journal 文件、不碰系统。

## 9. 执行后端（Backend trait）

```rust
trait Backend {
    /// 为 Group 目标确保 io 控制器可用并施加限制。
    /// 返回原始快照（首次施加时由 backend 读取），失败时不改变任何限制。
    fn apply_group(&mut self, cgroup: &CgroupPath, limits: &DeviceLimits) -> Result<GroupApply>;
    fn restore_group(&mut self, entry: &AppliedEntry) -> Result<()>;

    /// M4：检查当前环境下该 PID 能否被隔离（manager 可达、非 MainPID 等）。
    fn can_isolate(&self, proc: &ProcessKey, original_cgroup: &CgroupPath) -> Result<IsolationPlan>;
    fn isolate_process(&mut self, plan: &IsolationPlan, limits: &DeviceLimits) -> Result<ScopeApply>;
    fn update_process_limit(&mut self, entry: &AppliedEntry, limits: &DeviceLimits) -> Result<()>;
    fn release_process(&mut self, entry: &AppliedEntry) -> Result<()>;
}
```

- **`CgroupfsBackend`（M2）**：`apply_group` 内完成"沿祖先链幂等启用 `+io` → 读取并保存原始 `io.max` → 合并写入目标设备行 → 回读校验"。`M4` 中 `can_isolate`/`isolate_process` 等返回 `Unsupported`。
- **`SystemdBackend`（M4）**：内部委托 `trait SystemdClient`（`ZbusClient` 真实实现，单测用 mock）。实现细节见 [design.md](design.md) 5.3：先 `GetUnitByPID` 记录原 unit/cgroup，`StartTransientUnit` 创建带限制的临时 scope（`PIDs` 属性迁入），收紧用 `SetUnitProperties`，释放只解除限流（可选迁回）。root 访问 user manager bus 失败时返回可诊断错误，协调器记录并跳过，不影响整组限流。
- **`DryRunBackend`（M0 起就有）**：Map 中维护模拟 applied + 固定时间延迟/可注入故障，供 CLI/策略/协调器联合测试。

`reconciler` 对 backend 的调用顺序与 journal 状态机在 `design.md` 5.4 中定义（write-ahead）。

## 10. 持久化与崩溃恢复

- **文件**：`/run/vitalguard-rs/survival-journal.json`，原子写入（写临时文件 → `rename`；`fsync` 待补强）。仅运行期有效。
- **写入时机（write-ahead）**：
  1. 施加新限制前，先写入 `Pending` 条目（含原始快照/原 unit 信息）；
  2. 执行 backend 操作成功 → 改为 `Applied`；
  3. 释放完成 → 删除条目。
  这样即使在"已写原始值但限制还没生效"时崩溃，下次启动按 journal 写回原始值也只是幂等恢复。
- **启动恢复**：daemon 在启用任何自动策略之前调用 `state::recover(&mut backend)`：逐条读取 journal 条目，Group 写回 `original_io_max`；Process 尝试解除 scope 限制（若 scope 已不存在则直接清理）。成功删除条目，失败保留并输出告警；`doctor` 展示残留条目，`status` 显示"存在未恢复限制"。
- **退出恢复**：收到 `SIGTERM`/`SIGINT`/`shutdown` 后，协调器以空期望状态执行释放（合法还原所有条目），然后删除 socket、释放锁并退出。panic 不保证完成释放，依赖下次启动恢复。
- **dry-run**：不读写 journal，仅在内存模拟。

## 11. 依赖选型（最终）

| 用途 | crate | 备注 |
|---|---|---|
| CLI 解析 | `clap`（derive） | `--help`、子命令、值解析 |
| 配置 | `serde` + `toml` | `#[serde(deny_unknown_fields)]` 防止拼写错误静默生效 |
| IPC | `serde` + `serde_json` | JSON Lines，请求/响应 tagged enum |
| 错误 | `thiserror`（库层）、`anyhow`（CLI/顶层） | 库错误可匹配，顶层带上下文 |
| 日志 | `tracing` + `tracing-subscriber`（env-filter） | 写 stderr 由 journald 收集 |
| 信号 | `signal-hook` | 独立信号线程，转 `Command::Signal` |
| 系统调用 | `libc` | `flock`、major/minor、uid、`statvfs` 等少量调用 |
| D-Bus（仅 M4） | `zbus`（blocking API） | 封在 `SystemdClient` trait 后；M0–M2 不引入 |

明确不引入：`tokio`/`async-std` 等 async runtime、`nix`（与 `libc` 二选一，选 `libc`）、重型 TUI 库（`top` 用简单表格输出即可）。

## 12. 性能与资源预算

- 常驻内存 < 20 MiB；tick CPU 时间 < 50 ms（进程数 ≤ 5000 时）。
- 采集优化：`comm`、`starttime`、`uid` 按 `(pid, starttime)` 缓存；`io`、`cgroup` 每次 tick 读取（文件小、开销低）；进入限流才需要完整对象排名，但每 tick 聚合本身也是 O(P)。
- 日志限速：状态不变不打印；同一错误对同一对象最多每 60s 一条；`debug` 级别输出每 tick 摘要。
- IPC 使用固定大小缓冲逐行读取，限制单请求行长度（如 64 KiB），防止内存滥用。

## 13. 路径约定

| 路径 | 用途 | 生命周期 |
|---|---|---|
| `/etc/vitalguard-rs/config.toml` | 主配置（可选，缺省用内置默认值） | 持久 |
| `/run/vitalguard-rs.sock` | CLI/GUI ↔ daemon 只读 IPC（当前权限 `0666`；未来控制通道改用受限权限） | 运行期 |
| `/run/vitalguard-rs/survival-journal.json` | write-ahead 日志：原值快照 + 已施加条目，用于崩溃恢复 | 运行期（tmpfs） |
| `/run/vitalguard-rs/daemon.lock` | 单实例 `flock` 锁 | 运行期 |
| `/usr/bin/vitalguard-rs` | 二进制安装路径 | 持久 |
| `/usr/lib/systemd/system/vitalguard-rs.service` | 服务单元（`packaging/vitalguard-rs.service`） | 持久 |

## 14. 测试架构

| 层 | 方式 | 是否需要 root |
|---|---|---|
| 解析器（PSI/procfs/cgroup/disk） | 纯函数 + `tests/fixtures/` 样本，含畸形/截断输入 | 否 |
| 分类器 | 构造 `Snapshot` + 配置 → 断言分类与受保护集合 | 否 |
| 策略 | 注入伪时间，回放脚本化 `Snapshot` 序列 → 断言 `PolicyDecision` 快照 | 否 |
| 协调器 | 使用 `DryRunBackend` + 临时 journal + 可注入故障（写失败、部分成功、重启恢复） | 否 |
| 配置 | TOML 样本 + 校验错误用例 | 否 |
| IPC | 临时 socket + dry-run daemon，测试协议与并发连接 | 否 |
| systemd 模块 | mock `SystemdClient` 测试流程与错误分支 | 否 |
| 真实 cgroupfs / 临时 scope / 真实负载 | `#[ignore]` + `IO_GUARD_RS_PRIVILEGED_TESTS=1`，按 [development.md](development.md) 第 4 节执行 | 是 |

`daemon` 与 `cli` 尽量薄，核心逻辑都在可单测的模块中；策略测试提供"黄金快照"回归输出。

## 15. 已知风险与降级策略

| 场景 | 行为 |
|---|---|
| 单个 `/proc/<pid>` 读取失败（进程退出/权限） | 跳过该进程，不视为错误 |
| PSI 文件不存在 | 真实模式启动报错退出；不支持无 PSI 内核 |
| 无 root / 无 cgroup2 / 无 `io` 控制器 | 真实模式拒绝启动并给出修复提示；dry-run 告警后继续只读采集 |
| 写 `io.max` 失败 | 记录错误并保留/恢复 journal 现场，标记该目标待重试，其他目标继续；日志限速 |
| 高优先级程序 I/O 失控（bug） | 类 `ceiling` 作为硬上限立即截断；持续触顶时 `status` 标 `at-ceiling` 并告警；其他类仍可使用 ceiling 之外的容量；`critical`/受保护类不被争用性动态收紧 |
| systemd D-Bus 不可用 / user bus 不可达 | 禁用进程级隔离并告警一次；整组限流不受影响；混合 cgroup 仅记录"无法安全限流" |
| 迁移 PID 后原 cgroup 消失 / 原 unit 不存在 | 保持临时 scope 直至进程退出；释放时只解除限流，不强行迁回 |
| daemon 崩溃/被杀 | write-ahead journal 保留现场；下次启动先恢复再进入正常循环 |
| journal 损坏 | 复制为 `survival-journal.json.corrupt` 并拒绝继续写入，提示人工检查/使用 `doctor` |
| 跨内核/发行版差异 | 明确支持范围；`doctor` 自检并给出降级提示 |

## 16. 扩展性预留

- **按设备独立策略**：`DeviceLimits` 与 `Capabilities` 已按设备组织；策略当前输出同一组上限到所有受管设备，未来在 `policy` 中增加按 `DeviceId` 的状态即可，不影响协调器与 backend。
- **新的保护/限流后端**：如 `io.latency` 保护、`SetUnitProperties` 整组限流，只需扩展 `Backend` trait 的方法或新增 backend 实现。
- **策略插件化**：`policy` 输入输出均为纯数据，可替换为按时段/应用标签等不同策略。
- **特权 helper**：若 M4 验证 root 无法访问 user manager bus，可新增 `SystemdClient` 实现（经 helper 转发），不影响上层。
