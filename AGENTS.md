# AGENTS.md

本文件为 AI 编码代理与人类协作者提供项目约定。修改代码前请先阅读本文件与 `docs/` 下相关文档。

## 项目概览

- 名称：**保活卫士** / **vitalguard-rs**（不是 `io-guard`、`jingpandun`）
- 目标：**在 CPU/内存资源充足的前提下**，监控块设备读/写饱和（低速盘与高速盘均可能发生），在后台 I/O 导致 **UI 与 SSH 卡顿**时用 cgroup v2 `io.max` 按上限与优先级自动限流，保障被保护进程流畅；保护 UI 关键进程（合成器、面板、输入法等）与远程接入/恢复通道（`sshd`、`systemd-logind` 等）及用户配置的程序；最终指标是交互可服务性（帧调度、输入延迟、窗口响应、SSH 会话响应）。
- 语言：Rust（edition 2024）。当前已完成 **M0**（config、collector、classifier、`doctor`、`status --dry-run`、`daemon --dry-run`，只读无副作用）；M1（纯策略状态机）及后续按 `docs/roadmap.md` 推进。
- 文档语言：中文；代码标识符、命令、日志字段：英文。

## 命名约定（必须保持一致）

| 项目 | 名称 |
|---|---|
| 中文名 | 保活卫士 |
| 包名 / 二进制 | `vitalguard-rs` |
| systemd 服务 | `vitalguard-rs.service` |
| 配置文件 | `/etc/vitalguard-rs/config.toml` |
| 控制 socket | `/run/vitalguard-rs.sock` |
| 运行状态目录 | `/run/vitalguard-rs/` |
| 临时 scope 前缀 | `vitalguard-rs-throttle-<pid>-<rand>.scope` |

不要在代码或文档中回退为 `io-guard`、`jingpandun` 等旧名称。

## 源码目录（已重排）

```
src/
├── main.rs / lib.rs / daemon.rs
├── cli/{mod.rs, doctor.rs}
├── config/{mod.rs, survival.rs}
├── core/{mod.rs, error.rs, model.rs, classifier.rs, policy.rs}
├── collector/{mod.rs, psi.rs, procfs.rs, cgroup.rs, vmstat.rs, meminfo.rs, disk.rs}
└── guard/{mod.rs, survival.rs}
```

模块边界：`core` 为纯领域类型与逻辑（无 I/O）；`collector` 只读采集；`config` 配置加载校验；`guard::survival` 负责多资源保活的决策、cgroupfs 执行与 write-ahead journal；`cli`/`daemon` 为薄编排层。新增代码请放入对应目录，不要把功能重新堆回根目录。

## 文档地图

- `README.md`：面向普通用户的简化介绍、安装与快速使用
- `docs/overview.md`：项目详细介绍（背景、核心能力、已实现/规划、安全说明）
- `docs/install.md`：安装包内容、安装后文件清单、运行时文件、彻底卸载与清理
- `docs/performance.md`：常驻性能开销实测、评价与优化建议
- `docs/architecture.md`：模块划分、数据流、运行时模型
- `docs/design.md`：关键机制细节（PSI、cgroup v2、`io.max`、systemd 迁移、状态机）
- `docs/cli.md`：CLI、配置项、IPC 协议、systemd unit 示例
- `docs/development.md`：构建、测试、调试、sudo 集成测试注意事项
- `docs/roadmap.md`：里程碑、验收标准、待讨论的架构问题

如果实现与文档不一致：先确认是否有意变更设计；有意变更时同步更新文档，不要留下与代码矛盾的描述。

## 常用命令

```bash
cargo build
cargo test
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

cargo run -- --help
cargo run -- doctor            # 期望：规划中的环境自检命令
cargo run -- daemon --foreground --dry-run
```

尚未实现的功能不要通过删改测试来"通过"；未实现部分应明确返回错误或保持 `unimplemented!()` 并附带说明。

## 架构边界与不变量

实现时必须遵守（详见 `docs/architecture.md`、`docs/design.md`）：

1. **单二进制、分层清晰**：`collector`（只读采集）→ `classifier`（分类/保护判定）→ `policy`（纯状态机，输出期望自动目标）→ `reconciler`（合并手动/自动期望并 diff）→ `actuator` Backend（唯一有副作用的层）→ `daemon`（单控制线程编排）+ `ipc`/`cli`。
2. **`policy` 必须是纯逻辑**：不读文件、不写 cgroup、不调用 systemd，输入是采样快照，输出是决策指令，便于单元测试与模拟回放。
3. **`actuator` 是唯一写入点**：所有对 `/sys/fs/cgroup` 的写入（`cgroup.subtree_control`、`io.max`、`io.latency`、`cgroup.procs`）以及 systemd D-Bus 调用都集中在这里。
4. **保护优先 + 双作用**：不得因 I/O 争用对包含关键进程的叶子 cgroup（或其祖先）施加**动态**限流；`critical`/受保护类只允许被其优先级类显式配置的静态 `ceiling` 硬上限约束。混合 cgroup 只能通过 PID 级临时 scope 隔离非关键重负载进程。作用二（优先级抢占）必须满足：受害者严格按优先级从低到高选择；每个类（含高优先级）的 `ceiling` 硬上限始终生效，防止失控程序独占设备。
5. **安全回滚**：任何修改前先写 write-ahead journal（`/run/vitalguard-rs/journal.json`，保存原始值/快照）；退出、SIGINT/SIGTERM、panic 恢复路径、以及下次启动读取残留条目时都必须尽力还原。
6. **dry-run 零副作用**：`--dry-run` 模式只能读，不能写任何 cgroup、systemd 状态或全局 sysctl。
7. **默认不碰全局设置**：不改 I/O 调度器、不改 `vm.dirty_*`、不 kill 进程、不暂停（SIGSTOP）进程；实验性功能默认关闭并单独配置。
8. **调度器现实**：目标机器当前使用 `kyber`，`ionice`、`io.weight`、`io.prio.class`（BFQ/ioprio 相关）不能作为主要手段；核心手段是 `io.max`。优先级抢占由用户态闭环通过 `io.max` 实现；`io.latency`、BFQ `io.weight`/`io.prio.class` 仅作为 M4 可选增强并需先验证。
9. **平台限定**：仅支持 Linux + cgroup v2 + systemd；缺少条件时给出清晰诊断，不静默降级为危险操作。
10. **默认读写双维度动态限流**：`rbps`/`wbps`/`riops`/`wiops` 默认全部参与动态限流，单维度可按配置设为 `max` 关闭；`offender_metric` 默认 `"total"`（`read_bps + write_bps`）；默认不设静态 `ceiling`（配置可选），M3 标定后按设备类别/容量提供默认 profile（HDD / SATA SSD / NVMe）。
11. **设备速度无关**：拥塞判定使用 PSI 停顿比例（与设备吞吐无关）；`io.max` 上限是绝对速率，默认值仅作占位，必须按慢盘/快盘分别校准；不得假设瓶颈只存在于写方向。
12. **版本范围**：1.0 = M0–M3（配置+CLI、自动闭环、整组限流、实测标定）；1.1 = M4（PID 级隔离与内核机制评估）。不要把 M4 功能或 TUI/GUI 混入 1.0。
13. **禁止在代码中写死默认进程/受保护 cgroup 名单**：关键进程、受保护 cgroup、排除 cgroup 等策略必须放在 `config/*.toml` 配置文件中由 `-c fileA fileB ...` 加载；代码默认值为空列表。新增示例/默认策略请改 `config/` 下的文件，不要在 Rust 源码中定义 `BUILTIN_*` 进程常量。
14. **多配置文件加载（`-c`）**：`Config::expand_paths` 将 `-c` 路径展开为文件列表（目录→第一层 `*.toml`，非递归、按文件名升序、忽略非 toml；空目录报错；文件与目录可混合），`Config::load_files` 按顺序合并——表递归合并、数组按顺序拼接（append）、标量后者覆盖（last wins）；`-c` 后的所有路径都必须存在；修改合并语义需同步更新 `docs/cli.md`、`config/README.md` 与测试。
15. **多语言（i18n）约定**：所有用户可见文本（CLI `about`/help、`status`/`doctor` 人类可读标签与提示）必须通过 `src/i18n.rs` 的 `I18n::t(key)` 获取，键定义在 `locales/en.toml` 与 `locales/zh-CN.toml`；新增/修改键时两份语言包必须同步（单元测试校验键集合一致）。非注释源码字符串默认英文；注释/文档可保持中文。语言选择顺序：`--lang` > `[general].language` > `LC_ALL` > `LC_MESSAGES` > `LANG` > `en`；查找目录见 `locales/README.md`（打包时安装到 `/usr/share/vitalguard-rs/locales/`）。日志/动态诊断详情可保持英文，不强制翻译。
16. **保活模式（survival guard）不变量**：
    - 触发/释放以 `MemAvailable` 余量与 CPU PSI 为准，不得用会被自身 `memory.high`/`io.max` 限流抬高的全局 memory/io PSI 驱动 Active/释放；
    - `protected_cgroups` 中的 cgroup 只能被提高 `cpu.weight`/`memory.low`，绝不能被选为 offender 施加 `cpu.max`/`memory.high`/`io.max`；无 offender 时不得进入 Active；
    - 任何 cgroup 文件/`cgroup.subtree_control` 修改前必须先写 `/run/vitalguard-rs/survival-journal.json`（write-ahead）；释放、退出、启动恢复必须还原，禁用控制器遇 EBUSY 需重试并保留 journal 条目；
    - 释放后必须经过 `rearm_secs` 冷却才允许重入，防止振荡；
    - dry-run 不得写任何 cgroup 文件或 journal。

## 编码约定

- Rust edition 2024，`cargo fmt`、`cargo clippy -D warnings` 必须通过。
- 错误处理：库/内部边界用 `thiserror`，顶层/CLI 用 `anyhow`；守护进程路径禁止 `unwrap()`/`expect()`（启动期一次性断言除外）。
- 日志用 `tracing`（或项目最终选定的统一日志库），不要用 `println!` 输出守护进程运行日志。
- 解析 `/proc`、`/sys`、cgroup 文件要防御式编程：字段缺失、进程中途退出、数值溢出、短读都要处理，不能导致守护进程退出。
- 进程标识使用 `(pid, starttime)` 组合，避免 PID 复用引发误限流；系统调用/文件读写考虑 `EINTR` 重试。
- 配置：未知字段应告警或报错（明确选定一种），默认值集中定义并写进 `docs/cli.md`。
- 提交信息使用英文、祈使句（例：`policy: add hysteresis for release`）；一个提交只做一件事。
- 不提交密钥、个人路径、临时测试文件、`target/` 产物。

## 测试约定

- 默认 `cargo test` 必须**无需 root、无副作用**：覆盖 PSI/`io.max`/procfs 解析、分类保护逻辑、策略状态机模拟、配置解析、IPC 编解码。
- 需要 root 或会写入 cgroup / 迁移进程的集成测试用 `#[ignore]` 标记，并额外检查环境变量（如 `IO_GUARD_RS_PRIVILEGED_TESTS=1`）才执行。
- 特权测试流程见 `docs/development.md`：使用临时目录与临时 cgroup/scope，结束后清理并验证限制已还原；禁止针对生产数据或不可恢复环境。
- 测试里不要打电话给真实 systemd 管理器；`actuator/systemd` 应对 D-Bus 客户端抽象成 trait，使用 mock 单元测试。
- 修改策略默认阈值必须同步改测试与 `docs/cli.md`。

## 协作注意

- 不要删除或覆盖与当前任务无关的已有改动；工作区可能处于未提交状态。
- 写文件前确认路径在仓库内（`/path/to/vitalguard-rs/`），不要写入仓库外的系统路径（除非用户明确要求做集成测试）。
- 用户明确要求"不要有任何写入"或处于只读/计划模式时，不创建、不修改任何文件。
- 架构性改动（模块划分、IPC 协议、配置字段、执行后端）先更新 `docs/architecture.md` / `docs/design.md` 或在 `docs/roadmap.md` 记录待讨论问题。
