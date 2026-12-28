# 项目介绍

`vitalguard-rs` 是一个面向 Linux 的多资源保活与块设备 I/O 治理工具，以命令行程序 `vitalguard-rs` 和 systemd 服务 `vitalguard-rs.service` 的形式提供。它常驻后台，根据系统压力自动保护关键服务、限制重负载任务，并在压力解除后还原所有改动。

## 1. 背景与目标

很多卡顿和失联并不是因为 CPU 或内存绝对不足，而是后台任务把磁盘读写能力占满，或者在小内存机器上同时占用大量 CPU 与内存：

- 编译、解压、备份、校验、`updatedb`、容器镜像扫描等任务产生持续读写，桌面合成器、面板、输入法等前台程序的读写请求被排队，表现为掉帧、输入延迟、窗口无响应；
- 远程连接（`sshd`、登录链路、shell 及所加载的程序与日志）同样依赖磁盘读写，磁盘被占满时会出现回显迟滞、命令无响应，严重时 `MaxStartups` 触发导致无法重新登录；
- 在 CPU 核数少、内存余量低的服务器上，编译等任务会同时耗尽内存余量并造成 page cache 抖动，即使 I/O 未真正打满也会让 SSH 失联；
- `ionice`、`nice` 在 `kyber`、`none` 等调度器下作用有限，无法可靠保障交互体验。

项目追求的不是“磁盘利用率好看”，而是**交互可服务性**：桌面窗口、输入与远程登录/恢复通道始终保持可用。实现上以 cgroup v2 为核心，不依赖特定 I/O 调度器，也不修改全局 sysctl、不杀进程、不暂停进程。

## 2. 核心能力

### 2.1 多资源保活（已实现 MVP）

主要依据内存余量与 CPU 压力进入保活状态（磁盘 I/O 作为触发后的限制维度，不使用会被自身限流放大的全局 I/O PSI 作为触发信号）：

- **触发信号**：主要使用 `MemAvailable` 余量与 CPU PSI（`some avg10`），不使用会被自身限流放大的全局 memory/IO PSI；连续多次满足压力且存在可限流对象才进入 Active。退出采用双阈值迟滞、漏桶 calm 确认与分级释放，避免在阈值附近反复触发/释放。
- **保护关键 cgroup**：对配置的 `protected_cgroups` 提高 `cpu.weight` 与 `memory.low`，让 SSH、登录、桌面合成器等关键服务获得更多调度机会。
- **限制重负载 cgroup**：对非受保护、非排除的叶子 cgroup 按资源占用评分，取前 `max_offenders` 个，施加 `cpu.max`、动态计算的 `memory.high`，可选 `memory.max`，以及可选的 `io.max`。
- **保护性上限**：受保护 cgroup 自身若出现超高占用（CPU、内存或 I/O 达到阈值），也会按触发维度启用硬上限，避免被保活对象自身的异常拖垮整机。
- **自动释放与防抖**：压力信号连续消失一定次数并超过冷却时间后释放全部限制；释放后进入 rearm 冷却期，避免频繁进出。
- **原子记录与恢复**：所有 cgroup 原值与修改先写入 `/run/vitalguard-rs/survival-journal.json`（write-ahead），释放、正常退出、异常退出后的下次启动恢复都会还原原值。
- **用户通知**：进入限制/解除限制时可通过桌面通知提醒桌面用户（`notify-send`，以目标用户身份运行）；是否通知由每个用户自己的 `~/.config/vitalguard-rs/setting.json` 决定，不放在系统 TOML 配置中。

### 2.2 只读观察与诊断（已实现）

- `doctor`：检查配置加载情况、cgroup v2、PSI、root 权限、`io` 控制器、systemd、设备与调度器等环境前提，并给出修复提示。
- `status` / `status --dry-run`：采集并展示 PSI、内存余量、回写指标、块设备、受保护 cgroup，以及按读写速率排序的 cgroup/进程，支持人类可读与 JSON 输出。
- `daemon --dry-run`：只读运行守护循环，观察保活决策而不写任何 cgroup。
- 采集器采用快慢分层：空闲时每 250ms 仅读取 PSI、`/proc/meminfo` 等全局压力信号，每 5s 才做一次全量扫描；压力出现时立即执行全量扫描。全量扫描读取 `/proc/<pid>/{stat,io,cgroup}` 并缓存 `exe`/`cmdline`/`uid` 等静态元数据，同时读取 `/sys/fs/cgroup` 与块设备信息（设备解析结果缓存 30s）；进程读取中途退出会被跳过，长时间休眠后会重置速率基线。

### 2.3 配置与分类（已实现）

- 代码中**不内置任何默认保护进程或受保护 cgroup 名单**，全部由 `config/*.toml` 提供；
- `-c/--config` 支持多个文件或目录，按顺序合并：表递归合并、数组按顺序拼接（append）、标量由后加载的文件覆盖（last wins）；目录展开第一层 `*.toml`（非递归、按文件名升序、忽略非 TOML 文件、空目录报错）；
- 随仓库提供 `config/10-system.toml`（系统与 SSH 会话链路关键进程、默认保护 cgroup）与 `config/20-desktop.toml`（桌面合成器/面板/输入法关键进程），可按需拆分、追加或通过目录整体加载；
- 分类器按关键进程名单、进程祖先/名称匹配、cgroup 前缀、UID 与 `[[priority.rules]]` 规则判定关键进程、限流组、PID 隔离与跳过对象，并分配优先级类别；cgroup 的有效类别取组内最高优先级。

### 2.4 多语言（已实现）

- 语言包为 `locales/<lang>.toml`，当前提供 `en` 与 `zh-CN`；
- 语言选择顺序：`--lang` > 配置 `[general].language` > `LC_ALL` > `LC_MESSAGES` > `LANG` > `en`；POSIX locale（如 `zh_CN.UTF-8`）会归一化为语言包代码（`zh-CN`）；
- 查找目录：`$VITALGUARD_LOCALE_DIR`、`/usr/share/vitalguard-rs/locales`、可执行文件前缀下的 `share/vitalguard-rs/locales`、当前目录 `locales/`、仓库 `locales/`；
- 语言缺失时按基础语言 / `zh-CN`（中文系）/ `en` 回退；单个键缺失时回退英文，再回退键名。CLI 帮助、`status` 人类可读标签、`doctor` 标签与配置提示均已本地化，`--json` 字段名与日志保持英文稳定。

### 2.5 规划中的能力

以下能力尚未完成，按 [roadmap.md](roadmap.md) 推进：

- 完整的 I/O QoS 自动执行器与优先级抢占状态机（`critical > interactive > normal > bulk`，按优先级从低到高收紧）；
- 守护进程 IPC 与 `top`、`protect`、`limit`、`pause`、`resume`、`reload` 等控制命令；
- 关键进程与重负载进程混在同一 cgroup 时，通过 systemd 临时 scope 做 PID 级隔离；
- 设备类别与负载预设（HDD / SATA SSD / NVMe）、`io.latency` / BFQ 等可选增强。

## 3. 运行方式与安全

- 仅支持 Linux + systemd + cgroup v2；缺少前提时 `doctor` 会明确报告，不会静默降级为危险操作。
- 守护进程以 root 运行，因为需要写 cgroup 控制文件；只读的 `doctor`、`status` 可以在非 root 下运行（可见范围受权限限制）。
- `--dry-run` 严格只读：不写 cgroup、不调用 systemd、不修改任何系统设置。
- 真实保活默认开启（`[survival] enabled = true`），所有写入先记录再执行；正常退出与崩溃恢复都会尽力还原。
- 不修改 I/O 调度器、不改 `vm.dirty_*`、不 kill 或暂停进程；保护名单完全由用户配置决定。
- 项目使用 Apache-2.0 许可，Rust 2024 edition 编写。

## 4. 相关文档

- [architecture.md](architecture.md)：模块划分、数据流与运行时模型
- [design.md](design.md)：PSI、cgroup v2、保活状态机、执行层与安全回滚的详细设计
- [cli.md](cli.md)：命令、配置项、语言包与 systemd unit
- [install.md](install.md)：安装包内容、安装后创建的文件、卸载与彻底清理
- [performance.md](performance.md)：常驻性能开销实测、评价与优化建议
- [development.md](development.md)：构建、测试、打包与排障
- [roadmap.md](roadmap.md)：里程碑与后续计划
