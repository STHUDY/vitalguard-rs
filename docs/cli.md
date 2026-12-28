# CLI、配置与 IPC

> 状态：设计稿。字段名与默认值在实现时定稿；本文档与代码保持同步。

## 1. 命令总览

```
vitalguard-rs <COMMAND> [OPTIONS]

Commands:
  daemon      运行守护进程（通常由 systemd 启动）
  status      查看当前 I/O 压力、策略状态与已施加的限制
  top         实时/单次查看进程与 cgroup I/O 排行
  doctor      环境自检：cgroup v2、io 控制器、PSI、权限、systemd D-Bus
  protect     临时保护指定进程/进程名（仅内存生效）
  unprotect   取消临时保护
  limit       手动对进程/cgroup 限流
  unlimit     取消手动限流
  pause       暂停自动策略（保持已有自动限制）
  resume      恢复自动策略
  reload      通知 daemon 重新加载配置
  version     打印版本
  help        帮助
```

全局选项：

- `-c, --config <PATH>...`：配置文件或**目录**路径，可一次传多个（`-c config/10-system.toml config/20-desktop.toml`、`-c config`、`-c config extra.toml`）或重复 `-c`；目录展开为其中第一层 `*.toml`（非递归、按文件名升序，忽略其他文件；无 `.toml` 报错）；全部按顺序合并（表递归合并、数组拼接 append、标量后者覆盖）。未传 `-c` 时优先加载 `/etc/vitalguard-rs/config.toml`（若存在）；否则若 `/etc/vitalguard-rs/` 目录存在则加载其中全部 `*.toml`（适合随包安装的多份基础配置，新增文件也会自动加载）；目录不存在或为空时使用内置标量默认值且**保护名单为空**（代码中不内置任何进程名单）。
- `--lang <LANG>`：用户界面语言（`auto` | `en` | `zh-CN`；`auto` 时按系统环境检测）
- `--socket <PATH>`（覆盖 socket 路径，规划中）
- `--json`（机器可读输出，适用于 `status`/`doctor`；字段名保持稳定英文）

### 1.1 多语言（语言包）

用户界面文本（CLI `--help`/about、`status` 人类可读输出、`doctor` 的标签/检查项名/配置提示）根据语言包本地化；语言包位于 `locales/<lang>.toml`（当前提供 `en.toml`、`zh-CN.toml`）：

- 选择顺序：`--lang` > 配置 `[general].language` > 环境变量 `LC_ALL` > `LC_MESSAGES` > `LANG` > `en`；
- 环境变量按 POSIX 格式解析（如 `zh_CN.UTF-8` → `zh-CN`，`zh_TW.UTF-8` → `zh-TW`）；
- 语言包查找目录：`$VITALGUARD_LOCALE_DIR`、`/usr/share/vitalguard-rs/locales`、可执行文件前缀 `share/vitalguard-rs/locales`、当前目录 `locales/`、仓库 `locales/`；
- 请求的语言缺失时依次回退基础语言 / `zh-CN`（对 zh 系）/ `en`；缺失的键回退英文，再回退键名；
- `--json` 输出中的枚举/字段名不翻译，`doctor` 的 `name` 保持稳定英文键名；
- 动态诊断详情/守护进程日志暂保持英文（技术日志），界面标签已本地化。

### 1.1 `daemon`

```
vitalguard-rs [-c <PATH>...] daemon [--foreground] [--dry-run] [--once] [--log-level <LEVEL>]
```

- `--foreground`：前台运行并输出日志到 stderr（systemd 下使用）。不带该参数时可后台化（double-fork 或提示使用 systemd，MVP 可要求始终配合 `--foreground`）。
- `--dry-run`：完整运行采集 → 分类 → 策略，仅记录"将执行"的动作，不写 cgroup、不调 systemd、不写状态文件。普通用户可运行（采集 `/proc/<pid>/io` 自己/其他用户的进程可能受 ptrace 限制，读取失败即跳过）。
- 启动自检失败（真实模式缺 root、无 cgroup2、无 PSI、无 `io` 控制器）时退出并打印修复提示。
- 信号：`SIGTERM`/`SIGINT` 优雅退出并还原（已实现）；`SIGHUP` 配置重载与 `SIGUSR1` 诊断转储规划中，当前未注册，因此 systemd unit 暂不配置 `ExecReload`。

### 1.2 `status`

```
vitalguard-rs [-c <PATH>...] status [--json] [--dry-run]
```

示例输出（示意）：

```
State:        Active (since 12:01:05, 23s)
I/O PSI:      some avg10=18.42% avg60=12.10%  full avg10=3.15%
Devices:      253:0 (nvme1n1, /)
Throttled:
  /system.slice/backup.service        read=22.1MiB/s write=10.0MiB/s  cap: rbps=40MiB/s wbps=20MiB/s riops=4000 wiops=2000  [auto]
  /user.slice/.../app-org.kde.konsole@ab12.scope
      pid 4321 (rustc) isolated in vitalguard-rs-throttle-4321-7f3a.scope  [auto, tightened x1]
Protected cgroups: 3 (kwin_wayland, plasmashell, fcitx5)
```

JSON 输出对应一个稳定的 `StatusReport` 结构（含 `state`、`psi`、`devices`、`limits[]`、`protected[]`、`paused`、`dry_run`、`config_path`、`last_error` 等），实现时写入本节。

### 1.3 `top`

```
vitalguard-rs top [--interval 1] [--once] [--sort read|write|total] [--json]
```

- 数据来源：daemon 维护的最近若干快照（或独立只读采集模式）；`top` 仅展示，不修改任何状态。
- 列为：PID、comm、cgroup（缩略）、read B/s、write B/s、IOPS（启用 io.stat 时）、分类标记（critical / group / isolate / skip）、是否受限。

### 1.4 `doctor`

输出各项检查及修复提示，任一项失败时退出码非 0（便于脚本探测）：

- `/sys/fs/cgroup` 是否为 cgroup2fs；
- `/proc/pressure/io` 是否可读；
- 根 `cgroup.controllers` 是否包含 `io`；当前进程是否有 root 权限；
- `/proc/self/mountinfo` 根文件系统设备号解析；
- systemd manager D-Bus 是否可达；user manager bus（`/run/user/<uid>/bus`）是否可达；
- I/O 调度器（信息展示，不作为错误）；
- 配置文件是否存在/可解析；
- journal 文件（`/run/vitalguard-rs/survival-journal.json`）或其损坏备份（`survival-journal.json.corrupt`）是否存在上次残留的未恢复限制。

### 1.5 手动控制命令

| 命令 | 说明 |
|---|---|
| `protect <PID\|COMM>` | 添加到临时保护集合（仅内存，daemon 退出失效）；COMM 支持精确名/glob，可加 `--all` 匹配全部同名进程 |
| `unprotect <PID\|COMM>` | 移除临时保护；不解除配置中的固定保护 |
| `limit <PID\|CGROUP> --read 20MiB/s --write 10MiB/s --iops 1000` | 手动限流；可只指定部分维度；`--read-iops/--write-iops` 细粒度可选；标记来源 `manual`，不参与自动放宽 |
| `unlimit <PID\|CGROUP>` | 取消手动限流，恢复应用手动限制前的值 |
| `pause [--release]` | 暂停自动策略（默认保留已有自动限制；`--release` 立即释放自动限制） |
| `resume` | 恢复自动策略，重置连续采样计数 |
| `reload` | daemon 重新读取配置：保护名单、阈值可热更新；已有快照继续沿用 |

人工速率单位：`KiB/s`、`MiB/s`、`GiB/s`、`B/s`；IOPS 为整数（`1000`、`1.5k` 可选支持）。未指定维度写 `max`。

### 1.6 退出码

| 码 | 含义 |
|---|---|
| 0 | 成功 |
| 1 | 运行时错误（IPC 调用失败、策略执行失败等） |
| 2 | 参数或配置错误 |
| 3 | daemon 未运行 / socket 不可用 / 权限不足 |
| 4 | 环境不支持（非 cgroup v2、缺 PSI、非 root 等） |

## 2. 配置文件

### 2.1 多配置文件加载（`-c fileA fileB ...`）

- 仓库 `config/` 目录随附可组合的示例配置：`10-system.toml`（系统/SSH 关键进程与默认保护 cgroup）、`20-desktop.toml`（桌面 UI 关键进程）。
- 合并规则：**表递归合并**（`[survival]`、`[priority.classes.*]` 可分散多个文件）；**数组按顺序拼接（append）**（`critical_processes`、`protected_cgroups`、`exclude_cgroups`、`[[priority.rules]]` 等可分散多个文件）；**标量后者覆盖前者（last wins）**。数组只会追加，不能在后续文件删除前面文件的条目。
- `-c` 指定的路径可为文件或目录：目录展开为其中 `*.toml`（非递归、按文件名升序；空目录报错）；路径不存在报错；文件与目录可混合/重复传入；合并后再反序列化（未知字段报错）并整体校验。
- 未传 `-c` 时：若 `/etc/vitalguard-rs/config.toml` 存在则读取它；否则若 `/etc/vitalguard-rs/` 目录存在则加载其中全部 `*.toml`（按文件名升序合并，随包安装的 `10-system.toml`/`20-desktop.toml` 即通过此方式自动生效，新增 `*.toml` 无须改启动参数）；目录不存在或为空时使用内置标量默认值，**关键进程与受保护 cgroup 名单为空**——代码中不写死任何默认进程。

```bash
# 加载整个配置目录（自动展开 *.toml 并按文件名排序合并）
vitalguard-rs -c config status --dry-run

# 按需组合多个配置文件运行
vitalguard-rs -c config/10-system.toml config/20-desktop.toml status --dry-run
sudo vitalguard-rs -c config/10-system.toml config/20-desktop.toml daemon --foreground
```

### 2.2 完整配置示例（合并后的单文件视角）

未知字段会报错（防止拼写错误静默生效）；所有字段提供默认值注释。完整示例：

```toml
[general]
log_level = "info"                 # error | warn | info | debug | trace
language = "auto"                  # auto（按 LC_ALL/LC_MESSAGES/LANG 检测）| en | zh-CN
socket = "/run/vitalguard-rs.sock"
state_dir = "/run/vitalguard-rs"      # 存放 survival-journal.json（以及规划中的 daemon.lock）
gui_config_path = "/etc/vitalguard-rs/50-gui.toml"  # GUI 保存进程策略/保活参数时由 daemon 写入的专用配置
dry_run = false

[monitor]
interval_ms = 1000                 # 采样周期，范围 250..=5000
devices = ["auto"]                 # "auto"（根挂载点设备）或显式 ["253:0", ...]
# 也可显式写挂载点（实现时二选一，见 design.md 2.4）：mounts = ["/", "/home"]
collect_io_stat = true             # 启用 io 控制器后读取 io.stat 作为交叉校验

[protection]
# 关键进程名单（无代码内置默认，必须由配置文件提供）；支持精确 comm 或简单 glob（如 "kwin_*"）
# 多文件时会按 -c 顺序拼接；示例见 config/10-system.toml、config/20-desktop.toml
critical_processes = []
# 显式保护的 cgroup 路径（及其后代/祖先不整体限流）
protected_cgroups = []

[priority]
# 有序优先级类：rank 越小优先级越高；内置默认四类 critical/interactive/normal/bulk
default_class = "normal"           # 未命中任何规则的进程所属类
protect_class = "critical"         # 手动 protect 的进程归入的类

[priority.classes.critical]
rank = 0
# ceiling_* 为该类硬上限（含“极限抢占”上限）：任何时刻不得超过；省略 = 无静态上限。
# 首发版默认不设 ceiling；以下为可选示例，M3 标定后以设备容量 profile 提供建议值
# ceiling_write_bps = 419430400    # 400 MiB/s（示例）
# ceiling_write_iops = 30000
# ceiling_read_bps = 524288000
# floor_* 可选：被动态收紧时的下限（critical 不参与争用性收紧，floor 仅作校验参考），省略则继承 [limits]
# 可按设备覆盖： [priority.classes.critical.devices."253:0"] ceiling_write_bps = ...

[priority.classes.interactive]
rank = 1
# ceiling_* 同样默认不设；示例：ceiling_write_bps = 209715200（200 MiB/s）
# ceiling_write_iops = 15000

[priority.classes.normal]
rank = 2

[priority.classes.bulk]
rank = 3
# bulk 可由动态策略收紧到 [limits] 的 floor

# 规则匹配条件：comm（进程名 glob）、exe（可执行文件路径）、cgroup_prefix、uid；
# 同一条规则内多个条件为 AND；规则按声明顺序先命中先得；
# 更具体的手动覆盖优先级：手动 PID > cgroup 规则 > exe 规则 > comm 规则
[[priority.rules]]
class = "bulk"
comm = ["cargo", "rustc", "cc1", "cc1plus", "ld", "tar", "zstd", "xz", "rsync", "updatedb*"]

[[priority.rules]]
class = "interactive"
comm = ["firefox", "chromium", "code", "bash", "zsh", "fish", "tmux", "screen"]

[[priority.rules]]
class = "bulk"
exe = ["/usr/bin/rsync", "/usr/bin/restic"]

[[priority.rules]]
class = "bulk"
cgroup_prefix = "/system.slice/backup.service"

[policy]
# 控制信号：G = 全局 /proc/pressure/io some.avg10（进入 Active）；
# P = 受保护 cgroup io.pressure some.avg10 的最大值（Active/Releasing 的收紧/释放；无受保护组回退 G）
psi_high = 15.0                    # 进入阈值（G）；Active 中 P 的收紧/重入阈值（%）
psi_low = 5.0                      # P 的退出/释放阈值（%）
psi_full_high = 10.0               # full avg10 辅助收紧阈值（%）
enter_samples = 2                  # 连续 N 次 high 才进入 Active
release_samples = 5                # 连续 N 次 low 才进入 Releasing
tighten_after_samples = 3          # Active 中连续 N 次仍 high 则收紧
tighten_factor = 0.5               # 收紧乘数，范围 (0, 1)
max_tighten_steps = 3
cooldown_secs = 10                 # Releasing 冷却时间
min_active_secs = 3                # 进入 Active 后至少保持的时间
max_throttled = 4                  # 同时限流的对象上限
offender_metric = "total"          # "total"（默认，read_bps + write_bps）| "read" | "write"
offender_min_bps = 2097152         # 重负载对象最小速率（按 offender_metric，2 MiB/s）

[limits]
# 默认同时动态限流读、写维度（低速盘/高速盘的读或写饱和均可治理）；
# 所有受管设备共用，单位：字节/秒 或 IOPS；单维度不需要限流时注释掉或按实现设为 max
read_bps = 41943040                # 40 MiB/s
read_iops = 4000
floor_read_bps = 8388608           # 8 MiB/s
floor_read_iops = 500
write_bps = 20971520               # 20 MiB/s
write_iops = 2000
floor_write_bps = 4194304          # 4 MiB/s
floor_write_iops = 300
# 可选按设备覆盖（示例）：
# [limits.devices."253:0"]
# write_bps = 10485760
# 说明：以上数值为 M3 实测标定前的经验占位；M3 在 HDD / SATA SSD / NVMe 上标定后提供设备类别预设

[survival]
# 多资源保活守护（真实模式下启用；--dry-run 只输出决策不写 cgroup）
enabled = true
sample_ms = 1000                   # 全量采集周期（Active 期复核间隔）；空闲时每 250ms 仅探测 PSI/meminfo，每 5s 全量扫描一次
mem_available_min_ratio = 0.10     # MemAvailable 余量低于 10%×MemTotal 触发（主信号）
mem_available_min_bytes = 134217728 # 或低于 128 MiB
mem_pressure_high = 10.0           # 仅 /proc/meminfo 不可用时的内存 PSI fallback（%）
cpu_pressure_high = 40.0           # CPU PSI some avg10 触发阈值（%）
io_pressure_high = 30.0            # 保留字段（保活模式不使用全局 I/O PSI，避免自身限流虚高）
trigger_samples = 2
release_samples = 8                # 连续 calm 样本数（分级释放也按此值的 1/4 推进）
cooldown_secs = 5
rearm_secs = 10                    # 释放后至少 10s 才允许重新进入
release_mem_margin_ratio = 0.015   # 释放迟滞：MemAvailable 需达到 触发阈值 + 1.5%×MemTotal 才算 calm
release_pressure_ratio = 0.75      # PSI 释放阈值 = 触发阈值 × 0.75（低于该值才算 calm）
enable_aggregate_budget = true     # 对 systemd app.slice 施加聚合 memory.high/swap.max 预算（覆盖全部桌面应用）
aggregate_swap_cap_ratio = 0.15    # 聚合 swap.max = max(256MiB, MemTotal×0.15)，不超过总 swap
protected_cgroups = [
  "/system.slice/ssh.service",
  "/system.slice/systemd-logind.service",
  "/system.slice/dbus.service",
  "/system.slice/systemd-journald.service",
  # 可按需追加本机需要保护的其它 cgroup，例如：
  # "/system.slice/example.service",
]
exclude_cgroups = ["/init.scope"]
reserve_cpus = 1.0                 # 为非 offender 保留的 CPU 核数（下限 0.5×cores）
dynamic_max_offenders = true       # 动态限制对象数（不设数量上限）：保活开始先限制 1 个最重非保护进程，压力持续时每 5 秒增加 1 个（保留已选成员），候选耗尽后稳定；严重压力（内存 PSI≥50%/CPU PSI≥80%/IO PSI≥60% 或可用内存低于触发阈值一半）时立即加入全部合格候选；false 时固定取前 max_offenders 个
max_offenders = 3                  # 固定模式下的数量上限；动态模式下作为上限下限（实际数量自动计算）
offender_min_memory_bytes = 16777216
memory_trigger_ratio = 0.05        # 仅内存触发时 offender 需占至少 5% MemTotal（大内存主机避免门槛过高）
offender_min_cpu_pct = 25.0
offender_min_io_bps = 10485760     # 10 MiB/s
offender_memory_ratio = 0.35       # 单个 offender memory.high 增长上限参考值（≤ 35%×MemTotal，且绝不低于当前用量；不会强制回收现有内存）
offender_memory_min_bytes = 67108864
critical_memory_low_bytes = 16777216
critical_cpu_weight = 10000
# 受保护 cgroup 自身超高占用时的硬上限（仅对触发维度生效，保护值仍保留）：
protected_high_cpu_ratio = 0.80    # CPU% > 80%×cores×100% 视为超高占用
protected_cap_cpu_ratio = 0.50     # 上限 = 50%×cores（2 核 ⇒ 1 核）
protected_high_memory_ratio = 0.50 # 内存压力下 memory.current ≥ 50%×MemTotal 视为超高
protected_memory_cap_ratio = 0.40  # memory.high 上限 ≈ 40%×MemTotal（不低于 memory.low）
protected_high_io_bps = 104857600  # 读写合计 ≥ 100 MiB/s 视为超高 I/O
offender_io_read_bps = 52428800    # 50 MiB/s
offender_io_write_bps = 20971520   # 20 MiB/s
offender_io_read_iops = 2000
offender_io_write_iops = 1000
apply_io_limits = true
enable_memory_max = false          # true 时设置 memory.max = memory.high × 1.5（可能 OOM-kill offender）
memory_max_ratio = 1.5

[isolation]
mode = "auto"                      # "group" | "process" | "auto"（M4 生效）
# auto: 纯后台 cgroup 整组限流；混合 cgroup 中的非关键重负载 PID 用临时 scope 隔离
return_on_release = false          # 释放时是否尝试迁回原 unit（待验证后决定默认值）

[systemd]
enabled = true                     # false 时禁用临时 scope 隔离（整组限流仍可用）
scope_prefix = "vitalguard-rs-throttle-"

[experimental]
io_latency_enabled = false         # 对受保护 cgroup 设 io.latency 目标（默认关闭）
io_latency_target_ms = 25
dirty_tuning_enabled = false       # 修改 vm.dirty_*（默认关闭，风险自负）
dirty_background_bytes = 67108864  # 64 MiB
dirty_bytes = 268435456            # 256 MiB
```

校验规则（启动/重载时检查，失败退出码 2）：
- `interval_ms ∈ [250, 5000]`；`release_mem_margin_ratio ∈ [0, 0.25]`；`release_pressure_ratio ∈ [0, 1]`；`psi_low < psi_high`；`enter_samples/release_samples/tighten_after_samples ≥ 1`；`tighten_factor ∈ (0, 1)`；`cooldown_secs ≥ 0`；`max_throttled ≥ 1`。
- 每个 `floor_* ≤ 对应初始上限`（仅对已设置的维度校验；某维度未设置或设为 `max` 表示该维度不动态限流）。
- `devices` 非空；每项为 `"auto"` 或 `"MAJ:MIN"`（数字）。
- `critical_processes` 模式非空字符串；名单为空时合法（但没有关键进程保护，建议至少提供 `config/10-system.toml`）。
- 优先级类：`rank` 为唯一非负整数；`default_class` 与 `protect_class` 必须引用已定义的类（含内置类）；规则中的 `class` 必须存在且每条规则至少有一个匹配条件；`comm`/`exe`/`cgroup_prefix` 非空；`exe` 必须为绝对路径。
- 通知不属于进程/保活策略配置，不放在 TOML 中；见 2.3 用户通知配置 `setting.json`。
- 类上限/下限：各维度 `floor ≤ 该类有效初始上限/ceiling`（当两者均设置时）；`ceiling_*` 若设置必须 > 0；`floor_*` 非负；`ceiling` 未设置表示该类无静态上限。

> `Normal` 状态下若类的 `ceiling` 生效，`status` 会以 `static` 标记展示；`status` 输出中的受限对象列表新增 `class` 与 `reason`（`ceiling` / `preempt`）列。

### 2.3 用户通知配置 `setting.json`

桌面通知由每个用户自己的配置文件控制，路径：

```text
~/.config/vitalguard-rs/setting.json
```

示例（仓库中提供 `config/setting.json.example`）：

```json
{
  "notify": {
    "enabled": true,
    "desktop": true,
    "on_engage": true,
    "on_release": true
  }
}
```

- `notify.enabled`：是否允许通知；缺少该字段时，只要 `setting.json` 存在且可解析，默认为 `true`。
- `notify.desktop`：是否使用 `notify-send` 发送桌面通知。
- `notify.on_engage`：保活模式进入 Active 并施加限制时通知。
- `notify.on_release`：压力解除并还原限制时通知。
- **文件不存在或 JSON 非法时，对该用户不发送通知**（非法文件会记录 warning 日志）。
- daemon 以 root 运行，但只从每个活跃桌面用户的 `setting.json` 读取上述布尔开关，不执行其中的任何命令。
- 通知发送方式：`runuser -u <user> -- env DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/<uid>/bus XDG_RUNTIME_DIR=/run/user/<uid> notify-send ...`；未安装 `notify-send`/libnotify 或发送失败时只记录调试日志，不影响保活功能。
- daemon 自动扫描 `/run/user/<uid>/bus` 找到当前有桌面会话的用户；无桌面会话时不会发送通知。

## 3. IPC 协议

- 传输：Unix domain stream socket `/run/vitalguard-rs.sock`；daemon 启动时创建，退出时删除（若已存在且无监听则先清理陈旧 socket；若已有存活 daemon 则拒绝覆盖）。
- 当前已实现 GUI/IPC 查询与配置：`{"cmd":"status"}`、`{"cmd":"history","limit":5000}`、`{"cmd":"processes"}`、`{"cmd":"ping"}`、`{"cmd":"list_config_files"}`、`{"cmd":"read_config_file","path":"..."}`、`{"cmd":"list_process_rules"}`（返回每个可编辑配置文件的 `path`、`critical_processes` 与 `throttle_processes`）；控制写入仅 root 可调用：`{"cmd":"set_protection_settings", ...}`（`processes`、`throttle_processes`、`survival` 三个字段均可选，仅更新提供的部分；`processes` 写入 `[protection].critical_processes`，`throttle_processes` 写入 `[[priority.rules]] class = "bulk"`，`survival` 覆盖 `[survival]` 参数）、逐个配置文件写入进程规则 `{"cmd":"set_process_rules","path":"...","critical_processes":[...],"throttle_processes":[...]}`（使用 `toml_edit` 仅重写该文件的 `[protection].critical_processes` 与 `class = "bulk"` 规则，保留其他配置段、注释与其他优先级规则；目标必须已被守护进程加载，校验失败回滚）、旧命令 `{"cmd":"set_protected_processes","processes":[...]}`，以及任意配置文件写入 `{"cmd":"write_config_file","path":"...","content":"..."}`；响应为 `{"ok":true,"protocol_version":1,"data":...}` 或 `{"ok":false,"protocol_version":1,"error":"..."}`。
- `processes` 返回当前运行进程列表（pid/comm/exe/uid/cgroup/分类/优先级类）。
- 保护配置与文件写入命令只允许 root 调用（通过 `SO_PEERCRED` 校验 UID == 0）。`vitalguard-rs-gui` 点击保存时通过 `pkexec` 弹出管理员认证，再以 root 身份调用守护进程 IPC；daemon 校验并原子写入 `general.gui_config_path`（默认 `/etc/vitalguard-rs/50-gui.toml` 的 `[protection]`、`[priority.rules]` 与 `[survival]` 覆盖项），然后热加载合并配置。GUI 不直接写 `/etc`，普通用户无法绕过密码直接调用控制命令。
- `list_config_files` / `read_config_file` 只允许配置目录（`-c` 输入所在目录与 GUI 配置目录）下的直接 `.toml` 子文件，拒绝相对路径、目录穿越、符号链接与非 `.toml` 文件，读取上限 256 KiB。`write_config_file` 经 root 认证后原子写入，随后校验合并后的完整配置；若 TOML 语法或参数校验失败，自动回滚到修改前内容并返回错误。`vitalguard-rs-gui` 的“配置文件”页即通过这些 IPC 实现任意配置文件的查看、新建与修改，且保留已有注释以外的内容由用户自行控制。
- 下文的控制命令（`protect`/`limit`/`pause`/`reload` 等）仍属规划中，启用时会使用受限权限（`0600`/`0660` + 权限组）并与只读查询隔离。
- 编码：**JSON Lines**，客户端每行一个请求对象，服务端每行一个响应对象，UTF-8。
- 并发：每连接一个线程，请求串行处理；慢客户端不影响主循环。

请求：

```json
{"id": 1, "cmd": "status"}
{"id": 2, "cmd": "top", "interval_ms": 1000, "once": true}
{"id": 3, "cmd": "protect", "target": {"pid": 4242}}
{"id": 4, "cmd": "limit", "target": {"cgroup": "/system.slice/backup.service"}, "limits": {"read_bps": 20971520, "write_bps": 10485760, "read_iops": null, "write_iops": null}}
{"id": 5, "cmd": "pause", "release": false}
{"id": 6, "cmd": "reload"}
```

响应：

```json
{"id": 1, "ok": true, "result": { ... }}
{"id": 3, "ok": false, "error": {"code": "not_found", "message": "no process with pid 4242"}}
```

- 错误码（拟定）：`bad_request`、`not_found`、`permission_denied`、`unsupported`、`busy`、`internal`。
- 命令列表：`status`、`top`、`protect`、`unprotect`、`limit`、`unlimit`、`pause`、`resume`、`reload`、`shutdown`（仅 root，优雅退出并还原）。
- 兼容性：协议随项目版本演进，响应中可加 `protocol_version`（v1）；新增可选字段不视为破坏性变更。
- 认证：依赖 socket 文件权限；未来可选 `AllowGroup` 给非 root 只读查询（仅 `status`/`top`）。

## 4. systemd unit 示例

`packaging/vitalguard-rs.service`（随安装包安装到 `/usr/lib/systemd/system/`，Debian 为 `/lib/systemd/system/`）：

```ini
[Unit]
Description=vitalguard-rs - Linux multi-resource keepalive and block I/O guard
Documentation=file:/usr/share/doc/vitalguard-rs/README.md
After=local-fs.target systemd-journald.socket
ConditionPathExists=/sys/fs/cgroup/cgroup.controllers

[Service]
Type=simple
ExecStart=/usr/bin/vitalguard-rs -c /etc/vitalguard-rs daemon --foreground
Restart=on-failure
RestartSec=2
TimeoutStopSec=10
# 守护进程需要写 /sys/fs/cgroup 和控制 systemd 临时 scope，因此以 root 运行。
# 注意：不要开启 ProtectKernelTunables=yes / ProtectControlGroups=yes，否则 cgroup 写入会失败。
# 其余可按需评估的加固项（M3 验证）：
# NoNewPrivileges=yes
# ProtectHome=read-only
# ProtectSystem=strict
# ReadWritePaths=/run /sys/fs/cgroup

[Install]
WantedBy=multi-user.target
```

安装包（Arch/deb/rpm）在安装或升级时会自动执行 `systemctl enable vitalguard-rs.service` 设置开机自启，并自动执行 `systemctl restart vitalguard-rs.service` 重启服务（服务原本未运行时也会被启动）；可用 `systemctl status vitalguard-rs` 确认。打包方式见 `scripts/package.sh` 与 [development.md](development.md) 2.1。

## 5. 日志

- 运行日志走 `tracing`，systemd 下写 stderr 由 journald 收集：`journalctl -u vitalguard-rs -f`。
- 关键事件（info 级）：进入/离开压力状态、开始/收紧/释放限流（含 cgroup、PID、设备、上限值、原因）、配置重载、启动恢复；高频状态变化（debug 级）：每 tick 的 PSI 与对象排名摘要。
- 错误日志必须包含：对象路径/PID、设备号、errno/原因、计划的重试或回滚结果。相同错误在状态不变时限速（如每 60 秒一次）。
