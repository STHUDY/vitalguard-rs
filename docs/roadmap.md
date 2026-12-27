# 路线图与决策记录

> 状态：设计定稿，进入实现阶段。**首发版 1.0 = M0–M3**（整组限流 + 自动闭环）；**1.1 = M4**（PID 级隔离与内核机制评估）。每个里程碑结束更新本文档状态。

## 版本与里程碑映射

| 版本 | 里程碑 | 范围 |
|---|---|---|
| 1.0 | M0–M3 | 配置 + CLI + 只读采集；纯策略状态机（优先级类、ceiling、抢占顺序）；cgroupfs 整组 `io.max` + 协调器 + journal；真实负载验证与参数标定 |
| 1.1 | M4 | systemd 临时 scope PID 级隔离；`io.latency` / BFQ `io.weight` / `io.prio.class` / `vm.dirty_*` 实验评估与按需启用 |
| 后续增强（不阻塞） | — | `preempt_budget`（滑动窗口抢占额度）、`max_share` 容量百分比默认 profile、按设备独立策略、TUI/GUI 等 |

## 里程碑

### M0：骨架、配置与只读采集（已完成 2026-12-28）

**目标**：普通用户可运行，看到真实环境数据，但没有任何写操作。

- [x] 引入依赖、拆分 `lib.rs` / `main.rs`，搭好模块骨架与 `clap` CLI（`doctor`、`status --dry-run`、`daemon --dry-run`）。
- [x] `config`：加载 TOML、默认值、校验、未知字段报错、单元测试（含 `[priority]` 类与规则校验、`[limits]` 读写维度、设备覆盖、`"max"` 语义）。
- [x] `collector`：PSI、`/proc/<pid>/{stat,io,cgroup,comm,cmdline,exe}`、`/proc/vmstat` 写回辅助指标、叶子 cgroup 读写聚合、设备号解析（`/proc/self/mountinfo` + sysfs）、样本夹具测试。
- [x] `classifier`：关键进程名单全部来自配置文件（`config/10-system.toml` + `20-desktop.toml`，代码中无内置默认进程）、优先级规则匹配（`comm`/`exe`/`cgroup_prefix`/`uid`，规则声明顺序先命中先得）、祖先闭包/显式前缀边界保护判定、单元测试。
- [x] `model`：`Snapshot`、`ProcessClassification`、`Classification` 等数据结构与 JSON 序列化（`DesiredEntry` 随 M1 策略落地）。
- [x] `doctor` 与 `status --dry-run`（本地只读快照；`--json` 机器可读）；`daemon --foreground --dry-run [--once]` 只读 tick 循环与信号优雅退出。

**验收结果**：`cargo test`（61 个单元测试 + 8 个 CLI 冒烟测试）、`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 全部通过；非 root 运行 `doctor`（退出码 4 表示需要 root 的检查项失败）与 `status --dry-run`、`daemon --foreground --dry-run --once` 正常输出 PSI、设备、Top 进程/cgroup 读写速率、分类/优先级类结果；代码路径无 `/sys/fs/cgroup` 写入。

### M1：策略状态机

**目标**：纯逻辑可验证。

- [ ] `collector` 增加 cgroup 级 `io.pressure` 读取（受保护叶子 cgroup 与候选 cgroup），状态/JSON 输出暴露每个受保护 cgroup 的压力值。
- [ ] `policy` 状态机：Normal/Active/Releasing、防抖、收紧/放宽、暂停、手动限制优先、候选为空处理；按 [design.md](design.md) 2.1/4.1 实现控制信号分层——`G`（全局 PSI）用于进入 Active，`P`（受保护 cgroup `io.pressure` 最大值，缺省回退 `G`）用于 Active/Releasing 的收紧与释放判断，避免限流自身等待抬高全局 PSI 造成正反馈。
- [ ] 优先级类与抢占逻辑：`classifier` 按 `[priority]` 规则归类（cgroup 取最高优先级成员）；`policy` 实现受害者按优先级从低到高收紧、每类 `ceiling` 硬上限始终生效、`critical`/受保护类不被争用性收紧、超 ceiling 触发 `at-ceiling` 事件。
- [ ] 默认读写双维度动态限流（`rbps`/`wbps`/`riops`/`wiops`，单维度可配置为 `max` 关闭）；`offender_metric` 默认 `"total"`。
- [ ] 模拟测试：脚本化 PSI/速率序列回放，覆盖边界、抖动、优先级顺序、ceiling 截断、floor 边界、高优先级失控场景。
- [ ] 日志/事件输出抽象（策略返回原因码，daemon 统一记日志）。

**验收**：不依赖 root 的策略单测覆盖 [design.md](design.md) 4.1–4.3 与 3.4 的所有必测项；固定输入序列的决策快照稳定可复现。

### M2：执行器、daemon、IPC 与部署

**目标**：`sudo vitalguard-rs daemon` 可在真实机器上保护桌面与 SSH 会话，CLI 可查询与控制。

- [ ] `actuator/cgroupfs`：幂等启用 `+io`、保存/写回 `io.max`（`min(静态 ceiling, 动态上限)`）、失败回滚、只读回读校验。
- [ ] `reconciler` + `state`：期望/实际状态 diff、write-ahead journal（`/run/vitalguard-rs/survival-journal.json`）原子写入、启动恢复、退出恢复、信号处理。
- [ ] `daemon`：主循环、单实例锁、SIGHUP 重载、`--dry-run` 零副作用。
- [ ] `ipc`：Unix socket JSON Lines 协议、`status`/`top`/`protect`/`limit`/`pause`/`resume`/`reload`。
- [ ] `packaging/vitalguard-rs.service`、示例配置、安装说明、README 更新。
- [ ] 特权集成测试脚本/文档（`#[ignore]` + `IO_GUARD_RS_PRIVILEGED_TESTS=1` 门控）。

**验收**：在测试机真实写负载下进入 Active、`io.max` 生效、PSI 下降、负载结束自动恢复；SIGTERM 与 SIGKILL 后均能恢复或启动时恢复；`status` 信息与实际 cgroup 文件一致。

### M3：真实负载验证与参数标定（1.0 发布）

**目标**：用可复现基准证明 UI 与 SSH 交互时延改善，且不过度影响后台任务，沉淀默认值。

- [ ] 编写基准测试脚本：写负载（顺序写、fsync 密集、编译/解压）与读负载（冷缓存顺序读、随机读、索引/备份读取），覆盖**低速盘（HDD/eMMC/SATA SSD）与高速盘（NVMe）**；记录 PSI、设备读写吞吐、`nr_dirty`/`nr_writeback`、后台任务总耗时、UI 帧时延/输入延迟、SSH 命令响应时延。
- [ ] 校验并回写【待验证】清单（[development.md](development.md#41-前置验证只读--最小写入)）第 1–3 项：systemd 共存、`io.max` 语义与恢复方式、`/proc/<pid>/io` 读写统计口径与 `io.stat` 一致性。
- [ ] 标定默认阈值/上限/floor/收紧步数；输出设备类别预设（`hdd`/`sata-ssd`/`nvme`）与负载预设（`desktop`/`server`）。
- [ ] 优先级抢占实测：低优先级重负载 + 高优先级交互负载并发；高优先级失控负载触顶 `ceiling` 后设备仍有剩余服务能力；输出各类 `ceiling` 建议默认值（M3 后以容量百分比 profile 表达，如 `critical` 80%、`interactive` 60%）。
- [ ] SSH 场景实测：写压力下登录、回显、命令执行保持响应。
- [ ] 多桌面环境验证（至少 KDE Plasma/Wayland；可选 GNOME/Hyprland）。
- [ ] `doctor` 完善（残留限制检测、修复提示）；发布 1.0 文档与基准报告。

**验收**：有前后对比数据；在 CPU/内存充足前提下，**读饱和与写饱和场景下** UI 帧时延/输入延迟与 SSH 交互时延均有统计显著改善（覆盖至少一类低速盘与 NVMe），后台任务只变慢但能完成，无残留限制；默认配置在目标机器上稳定运行无明显误伤；内存/CPU 开销满足预算（< 20 MiB 常驻，tick < 50 ms）。**若改善不显著，不视为通过 M3，需回到假设重新评估机制。**

### M4：进程级隔离与可选增强（1.1）

**目标**：覆盖混合 cgroup（终端/SSH 会话内重负载）场景与内核级保护，按收益决定是否默认开启。

- [ ] `actuator/systemd`：D-Bus 封装（mock + zbus 实现）、临时 scope 创建/收紧/释放、迁移/迁回策略；按 [design.md](design.md) 5.3 的安全规则（不迁空、不迁 MainPID、不 stop）。
- [ ] 验证 root 访问 user manager bus（`/run/user/<uid>/bus`）并调用 `StartTransientUnit`/`AttachProcessesToUnit`；不可行时告警跳过该 PID（不做特权 helper）。
- [ ] 验证 `io.latency`（内核侧延迟抢占）在 `kyber` 下的效果、单位与 sibling/跨 slice 语义；决定是否提供 `experimental.io_latency_enabled`。
- [ ] 评估 BFQ 设备上 `io.weight`（类权重）与 `io.prio.class`（`blk-ioprio`：`promote-to-rt`/`restrict-to-be`/`idle`）的可选启用条件与收益（`kyber` 下不启用）。
- [ ] 评估 `vm.dirty_*` 调优收益与风险（默认关闭）。
- [ ] 混合 cgroup 场景实测：终端/SSH 会话内编译或解压时 shell 与 UI 保持流畅，重负载 PID 被单独限流；不同优先级进程可分别归类。
- [ ] 评估后续增强：`preempt_budget`（滑动窗口抢占额度）与 `max_share`（设备容量百分比默认配置糖）是否需要实现。
- [ ] 多设备策略、`top` 增强（IOPS 列、优先级类/受限标记）等优化项按优先级选做。

**验收**：混合 cgroup 压力测试中，目标 PID 被隔离并限流、关键进程不被动态限流、进程退出/释放/daemon 崩溃后无残留 scope 或可清理；全部安全清单项通过。

## 已确认的产品与策略决策（2026-12-28）

| 编号 | 决策 |
|---|---|
| A0 | **目标前提与目标**：CPU/内存资源充足，瓶颈为块设备读/写服务能力被后台任务打满（低速盘 HDD/eMMC/SATA SSD 与高速盘 NVMe 均可能发生）；最终目标是保障被保护进程（UI、SSH、用户配置程序）的交互流畅性 | 
| A1 | **首发版 1.0 = M0–M3**（整组限流 + 自动闭环）；**M4 = 1.1**（PID 级隔离与内核机制评估） |
| A2 | 首发版交互形态为**配置文件 + CLI**；TUI/GUI 后置；CLI 支持临时覆盖与 `status`/`top` |
| A3 | 程序规则匹配：`comm`、`exe`（可执行路径）、`cgroup_prefix`/unit、手动 PID；优先级：手动 PID > cgroup > exe > comm；`[[priority.rules]]` 按声明顺序先命中先得 |
| A4 | 默认保护：`critical` 内置 UI 关键进程 + SSH 接入/登录/恢复通道；`interactive` 含前台应用、交互式 shell、`tmux`/`screen`；其余 `normal`，完全可配置 |
| A5 | M3 验收指标：写压力下 UI 帧时延/输入延迟、SSH 登录与命令响应时延、后台任务耗时、限制残留检查；改善不显著不算通过 |
| B1 | 默认**读写双维度动态限流**（`rbps`/`wbps`/`riops`/`wiops` 全部启用；单维度可配置为 `max` 关闭）；`offender_metric = "total"` 默认按读写总速率识别重负载对象（可配 `"read"`/`"write"`） |
| B8 | 设备类别/负载预设：M3 在 HDD、SATA SSD、NVMe 上分别标定，产出 `hdd`/`sata-ssd`/`nvme` 与 `desktop`/`server` 预设；PSI 判定与设备速度无关 |
| B2 | 允许 `critical` 配置 `ceiling`（防高优先级程序 bug 失控）；`critical` 永不参与争用性动态收紧 |
| B3 | 首发版**默认不设静态 `ceiling`**，仅提供配置示例；M3 标定后以设备容量百分比 profile 提供默认（如 `critical` 80%、`interactive` 60%） |
| B4 | `max_share`（容量百分比配置糖）与 `preempt_budget`（时间窗抢占额度）不阻塞首发版，属于后续增强 |
| B5 | 初始阈值/上限/floor 用当前经验值占位（PSI 15%/5%、`wbps` 20 MiB/s、`wiops` 2000、floor 4 MiB/s/300 等），M3 实测后标定；提供 `desktop`/`server` 预设 |
| B6 | `interactive`/`normal` 仅在所有更低优先级类到 floor 后才可作为最后手段被动态收紧；`critical`/手动 `protect` 永不被争用性收紧 |
| B7 | 高优先级触顶行为：截断在 `ceiling` + `at-ceiling` 告警；不自动降级、不杀进程 |
| C1 | 整组限流先直接写 cgroupfs；M3 验证 systemd 不清外部 `io.max`，若冲突再增加 `SetUnitProperties` 后端 |
| C2 | M4 实测 root 访问 user manager bus；不可行则告警跳过 PID 隔离，不做特权 helper |
| C3 | `io.latency`、BFQ `io.weight`/`io.prio.class`、`vm.dirty_*` 不进入 1.0 默认路径；仅 M3/M4 实验评估 |
| C4 | journal 为准恢复并告警外部改动；`doctor` 列出残留；journal 损坏保留为 `.corrupt` 不自动删 |
| C5 | 热重载：`interval_ms`、阈值、保护/优先级规则、上限可热更；`socket`、`state_dir` 需重启；已有快照继续沿用 |
| C6 | 缺省配置用内置默认值；未知字段报错；启动校验 `floor ≤ ceiling` 等 |
| D1 | License：**Apache-2.0** |
| D2 | 发布形态：crates.io 包 `vitalguard-rs` + AUR 包 + `packaging/vitalguard-rs.service` + 示例配置；GitHub 放在个人 namespace |
| D3 | CI：普通 CI 只跑非特权单测；特权集成测试自托管 runner/VM，`#[ignore]` + `IO_GUARD_RS_PRIVILEGED_TESTS=1` |
| D4 | 基准测试资产作为 M3 验收与 README 证据 |
| D5 | 配置文件 schema/JSON 协议带版本字段 |

## 风险与缓解

| 风险 | 影响 | 缓解 |
|---|---|---|
| systemd 清除外部 `io.max` 或 `io` 控制器配置 | 限流失效 | M3 验证；备选后端 `SetUnitProperties`；持续回读校验并重试 |
| 迁移 PID 破坏 systemd unit 追踪 | 应用被误判退出/无法管理 | 只在混合 cgroup 使用；不迁 MainPID、不迁空；默认释放不迁回；充分集成测试 |
| root 无法访问 user manager bus | 进程级隔离不可用 | 回退为整组/告警跳过；不做特权 helper |
| 写路径根因并非带宽（如 fsync/jbd2 串行化、reclaim） | 实测改善不显著 | M3 基准先验证假设；必要时转向多机制（`io.latency`、dirty 调优、BFQ）并重评范围 |
| 限流上限过严影响后台任务 | 编译/备份耗时显著增加 | floor 保底、自适应收紧有上限、配置可调、按场景预设 |
| 阈值误判/抖动 | 频繁施加/解除限制 | PSI avg10 + 连续采样 + 冷却期 + 最短保持时间；模拟回放测试 |
| `/proc/<pid>/io` 写回口径偏差或读取失败 | 漏判/错判重负载对象 | root 下权限充足；读取失败跳过并统计；启用 io 后 `io.stat` 的 `wbytes` 交叉校验 |
| daemon 崩溃留下限制 | 后台任务长期被限 | 退出恢复 + 启动恢复 + `doctor` 残留检测 + 文档说明手工恢复 |
| 跨内核/发行版差异 | 行为不一致 | 明确支持范围（Linux + cgroup v2 + systemd）；doctor 自检与降级提示 |

## 仍需在实现/实测中确认的问题

1. **M3 验证项**：systemd 共存与 `io.max` 行为；`/proc/<pid>/io` 写回统计口径 vs `io.stat`；`io.max` 恢复语义；真实写负载下 UI/SSH 时延改善幅度；默认参数与设备容量标定。
2. **M4 验证项**：root 访问 user manager bus；`StartTransientUnit` 的 `PIDs` 属性；迁回原 unit 的安全性与 `return_on_release` 默认值；`io.latency` 在 `kyber` 下的效果与层级语义。
3. **后续迭代**：按设备独立状态机；多小任务聚合限流 Top-N；是否用合成器活动窗口信息扩展关键进程识别；`preempt_budget` 与 `max_share` 的具体表达；配置文件 schema 版本演进。

## 决策记录

| 日期 | 决策 | 说明 |
|---|---|---|
| 2026-12-27 | 中文名「保活卫士」，英文名 `vitalguard-rs` | 避免与已有 GitHub 组织/仓库/npm 包 `io-guard` 冲突；crates.io 当前可用 |
| 2026-12-27 | 目标场景：磁盘写入飙升导致 UI 与 SSH 卡顿 | 以写路径为主；不包含磁盘空间耗尽处理 |
| 2026-12-27 | 形态：自动守护进程 + CLI，Rust 实现 | 开源项目 |
| 2026-12-27 | 核心执行机制：cgroup v2 `io.max` | 目标机器调度器为 `kyber`，`ionice`/`io.weight` 无效 |
| 2026-12-27 | 文档先行，实现按 M0–M4 推进 | 当前仓库仅骨架与文档 |
| 2026-12-27 | 当前架构设计（D1–D9）：纯策略 + 期望状态协调（reconciler）+ Backend 抽象 | 见 architecture.md 第 3 节；dry-run 复用同一协调路径 |
| 2026-12-27 | 并发模型：单控制线程 actor + IPC 连接线程 + 信号线程，无 async runtime | 状态零锁；CLI 轮询 `top` |
| 2026-12-27 | M2 仅做 cgroupfs 整组限流；systemd 临时 scope 隔离延后到 M4，`zbus` 仅 M4 引入 | 降低前期风险与依赖 |
| 2026-12-27 | 运行日志定名 `/run/vitalguard-rs/journal.json`（保活模式实现后实际路径为 `/run/vitalguard-rs/survival-journal.json`），write-ahead 写入；不引入 `/var/lib` | 崩溃恢复幂等；系统重启后无需持久 |
| 2026-12-27 | PID 隔离只用可达的 systemd manager，失败告警跳过；不做特权 helper | 控制复杂度，helper 留作扩展 |
| 2026-12-27 | 双作用模型：占用上限（ceiling）+ 按优先级 I/O 抢占（严格优先级、工作守恒） | 四级默认类 critical/interactive/normal/bulk（可配置）；争用时低优先级先收紧；每类可选 `ceiling` 硬上限含高优先级；`critical`/受保护类不被争用性收紧 |
| 2026-12-27 | 优先级抢占由用户态闭环 + `io.max` 实现；`io.latency`、BFQ `io.weight`/`io.prio.class` 为 M4 可选增强 | 目标机器 `kyber` 不识别 ioprio，`io.weight` 仅 BFQ 有效 |
| 2026-12-28 | 采纳 A1–A5 / B1–B7 / C1–C6 / D1–D5 全部建议 | 见上方“已确认的产品与策略决策”表；1.0 = M0–M3，1.1 = M4；License Apache-2.0 |
| 2026-12-28 | 目标与 B1 修正（A0 / B1 / B8）：CPU/内存充足前提下，读/写饱和均需治理，低速盘与高速盘均适用；默认限流读写双维度、`offender_metric = "total"`；M3 产出设备类别与负载预设 | 取代此前“默认只动态限流写维度”的 B1 旧决策；写路径仍因 dirty/writeback 特性作为重点观测方向 |
| 2026-12-28 | 设备解析归一化为整盘设备（分区 → 父整盘） | VM 实测 `io.max` 写分区号返回 ENODEV；M0 `collector::disk` 已修复并测试 |
| 2026-12-28 | 控制信号分层：`G`（全局 PSI）用于进入 Active；`P`（受保护 cgroup `io.pressure` 最大值，无受保护组回退 `G`）用于 Active/Releasing 的收紧/释放判断 | VM 实测 `io.max` 限流后，被限流任务自身 I/O 等待会抬高全局 PSI（4K 读延迟仍 2–7ms 时 full avg10 可达 56%）；不能让全局 PSI 在限流生效后驱动继续收紧 |
| 2026-12-28 | 项目更名：**保活卫士 / vitalguard-rs**（文件夹 `vitalguard-rs`），范围扩展为“多资源保活 + I/O QoS” | 云主机实测 `make -j2` 编译 Redis 导致 CPU 打满、MemAvailable 143→20 MiB、page cache 抖动、SSH 约 2 分钟失联；仅 I/O 上限无法保活 |
| 2026-12-28 | 新增**保活模式（Survival Guard）MVP**：`[survival]` 配置、`src/guard/survival.rs`、collector 扩展内存/CPU PSI 与 cgroup 资源；触发用 `MemAvailable` 余量/CPU PSI（不用会被自身限流抬高的全局 memory/IO PSI），保护关键 cgroup（`cpu.weight`、`memory.low`）并限制 offenders（`cpu.max`、动态 `memory.high`、可选 `io.max`）；write-ahead journal `/run/vitalguard-rs/survival-journal.json` + 释放/退出/启动恢复；释放后 rearm 冷却防振荡；无可限流对象不进入 | 测试云主机 实测：额外把测试服务加入 `protected_cgroups` 后，`make -j2` 期间 10/10 新建 SSH 探针成功（中位 2.36 s、最大 2.81 s；无保护对照失联约 2 分钟并触发 `sshd MaxStartups`）、受保护服务存活、guard 触发/释放与 cgroup 原值还原正常。示例配置默认保护 ssh/logind/dbus/journald，其他服务按需通过配置加入 |
| 2026-12-28 | 多语言支持：新增 `src/i18n.rs`、`locales/{en,zh-CN}.toml`、CLI `--lang` 与 `[general].language`；按 `--lang` > 配置 > `LC_ALL` > `LC_MESSAGES` > `LANG` > `en` 检测并加载语言包；CLI about/help、`status` 人类可读标签、`doctor` 标签/检查项名/配置提示本地化；缺失语言/键回退英文 | 用户要求按系统语言加载对应语言包；`--json` 字段名与日志保持英文稳定 |
| 2026-12-28 | 配置策略外置：代码中移除所有默认进程/受保护 cgroup 名单，改由 `config/*.toml` 提供；CLI 支持 `-c fileA fileB ...` 多文件合并（表递归、数组拼接 append、标量后者覆盖）；提供 `config/10-system.toml`、`20-desktop.toml`；`-c` 也支持目录（展开第一层 `*.toml`，非递归、按文件名升序、忽略非 toml、空目录报错），文件与目录可混合 | 用户要求“不要在代码中写默认进程”、支持多个配置文件并支持加载目录 |
| 2026-12-28 | 受保护 cgroup 自身超高占用时启用“保护性上限”：CPU >80%×总容量 ⇒ `cpu.max=50%×cores`；内存触发且 ≥50%×MemTotal ⇒ `memory.high≈40%×MemTotal`；I/O ≥100 MiB/s ⇒ `io.max`；仅对触发维度生效，保留 `cpu.weight`/`memory.low`，同样 journal 还原 | 避免被保活进程自身 bug 拖垮整机；参数在 `[survival] protected_*` 可调；单元测试覆盖 CPU+IO 高占用、内存高占用、正常受保护 cgroup 不加限三种场景 |
| 2026-12-28 | 发布 `v0.1.2`：systemd unit 改为 `-c /etc/vitalguard-rs` 加载整个配置目录；安装包自动创建该目录并放入 `10-system.toml`/`20-desktop.toml` 基础配置；无 `-c` 时 CLI 默认也会回退加载 `/etc/vitalguard-rs/*.toml` | 用户要求安装时创建配置目录并放好基础配置，同时新增配置文件无需修改 unit |
| 2026-12-28 | 安装/升级脚本调整为自动 `enable` 并 `start`/`restart`：服务已运行则 `systemctl restart`，否则 `systemctl start`；卸载仍停止并 disable | 用户要求安装时若已有服务自动重启、不存在则自动启动并加入开机自启；tag 发布需用户确认 |
| 2026-12-28 | 发布 `v0.1.1`：安装/升级包时自动 `systemctl enable vitalguard-rs.service`（Arch `.INSTALL`、deb `postinst`、rpm `%post`），卸载时停止并 disable；不会自动 start，仍需手动启动 | 用户要求安装后自动 enable；在 chroot/容器无运行中 systemd 时跳过，不阻塞打包/安装 |
| 2026-12-28 | 参数调优并发布 `v0.1.0`：默认 `survival.sample_ms` 500→1000（`config/10-system.toml` 显式设置），触发延迟约 1s→2s；同机非 root 实测空闲 CPU 约 1.6%→0.8% 单核、RSS 约 5 MiB | 依据性能评估在响应速度与开销间取平衡；需要更快响应可手动设回 500ms；发布包含 Arch/deb/二进制包 |
