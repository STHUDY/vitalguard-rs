# 性能开销评估

本文记录 `vitalguard-rs` 守护进程常驻运行时的性能开销、测试方法和优化结果。数据基于 release 构建，测试服务器为 `47.79.92.86`（2 vCPU / 701 MiB / Debian 12 / 约 110 个进程 / 27 个 cgroup）。

## 1. 结论摘要

- **空闲开销（优化后）**：在测试服务器上实测约 **0.18% 单核**（60 秒内 11 个调度 tick，含启动开销），RSS 约 **4.5 MiB**，单线程。
- **优化前空闲开销**：同机默认 1000 ms 全量轮询约 **0.95% 单核**（20 秒 19 个 tick），单次全量采集约 8.65 ms（collect 6.28 ms + classify 2.36 ms）。
- **主要优化**：
  - 快慢分层采集：空闲时每 250 ms 只探测 `/proc/pressure/*` 与 `/proc/meminfo`（约 0.05 ms/次），每 5 秒才执行一次全量 `/proc` 扫描；发现压力时立即全量扫描；
  - 进程静态元数据（`exe`、`cmdline`、`uid`）按 `(pid, starttime)` 缓存 30 秒，`comm` 变化或 TTL 到期立即刷新；`stat`/`io`/`cgroup` 仍每次读取以保证速率与 cgroup 归属准确；
  - 设备解析结果缓存 30 秒；
  - 分类器的 glob pattern 预编译，字面量与 ASCII 通配符不再产生临时 `Vec<char>` 分配；测试服务器上 `classify` 从 2.36 ms 降到约 **0.15 ms**；
  - 保活 Active 期间相同目标计划 5 秒内不重复读写 cgroupfs，journal 内容未变化时不重写磁盘；
  - `log_tick()` 在未启用 debug 日志时不做排序和字符串格式化；
  - IPC 状态/历史/进程 JSON 结果缓存，并直接输出缓存 JSON，去掉 `serde_json::Value` 中间树与整份记录克隆。
- **响应延迟**：默认 `trigger_samples = 2` 时，内存压力可在约 **250–500 ms** 内进入保活并施加限制（测试服务器实测约 256 ms）；CPU 压力仍沿用 `some avg10` 阈值语义（10 秒滑动平均），未改变既有触发策略。
- **Active 期间**：测试服务器强制保活状态下 30 秒平均约 **0.6% 单核**（主要为每秒一次全量快照），真实写入 cgroup 的控制文件操作只在目标/限制变化时发生。

## 2. 优化前后对比（测试服务器）

测试条件：root、`daemon --dry-run`、相同 `config/10-system.toml` + `config/20-desktop.toml`，采样窗口从进程启动 1 秒后开始读取 `/proc/<pid>/stat` 的 utime+stime。

| 场景 | 优化前 | 优化后 |
|---|---|---|
| 空闲 / 默认（约 110 进程） | 约 0.95% 单核（19 ticks / 20 s） | 强制空闲 0.18% 单核（11 ticks / 60 s，含启动） |
| 单次全量扫描 `collect` | 6.28 ms | 5.21 ms |
| 单次全量扫描 `classify` | 2.36 ms | 0.15 ms |
| 单次快层探测 `probe_system` | — | 0.054 ms |
| 常驻内存 RSS | 4.8 MiB | 4.5–4.6 MiB |
| 触发延迟（`trigger_samples = 2`） | 约 1–2 s | 实测约 256 ms（内存压力） |
| 强制 Active（30 s，每秒全量） | — | 约 0.6% 单核 |

说明：测试服务器的 `MemAvailable` 在 128 MiB 阈值附近波动，默认配置下会频繁进入保活；上表"空闲"数据使用了临时测试配置关闭压力触发，以测量纯空闲稳态。测试配置仅位于测试机 `/tmp`，不随软件包发布。

本机桌面（Arch / KDE Wayland，约 300+ 可见进程的非 root `--dry-run`）上，同样 20 秒窗口的 CPU 从约 2.9% 单核降到约 0.45% 单核；root 守护进程此前在约 800 个可见进程下平均约 5% 单核。

## 3. 当前架构

```text
快层（250 ms，仅全局小文件）
  /proc/pressure/{io,cpu,memory}, /proc/meminfo
        │ 空闲且无压力：只刷新 GUI 在线心跳/系统读数
        │ 检测到压力：立即触发全量扫描
        ▼
全量层（压力出现时立即；Active 期每 sample_ms；空闲每 5 s）
  /proc/<pid>/{stat,io,cgroup} + 缓存的 exe/cmdline/uid
  /sys/fs/cgroup/<leaf>/{memory.current,cpu.stat}
  设备解析结果缓存（30 s）
        │
        ▼
分类器（预编译 glob） → 保活状态机 → 变化时才写 cgroup/journal
```

相关代码位置：

- `src/collector/mod.rs`：`probe_system()` 快层探测、`Collector::collect()` 全量采集、进程元数据与设备缓存；
- `src/daemon.rs`：快慢分层调度、空闲 5 秒刷新、压力触发立即扫描、`log_tick` 日志级别门控；
- `src/core/classifier.rs`：`GlobPattern` 预编译匹配；
- `src/guard/survival.rs`：`pressure_detected()` 快速判断、Active 计划签名去重、journal 去重持久化；
- `src/ipc.rs`：JSON 结果缓存、`refresh_system_status()` 低成本刷新系统读数。

## 4. 限制与后续方向

- Active 期间仍按 `sample_ms`（默认 1 s）执行全量 `/proc` 扫描以复核 offender 与释放条件；在 110 进程服务器上约 0.6% 单核，数千进程大主机仍会相应升高。后续可将 Active 期改为直接读取 cgroup `io.stat`/`cpu.stat` 或使用 `inotify`/PSI trigger 事件驱动；
- CPU 触发沿用 PSI `some avg10`（10 秒窗口），内存触发使用瞬时 `MemAvailable`，因此内存压力响应为亚秒级、CPU 持续高压的判定仍有一定平滑延迟；
- 快层探测间隔（250 ms）与空闲全量刷新间隔（5 s）目前为内置常量，尚未暴露为配置项；
- 非 root 运行时部分 `/proc/<pid>/io` 因权限不可读会被跳过；生产环境 root 守护进程可读进程更多，开销随可见进程数增长；
- 设备热插拔/更换最长在 30 秒缓存 TTL 后生效。

## 5. 降低开销的用户侧选项

```toml
[monitor]
interval_ms = 1000      # 监控基础周期

[survival]
enabled = true
sample_ms = 1000        # Active 期全量复核周期；空闲期不受此值影响（250ms 快层 + 5s 全量刷新）
```

- 保持日志级别为默认 `info` 或更高，避免长期开启 `--log-level debug`（会输出每 tick 详情并增加 journal 写入）。
- 如果完全不需要保活，可设置 `[survival] enabled = false`；此时按 `monitor.interval_ms` 执行全量采集。
