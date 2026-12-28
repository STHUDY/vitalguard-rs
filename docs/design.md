# 详细设计

> 状态：设计稿。本文描述 `vitalguard-rs` 的关键机制与算法。标有 **【待验证】** 的结论需要在 M3/M4 特权集成测试中确认。

## 1. 问题建模

本项目聚焦的核心故障模式是：**在 CPU 与内存资源充足的前提下，块设备的读/写服务能力被后台任务打满（低速盘与高速盘均会发生），导致被保护进程（UI、SSH、用户指定程序）卡顿**。

> 最终目标是保障**交互可服务性**：桌面合成器帧调度不超时、输入法响应及时、窗口/面板/桌面服务关键路径时延可控，SSH 登录与交互式会话响应及时，用户配置的被保护程序保持流畅；"线程进入 D 状态/等待 I/O"是造成卡顿的中间机理，而不是独立的优化对象。

**设备速度无关**：低速盘（HDD、eMMC、SATA SSD）在较低绝对吞吐下就会饱和；高速盘（NVMe）在更高吞吐下同样会因高并发/大请求队列/读写混合而饱和。PSI 度量的是任务因 I/O 无法推进的时间比例，与设备速度无关；`io.max` 的绝对上限数值则必须按设备类别分别标定（见 4.2、M3）。

### 1.1 读写两个方向的拥塞机理

- **写入方向**：后台任务（编译产物落盘、解压、拷贝、下载、备份、系统更新等）产生大量 buffered write、`fsync`/`fdatasync`、文件系统日志提交或异步回写，使块层写队列（`blk-mq` 写 tag/请求队列）饱和，写延迟与排队时延上升，脏页生成与 writeback 路径拥塞。阻塞点包括 `balance_dirty_pages`（脏页限流）、`wait_on_page_writeback`、`filemap_write_and_wait_range`、`jbd2_log_do_checkpoint`（ext4 日志提交）、`fsync`/`fdatasync`。
- **读取方向**：后台任务（索引 `updatedb`、备份/校验、冷缓存扫描、编译/解压读取依赖、rsync 校验等）产生大量冷读/顺序读，可能叠加 readahead 放大，使设备读带宽/读 IOPS/读队列饱和。前台线程在缺页与资源读取路径（`filemap_fault`、`do_page_fault`、readahead、动态库/字体/图标/配置读取、元数据读取）上被阻塞。
- **混合方向**：读请求与写请求共享同一设备的服务能力与队列深度；回写与读并发时，两者会相互挤占设备时间。
- 前台线程在这些路径上进入 `TASK_UNINTERRUPTIBLE`（D 状态）或长时间等待；UI 合成器错过帧调度时限，SSH/`sshd`/shell 的认证、加载与日志路径变慢，用户配置的被保护程序响应迟滞。

### 1.2 设计上的对应取舍

- **限流维度**：`io.max` 的四个维度 `rbps`/`wbps`/`riops`/`wiops` **默认全部参与动态限流**；单维度可在配置中设为 `max` 关闭（例如只需治理写路径时）。
- **对象识别**：默认按读+写总速率 `total = read_bps + write_bps`（`offender_metric = "total"`）排序选择重负载对象；可配置 `"read"` / `"write"` 以便针对单一方向；`status`/`top` 始终分别展示读、写带宽与 IOPS。
- **拥塞信号**：PSI 作为全局拥塞反馈（不区分读/写、与设备速度无关）；`/proc/vmstat` 的 `nr_dirty`、`nr_writeback` 作为写方向辅助遥测与诊断，`io.stat` 的 `rbytes`/`wbytes` 作为 cgroup 级读写核算（不作为唯一判据）。
- **设备性能差异**：策略用 PSI 判定“是否拥塞”，不依赖设备利用率百分比；绝对上限值按设备类别提供预设（`hdd` / `sata-ssd` / `nvme`，M3 标定），并允许按设备覆盖。

Linux 5.2+ 的 PSI（`/proc/pressure/io`）量化了"因等待 I/O 而 stall 的时间比例"，是判断"是否正在发生 I/O 争抢"的合适信号：

- `some avg10`：至少有一个任务因 I/O 停顿的时间占比；
- `full avg10`：所有非空闲任务都因 I/O 停顿的时间占比；
- 我们主要用 `some avg10` 作为进入/退出压力状态的依据，`full` 作为展示与辅助收紧信号。设备严重饱和时通常 `full` 占比明显上升，因此 `full` 也参与收紧触发（`psi_full_high`）。

> 说明：`/proc/pressure/io` 不区分读/写，PSI 高时需结合进程/cgroup 的读写速率指标定位拥塞源（默认按 `total` 排序，读写分列展示；也可配置按 `read` 或 `write` 排序）；后续可用受保护 cgroup 的 `io.pressure` 做更细粒度的观测。CPU/内存并非本项目的控制对象；前提假设它们充足，不将 CPU 调度或内存回收策略纳入治理范围。

**为什么不用 `ionice` / `nice` / `io.weight`？**

- `ionice`（CFQ/BFQ 时代）在当前机器的 `kyber` 调度器下无效；`io.weight` 只对 BFQ 生效。
- cgroup v2 `io.max` 由 `blk-throttle` 实现，**与 I/O 调度器无关**，在当前环境可用，是核心手段。
- `io.max` 是绝对上限（字节/秒、IOPS），配合我们的用户态状态机即可实现"保护关键进程 + 给后台留余量"。

### 1.3 为什么内存未满时磁盘读写也会飙升（实测归因）

在云主机（Debian 12 / Linux 6.1，2 vCPU / 701 MiB 内存，可用内存约 148–160 MiB，`vm.dirty_background_ratio=10`、`vm.dirty_ratio=20`、`dirty_writeback_centisecs=500`、`dirty_expire_centisecs=3000`）上的受控实验：

| 实验 | 磁盘表现 | 内存/页缓存表现 |
|---|---|---|
| `O_DIRECT` 写 128 MiB | 0.50 s，写 **268.5 MB/s / 4k+ ops** | MemAvailable 152→151 MiB、Cached 161 MiB、Dirty≈0.5 MiB 均基本不变 |
| `O_DIRECT` 读 128 MiB | 0.50 s，读 **268.2 MB/s / 4k+ ops** | MemAvailable、Cached、Dirty 不变 |
| fsync 密集：400×(64 KiB 写 + `fsync`) | 0.44 s，**70.3 MB/s / 2674 write IOPS**，平均 1.09 ms/op | Dirty≈32 KiB、Writeback=0、MemAvailable≈151–153 MiB |
| 缓冲写 32 MiB（无 fsync） | `dd` 0.036 s 返回；Dirty 升至 **16.7 MiB**；随后回写突发（延迟约 5 s 时 **34.6 MB/s / 577 IOPS**） | MemAvailable 始终 **≈151–154 MiB**，Cached 148→173 MiB，从未内存不足 |
| 空闲 15 s 自然观察 | `systemd-journald`/`jbd2/vda3`/后台服务产生周期小突发（峰值 1.4 MB/s / 261 IOPS） | MemAvailable 稳定 145–158 MiB；Dirty 从 1348→436 KiB 回落 |

原因归纳：

1. **`O_DIRECT` 与 `fsync`/`fdatasync` 绕过 page cache 累积**：数据直接下发/立即提交到块设备，不需要内存被填满即可产生高吞吐或高 IOPS 的磁盘突发。
2. **脏页回写由阈值/定时器驱动，不以“内存耗尽”为前提**：`dirty_background_ratio`（本机 10%）按可回写内存的很小比例触发，`dirty_writeback_centisecs=500`（5 s）周期性唤醒 flusher，`dirty_expire_centisecs=3000`（30 s）使旧脏页过期；在 700 MiB 主机上阈值只有几十 MiB，一次 32 MiB 缓冲写就能产生 Dirty/Writeback 突发，而 MemAvailable 仍充足。
3. **文件系统日志与元数据提交**：`fsync` 与频繁小写入触发 ext4 `jbd2` 日志提交与元数据落盘；吞吐不一定高，但写 IOPS 与等待时间明显（本机 `jbd2/vda3` 空闲时也在 Top I/O 列表出现）。
4. **后台服务/定时器**：`systemd-journald`、面板/监控代理、数据库等按周期写日志、快照或状态文件，产生与内存压力无关的短时 I/O 突发。
5. **冷读与 readahead**：读取未缓存的大文件/索引时，readahead 会异步发起大量读请求；page cache 计入 MemAvailable，因此“内存未满”与“磁盘读飙升”可以同时成立。

对 vitalguard-rs 的含义：

- 属于某个 cgroup 的用户态突发（`O_DIRECT`、`fsync`、缓冲写的回写归属）可用 `io.max` 约束；缓冲写回写按 `wbc` 归属到脏页所属 cgroup（实测 `io.stat` 与负载一致），因此 `wbps`/`wiops` 对缓冲写同样有效。
- **内核线程（`jbd2`、writeback flusher 等）不在用户 cgroup 中，`io.max` 无法直接限流**；只能通过限制源头 dirty 生成速率来间接缓解，必要时配合可选的 `vm.dirty_*` 调优。
- 短时、低 PSI 的后台小突发不应触发激进限流；控制信号使用受保护 cgroup 的 `P`（见 2.1）可避免为了无关突发牺牲后台任务。
- 诊断时不要把“磁盘 I/O 突增”等同于“内存不足”：需同时观察 `MemAvailable`、`Dirty`、`Writeback` 与进程/cgroup I/O 归属。

## 2. 监控

### 2.1 PSI

读取 `/proc/pressure/io`，解析两行：

```
some avg10=0.05 avg60=0.08 avg300=1.75 total=38432514
full avg10=0.05 avg60=0.06 avg300=1.48 total=33228883
```

- 采样结构：`PsiStats { some: PsiLine, full: PsiLine }`，每行含 `avg10/avg60/avg300`（f32，百分比）与 `total`（微秒）。
- 缺失 `full` 行或字段时：解析失败按错误处理，但守护进程不崩溃；连续失败告警。
- 进入/退出阈值使用 `some.avg10`；`avg10` 是内核平滑值，天然抑制毛刺；我们自己的连续采样计数（`enter_samples` / `release_samples`）再叠一层防抖。
- 辅助写回遥测（仅展示/诊断，不直接触发限流）：读取 `/proc/vmstat` 的 `nr_dirty`、`nr_writeback`、`nr_dirty_threshold`、`nr_dirty_background_threshold`（若存在），用于在 `status`/`top` 中展示写回积压；可选采集 `dirty_bytes`/`writeback` 趋势，为后续按写回压力提前触发提供数据。

#### 重要实测发现：`io.max` 限流会抬高全局 PSI（VM，Linux 6.12）

在测试 VM 上对测试 cgroup 设置 `io.max` 限流（`rbps=100MiB/s wbps=80MiB/s`，设备本身可跑 ~2.7GiB/s）后，限流对象被 `blk-throttle` 阻塞在 I/O 等待中；虽然**设备远未饱和、4K 直接读延迟保持在 2–7 ms（基线 2–3 ms）**，全局 `/proc/pressure/io` 的 `full avg10` 仍从 3% 一路升到 **56%**（`some` 57%）。原因：被限流的后台任务本身处于 I/O stall，且 VM/桌面空闲时它们是主要可运行任务，PSI 会把“限流造成的等待”计入压力。

结论：**限流生效后，全局 PSI 不能继续作为“是否仍需收紧/是否可释放”的唯一反馈量**，否则形成正反馈（限流 → 全局 PSI 高 → 继续收紧 → 目标被压到 floor，而保护目标其实并不卡）。

应对（M1 起采用）：

- **控制信号分层**：
  - `G`：全局 `/proc/pressure/io`（`some/full avg10`）——用于**发现拥塞并进入 Active**（限流前它反映真实争用），以及辅助告警。
  - `P`：**受保护集合压力** = 各受保护叶子 cgroup 的 `io.pressure` 的 `some.avg10` 最大值（至少覆盖关键进程叶子 cgroup 与受保护会话 scope；无受保护 cgroup 时退回 `G`）——用于 Active 中判断**是否继续收紧 / 进入 Releasing / 释放**。`io.pressure` 属于受保护 cgroup 自身的任务，不包含被限流的后台任务自身的等待，且与“保护被保护进程流畅”的目标直接对齐。
- **释放/防振荡**：Active 中当 `P` 连续低于低水位（`release_samples`）→ Releasing；Releasing 冷却期内 `P` 再次高于高水位 → 回 Active；冷却结束仍低 → 撤销动态限流。放宽后若 `G` 再升高且 `P` 也随之升高，重新进入 Active；依赖 `cooldown_secs`、`min_active_secs` 与 `enter_samples` 防抖。
- **进入条件**：`G` 连续 `enter_samples` 高于 `psi_high` 且存在可限流重负载候选（此时未必已出现 `P` 高，提前限流可抢占式避免保护进程被拖慢）；若 `G` 高但 `P` 一直低，进入 Active 后不会继续收紧，并会在冷却后释放（说明拥塞未影响受保护对象）。
- **数据采集**：collector 需增加受保护/相关 cgroup 的 `io.pressure` 读取（启用 `io` 控制器后可用；根/中间 cgroup 的 `io.pressure` 为层级聚合值），状态输出展示 `P` 及其来源 cgroup。
- **待验证**：`io.pressure` 在子 cgroup（systemd 叶子）上的可用性与统计语义（是否包含后代、是否计入 throttle 等待）；若不可用，回退到“受保护进程所在会话/叶子压力”或设备级信号（`/proc/diskstats` 的 `io_ticks`/`in_flight`）+ `G` 变化率。**【待 M3 验证】**

### 2.2 进程级 I/O

对 `/proc/<pid>/io`：

- 同时使用 `read_bytes` 与 `write_bytes`：实际到达块层的字节数（不含缓存命中），分别衡量真实磁盘读、写负载。
- 不使用 `rchar`/`wchar`（含 page cache，会高估缓存命中类负载），但可在 `top` 展示中作为参考列。
- 速率为相邻采样差 / 实际间隔秒数（`read_bps = Δread_bytes / Δt`，`write_bps = Δwrite_bytes / Δt`）；进程首次出现（无上次样本）速率记 0，避免把累计值当瞬时值。
- 对象排序/入选项默认使用**读+写总速率** `total = read_bps + write_bps`（`policy.offender_metric = "total"`，默认）；可配置为 `"read"` 或 `"write"` 以聚焦单一方向。`top`/`status` 同时展示读、写带宽与 IOPS，便于诊断。
- 进程身份：`(pid, starttime)`，`starttime` 取 `/proc/<pid>/stat` 第 22 字段（`starttime`，单位 clock ticks），防止 PID 复用导致误判。
- `/proc/<pid>` 在采样过程中消失属正常情况，跳过即可。

### 2.3 cgroup 归属与聚合

- 读取 `/proc/<pid>/cgroup` 最后一行 `0::<path>` 得到 cgroup v2 路径（如 `/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-123.scope`）。
- 叶子 cgroup = 进程所在的 cgroup 路径；将进程速率按叶子 cgroup 聚合，得到 `cgroup_rate = Σ 进程速率`。
- 由于进程可能在线程间/进程间共享 cgroup，聚合时去重 PID。
- systemd 的 scope/service 通常就是叶子；`.slice` 一般没有直接成员，是逻辑容器。
- 启用 `io` 控制器后可读 `io.stat`（`MAJ:MIN rbytes=... wbytes=... rios=... wios=... dbytes=... dios=...`）作为 cgroup 级核算的交叉验证；未启用时仅依赖 `/proc/<pid>/io` 聚合。cgroup 级读/写带宽与 IOPS 分别聚合（`rbytes/wbytes/rios/wios` 增量速率），对象排序默认使用读写总速率，读写维度在 `top`/`status` 分列展示。
- `io.pressure`（每个 cgroup 的 PSI）在启用 `io` 后可用；除展示外，它也是策略的控制信号 `P` 的来源（受保护 cgroup 的压力，见 2.1 与 4.1）。collector 需读取所有受保护叶子 cgroup（以及候选 cgroup，用于诊断）的 `io.pressure`。

### 2.4 设备识别

- `io.max` 需要 `major:minor`（如 `259:0`），且**只接受整盘设备（whole disk）**。
  - 分区设备写入 `io.max` 会返回 `ENODEV`（实测：Debian 13 / Linux 6.12 / virtio-blk 上 `/` 位于 `vda3`，`254:3` 写入 `io.max` 报 `No such device`，`254:0`（`vda`）正常生效）。
  - 归一化规则：解析 `/proc/self/mountinfo` 得到的 `major:minor`（或用户显式配置的设备号）若 `/sys/dev/block/<id>/partition` 存在，则取其父目录 `dev` 文件中的整盘设备号；例如 `254:3 → 254:0`。归一化后按设备号去重。
- 自动模式（`devices = ["auto"]`）：解析 `/proc/self/mountinfo` 找到 `/` 对应挂载点的设备并归一化为整盘设备；通过 `/sys/dev/block/<maj>:<min>` 解析设备名与 rotational 标志。
- 也支持显式配置 `devices = ["254:0"]`（同样会归一化分区号并去重）。
- 忽略 `zram` swap、loop 设备（除非显式指定）；`io.max` 行只对真实块设备有意义。
- 多设备时：同一对象对每个受管设备分别写一行限制；策略状态机当前共享同一组上限，后续可细化。

### 2.5 采样循环与开销

- 周期默认 1000 ms（`monitor.interval_ms`，建议范围 250–5000）。
- 每 tick 读取 `/proc` 下全部数字目录：对进程数 ~2000 的桌面会话，读取 `stat` + `io` + `cgroup` 约数毫秒到十几毫秒，可接受；后续可缓存 comm/starttime、只在进入限流时扫描 `io`（优化项）。
- 采集失败不中断循环；统计连续错误并在 `status` 中展示。

## 3. 分类与保护

### 3.1 关键进程

- **关键进程名单全部来自配置文件，代码中没有任何内置默认进程名**（`config/` 目录提供可组合的示例配置，通过 `-c fileA fileB ...` 按顺序加载合并）：
  - `config/10-system.toml`：会话/系统基础进程与远程接入/恢复通道；
  - `config/20-desktop.toml`：合成器/显示服务、面板、输入法；
  - 多个文件中的 `critical_processes` 数组按加载顺序拼接（append），由用户按需组合；不传 `-c` 且无 `/etc/vitalguard-rs/config.toml` 时名单为空（Doctor 给出配置提示）。

  | 类别 | 示例配置中的进程名示例（见 `config/`） |
  |---|---|
  | 合成器 / 显示服务 | `kwin_wayland`, `kwin_wayland_wr`, `kwin_x11`, `mutter`, `gnome-shell`, `Xorg`, `Xwayland`, `Hyprland`, `sway`, `weston` |
  | 面板 / 桌面壳 | `plasmashell`, `ksmserver`, `kded5`, `kded6`, `lattedock`, `waybar` |
  | 输入法 | `fcitx5`, `fcitx5-wayland`, `fcitx`, `ibus-daemon`, `ibus-portal` |
  | 会话 / 系统基础 | `systemd`, `dbus-daemon`, `dbus-broker`, `pipewire`, `wireplumber`, `pulseaudio`, `polkitd`, `xdg-desktop-portal*` |
  | 远程接入 / 恢复通道 | `sshd`, `sshd-session`, `ssh`, `systemd-logind`, `login`, `agetty`；可选 `tmux`, `screen`（多路复用服务端） |

- **SSH 卡顿的机制**：设备读/写饱和时，`sshd`/`sshd-session`（认证、PAM、会话建立、通道转发）、交互式 shell（读取可执行文件/共享库/配置、prompt 组件如 oh-my-zsh/git 状态）以及日志写入都会因块层排队、缺页回读与回写阻塞而迟滞。示例配置 `config/10-system.toml` 将远程接入链路（`sshd`、`systemd-logind`、`login` 等）列入 `critical_processes`；交互式 shell 与 `tmux`/`screen` 可按需放入 `interactive` 规则（不默认 `critical`，避免把"shell 启动的重负载子进程"所在 cgroup 整体豁免，见 3.4 的 cgroup 粒度说明）。
- 对于从 SSH 会话启动的重负载任务（如远程编译/备份），其进程本身按规则（`comm`/`cgroup_prefix`）归入 `bulk` 或 `normal`；M2 的整组限流受 cgroup 粒度限制，M4 的 PID 级临时 scope 隔离可做到"shell 流畅、重负载子进程被限流"。

- 配置 `[protection]`：
  - `critical_processes = [...]`：关键进程模式（精确 comm 或简单 glob）；**没有代码内置默认值**，多个配置文件中的该数组按 `-c` 顺序拼接；
  - `protected_cgroups = [...]`：显式保护的 cgroup 路径前缀（如 `/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.xxx.scope`）；
  - 运行时 CLI `protect <PID|COMM>` 添加临时保护（规划中，仅内存生效，不写配置文件）。
- 匹配方式：`/proc/<pid>/comm`、可执行文件 basename 与 `argv[0]` basename 任一命中模式即可（应对内核 15 字符 comm 截断）；`comm` 规则不做截断假设。

### 3.2 受保护 cgroup 判定

设 `crit_pids` 为当前所有关键进程 PID 的集合，`crit_cgroups` 为它们所在的叶子 cgroup 路径集合。对任意 cgroup 路径 `C`：

- `C` 是**受保护 cgroup**，当且仅当：`C ∈ crit_cgroups`，或 `C` 是某个成员属于 `crit_cgroups` 的祖先路径（前缀 + `/` 边界判断，防 `/foo` 误匹配 `/foobar`）。
- 也包含 `protected_cgroups` 配置的路径及其祖先/后代关系按同样规则处理：显式列出的路径及其后代均不整体限流。
- **祖先也要保护**：虽然我们只对叶子 cgroup 写 `io.max`，但检查祖先可以防御性避免未来对 slice 级 cgroup 写限制时误伤。

### 3.3 可限流对象选择

对每个进程（按速率排序）：

1. 若进程为内核线程（`/proc/<pid>/cmdline` 为空且无 `exe`）、PID 1、本守护进程自身、`Skip` 类型 → 跳过。
2. 若其叶子 cgroup **不受保护** → 归类为 `ThrottleGroup`：整组参与限流（cgroup 内没有关键进程，安全），并按 3.4 确定其优先级类（组内最高优先级）。
3. 若其叶子 cgroup **受保护**（含关键进程或位于 `protected_cgroups`）→ 归类为 `IsolatePid`：不整组动态限流；仅其非关键重负载 PID 可在 M4 通过 systemd 临时 scope 隔离后限流；M2 阶段只记录/告警。该类 cgroup 仍可被其优先级类的静态 `ceiling` 约束（若配置）。
4. 若该 cgroup 已被用户手动 `limit`，尊重手动限制，不参与自动放宽（手动优先）。
5. 受保护类（`critical` / 手动 `protect`）的对象不作为争用性动态限流候选；其余类按 3.4 的受害者顺序参与。

> 为何优先整组限流：实现简单、无进程迁移副作用，且后台重负载通常独占自己的 service/scope（如 `updatedb.service`、`backup.scope`、浏览器挂载的独立 scope 等）。混合 cgroup 是常见边界情况（终端里跑编译），由 M4 的 PID 隔离解决。

### 3.4 优先级类与 I/O 抢占模型

项目有两个互补作用：**作用一**是给任意受管对象设置 I/O 最大占用上限（ceiling）；**作用二**是按优先级进行 I/O 抢占，保障关键/高优先级进程的服务质量，同时用抢占上限约束高优先级程序自身的失控 I/O（bug 导致设备长期被独占）。

#### 优先级类

- 有序的 `PriorityClass` 列表，数字越小优先级越高。默认内置四类（可在 `[priority]` 中增删或改名）：

  | 类 | 默认 rank | 典型对象 | 抢占行为 |
  |---|---|---|---|
  | `critical` | 0 | 合成器、输入法、会话关键服务、SSH 接入与登录链路（由配置文件的 `critical_processes`/规则归入） | 不被低优先级类抢占；可在 `ceiling` 内抢占任意低优先级类 |
  | `interactive` | 1 | 前台应用、终端/交互式 shell、SSH 会话中的交互式 shell、`tmux`/`screen`、浏览器 UI 等 | 可抢占 `normal`/`bulk`；受 `ceiling` 约束 |
  | `normal` | 2 | 未分类的普通用户/系统任务（`default_class`） | 可抢占 `bulk`；受 `ceiling` 约束 |
  | `bulk` | 3 | 编译、备份、索引、下载、同步等（通过 `[[priority.rules]]` 归类） | 争用时最先被收紧 |

- **归类的确定**（按顺序，先命中先得）：
  1. 手动 `protect`（临时）→ 映射到保护类（默认 `critical`）；
  2. 关键进程名单（内置 + `[protection]` 配置）→ `critical`；
  3. `[[priority.rules]]`：按 `comm` glob、`cgroup_prefix`、可选的 `uid` 匹配，指定 `class`；
  4. 未命中 → `priority.default_class`（默认 `normal`）。
- **cgroup 粒度**：M2 的 `io.max` 作用于叶子 cgroup，因此一个 cgroup 的**有效优先级 = 其中成员进程的最高优先级**（保守取高，避免把关键进程所在组当低优先级）。若需要同一 cgroup 内不同进程使用不同优先级，由 M4 的 PID 级临时 scope 隔离实现（被隔离的非关键 PID 使用自身类别的规则）。
- 手动 `limit` 仍优先于自动策略，不受优先级类影响。

#### 类参数（每类、按设备，可留空继承默认值）

| 参数 | 含义 |
|---|---|
| `ceiling` | **硬上限（抢占上限）**：该类任何对象在任意时刻（包括争用抢占时）都不可能超过的 I/O 上限，`IoLimit`（rbps/wbps/riops/wiops）或设备容量百分比 `max_share`（需设备容量标定，见 4.2）。典型用途：允许 `critical` 抢占大部分带宽（如 80%），但绝不 100%——高优先级程序有 bug 狂刷 I/O 时仍留出余量给系统与其他类，且自身被截断在 ceiling。`None` 表示无静态上限。首发版默认不设 ceiling，仅提供配置示例；M3 标定后建议通过设备容量 profile 为高优先级类配置（如 `critical` 80%、`interactive` 60%）。 |
| `floor` | 被动态收紧时保留的最低服务量，默认取全局 `[limits]` 的 floor；可设为 `0`/`max` 语义表示允许压到最低。 |
| `weight`（可选，BFQ） | 仅当设备调度器为 `bfq` 时映射为 `io.weight`，用于比例共享；默认不启用。 |
| `preempt_budget`（后续增强，可选，不阻塞首发版） | 滑动时间窗内高优先级类允许抢占的额度（时间/字节），超出后降到基础配额直到下一窗口；用于“极限抢占 I/O 时间”的精细控制。首发版先以 `ceiling`（速率/份额上限）等价约束平均服务时间份额，不实现 token bucket；是否引入由 M3/M4 实测决定。 |

#### 抢占语义：严格优先级 + 工作守恒（work-conserving）

1. **无争用**：除静态 `ceiling` 外不做动态限流，任何类均可使用设备可用容量，不存在强制闲置。
2. **争用（PSI 高）时按受害者顺序收紧**：从**最低优先级类**开始，选择该类中活跃（默认读写总速率 ≥ `offender_min_bps`）且可限流的目标，按速率降序施加/收紧动态上限（已启用的读写维度均 `× tighten_factor`，不低于该类 `floor`；某维度配置为 `max` 时该维度不收紧）；同一类中的对象依次处理。**只有低优先级类的活跃目标都已压到 floor（或已不活跃）而压力仍高时，才允许收紧更高优先级类**。因此高优先级类不会为了给低优先级让路而被限流——这就是用户态基于 `io.max` 的"抢占"：通过压低低优先级配额，把设备服务时间让给高优先级需求。
3. **高优先级失控（bug）**：任何类（含 `critical`）的目标一旦速率超过其 `ceiling`，立即被截断到 `ceiling`（`io.max` 硬上限，与 PSI 状态无关；这是"极限抢占"约束，不是给低优先级让路）。若高优先级类本身是唯一重负载且把设备打满，系统仍为其保留 `ceiling` 以外的容量给其他类/内核路径，并记录 `at-ceiling` 告警（疑似程序异常或上限配置过小）。`critical` 类与显式 `protected_cgroups` **不参与争用性动态收紧**；若它们没有配置 `ceiling`（或未超过 `ceiling`）而 PSI 仍高，控制器保持现状并记录"压力来自受保护对象"告警。非受保护的高优先级类（`interactive`、`normal`）仅在所有更低优先级类都到 floor 后，才可作为最后手段被动态收紧到自己的 floor。
4. **恢复**：压力低于低水位并经过冷却期后撤销动态上限，回到各自 `ceiling`；静态 ceiling 持续生效直到目标不再受管或配置变更。
5. **状态机语义**：`Normal` 仅表示"当前没有因 PSI 争用而施加动态抢占限流"；显式配置了 `ceiling` 的类的静态上限在 `Normal` 下也可以处于生效状态，`status` 需分别展示 `static ceiling` 与 `dynamic cap`。

#### 机制映射

| 能力 | 内核接口 | 说明 |
|---|---|---|
| 硬上限 / 动态上限（主要手段） | cgroup v2 `io.max`（`blk-throttle`） | 与调度器无关，`kyber` 下有效；按字节/秒与 IOPS 限速。设备服务时间份额在平均意义上正比于 `max(bytes/带宽, iops/iops_capacity)` |
| 内核侧延迟抢占（可选增强） | `io.latency`（`blk-iolatency`） | 对高优先级叶子 cgroup 设延迟目标（target 越小优先级越高）；当目标组未达标时内核节流延迟目标更宽松的 peer 组（队列深度节流 + 人工延迟），工作守恒。**【待验证】** 在 `kyber` 下的效果及不同 slice 层级的 sibling 语义 |
| 比例权重（仅 BFQ，可选） | `io.weight`（`io.bfq.weight`） | 仅调度器为 `bfq` 时有效，按类 `weight` 做比例共享，非严格抢占 |
| bio 优先级类（仅 BFQ 等支持 ioprio 的调度器，可选） | `io.prio.class`（`blk-ioprio`） | 取值 `no-change` / `promote-to-rt`（提升为 RT）/ `restrict-to-be` / `idle`；仅对按 ioprio 调度的设备（如 BFQ）有意义，`kyber` 忽略 ioprio |

> 结论：在目标机器的 `kyber` 环境下，**优先级抢占由用户态闭环通过 `io.max` 实现**（victim 选择按优先级、所有类都有 ceiling 约束）；`io.latency`、`io.weight`、`io.prio.class` 作为可选增强在 M4 验证后按设备/调度器启用。

## 4. 策略状态机

### 4.1 状态

```
                 psi 连续 enter_samples 次 >= psi_high
                且存在可限流重负载对象
   +---------+ -------------------------------------------> +--------+
   | Normal  |                                              | Active |
   +---------+ <------------------------------------------- +--------+
        ^        psi 连续 release_samples 次 <= psi_low      |  |
        |        且 Releasing 持续 cooldown_secs               |  | psi 仍高
        |        （期间只要 >= psi_high 立即回到 Active）       |  v
        |                                                +-----------+
        +------------------------------------------------| Releasing |
             恢复完成：撤销所有自动限制，恢复原始 io.max       +-----------+
```

> **控制信号**（见 2.1 的实测发现）：`G = 全局 PSI some.avg10` 用于发现拥塞/进入 Active；`P = max(受保护叶子 cgroup 的 io.pressure some.avg10)`（无受保护 cgroup 时回退为 `G`）用于 Active/Releasing 中的收紧与释放判断。不得在限流生效后仅用 `G` 决定继续收紧。

- **Normal**：无动态抢占限流。每次 tick：
  - 对显式配置了 `ceiling` 的优先级类，持续把对应受管目标限制在其 `ceiling` 内（静态上限，与 PSI 无关；没有 `ceiling` 的类不限）；
  - 检查 `G`；若连续 `enter_samples` 次 `>= psi_high`，按优先级从低到高扫描候选：仅保留速率（默认按**读写总速率** `total = read_bps + write_bps`，`offender_metric = "total"`；可配置 `"read"` 或 `"write"`）超过 `offender_min_bps`、尚未到达 floor 且可限流的目标；同一类内按该速率降序，最多取 `max_throttled` 个；最高优先级类只有在所有更低优先级类都无可用候选时才进入候选。
  - 若候选为空（压力来自不可限流对象，如内核线程、未达阈值的多个小任务，或所有对象已在 floor/ceiling），保持 Normal 并记录一次"压力高但无可限流对象"告警（限速日志）。
  - 有候选则进入 Active，按 4.2 设置/收紧其上限（不超过该类 ceiling）。
- **Active**（动态限流中）：
  - 每 tick 重新计算各对象速率，允许把新出现的重负载对象加入（同优先级顺序与 `max_throttled` 约束，或替换已明显不活跃的对象）；
  - **受害者顺序**：始终先收紧当前最低优先级类中活跃且未到 floor 的目标；该类全部到 floor（或不再活跃）后，才依次上移到更高优先级类；
  - **收紧条件**：仅当受保护压力 `P >= psi_high` 且已持续 `tighten_after_samples` 个采样时（或 `G` 的 full 高且 `P` 仍高于低水位时）对当前受害者类执行收紧：`new = max(floor, current × tighten_factor)`，每个目标最多收紧 `max_tighten_steps` 次；任何时刻 `new` 不得超过该类的 `ceiling`。若 `P` 已低于低水位即使 `G` 因限流自身等待仍高，也不继续收紧；
  - **释放观察**：若 `P <= psi_low` 连续 `release_samples` 次 → 进入 Releasing（保持当前限制不变，开始冷却计时）；
  - 若候选对象已退出或 I/O 低于阈值很久，逐步释放该对象的动态限制（回落到其 `ceiling`）；对象退出时一并释放。
- **Releasing**（冷却观察）：
  - 保持动态限制；若 `P >= psi_high` 再次出现（建议连续 `enter_samples` 次）→ 回到 Active（沿用当前上限，可继续收紧）；
  - 若持续 `cooldown_secs` 且 `P <= psi_low` → 撤销所有动态限制（写回各自静态 `ceiling` 或原始 `io.max`/解除 scope 限流），回到 Normal；随后若 `G` 再次高于高水位并有候选，可重新进入 Active。
- **暂停**（手动 `pause`）：状态机冻结，不产生新动作；已有自动限制按配置决定保留（默认保留，`resume` 后继续；`pause --release` 立即释放）。
- **手动限流**：不经过自动状态机，独立保存；`resume`/`unlimit` 可解除，恢复原始值。
- **Hysteresis 参数**：默认 `psi_high=15.0`、`psi_low=5.0`、`enter_samples=2`、`release_samples=5`、`cooldown_secs=10`、`tighten_after_samples=3`、`tighten_factor=0.5`、`max_tighten_steps=3`。全部可配置，M3 用真实负载调参。

### 4.2 上限计算

默认上限（按受管设备，可配置）：

| 维度 | 默认动态限流 | 初始上限 | 最低保底（floor） | 最终收紧后示例（×3 次 ×0.5） |
|---|---|---|---|---|
| 读带宽 `rbps` | **启用** | 40 MiB/s | 8 MiB/s | 8 MiB/s（触底） |
| 读 IOPS `riops` | **启用** | 4000 | 500 | 500 |
| 写带宽 `wbps` | **启用** | 20 MiB/s | 4 MiB/s | 4 MiB/s（触底） |
| 写 IOPS `wiops` | **启用** | 2000 | 300 | 300 |

- 上表是 `default_class`（`normal`）及未覆盖类的全局默认值（`[limits]`）；**默认同时动态限流读、写维度**（单维度可在配置中设为 `max` 关闭）。各优先级类可用自己的 `floor` 覆盖；`ceiling` 为可选的硬上限，**首发版默认不设**（未设置表示该类在无动态限流时不受上限约束），配置示例见 [cli.md](cli.md)；M3 标定后以设备容量 profile 提供建议默认（如 `critical` 80%、`interactive` 60%）。
- **设备类别预设**：同一组绝对上限不适用于所有设备。M3 产出 `hdd` / `sata-ssd` / `nvme` 预设（低速盘用较低初始上限与 floor，高速盘用更宽上限避免过度限流），并在 `[limits]` 中允许按设备覆盖；PSI 判定逻辑本身与设备速度无关，预设只影响 `io.max` 的绝对数值。
- **容量份额（`max_share`）**：若 `ceiling` 以设备容量百分比配置，需要设备基线容量 `capacity(device)`。当前设计采用"配置值 + 观测校准"：`[monitor]` 可选 `device_capacity = { "253:0" = { read_bps = ..., write_bps = ..., riops = ..., wiops = ... } }`；未配置时仅支持绝对速率上限（不做百分比换算），避免基于瞬时速率误判容量。`max_share` 作为配置糖在 M3 标定设备容量后启用，与 `preempt_budget` 一样属于可后置的增强，不构成另一套算法。
- 初始值为经验占位（面向一般桌面 SSD），**必须**在 M3 用真实负载（顺序写/fsync 密集写、顺序读/随机读、`cargo build` 解压依赖等）在 HDD、SATA SSD、NVMe 上分别校准；M3 产出设备类别预设（`hdd`/`sata-ssd`/`nvme`）与负载预设（`desktop`/`server`）。
- 默认 `ceiling` 为空（首发版不设静态默认值），仅在配置中显式声明后生效；`critical` 的 ceiling 允许配置（B2），用于约束高优先级程序失控；`critical` 不参与争用性动态收紧。
- 收紧与放宽都是单调、平滑的：收紧按 factor 乘，floor 截断；恢复时直接写回静态 `ceiling` 或原始值（不做逐级放宽，减少抖动）；若 Release 后短时间内频繁重新进入 Active，可考虑记忆上次上限（后续优化）。
- `IoLimits` 每项 `Option<u64>`；`None` 表示 `max`。写 `io.max` 时未设置的维度不写或写 `max`（实现时统一写全四个键更直观）。
- 高优先级类的 `ceiling` 默认不设（保持工作守恒，不做无依据截断）；配置示例与推荐值见 [cli.md](cli.md) 的 `[priority.classes.*]`，由 M3 实测后标定。

### 4.3 边界情况

- **多个小任务共同打满磁盘**：单对象低于 `offender_min_bps` 但总压力高 → 可考虑降低阈值或在 Active 状态下纳入 Top-N 聚合；MVP 先记录告警，不扩大打击面。
- **关键进程自身是大户**（如浏览器 UI 进程写缓存）：不因争用被整组动态限流；仅受其优先级类显式 `ceiling` 约束。若其在混合 cgroup 中且是 `IsolatePid` 候选，可隔离该非关键进程（若它本身被判定为关键则不处理）。
- **高优先级程序失控（bug）**：该类 `ceiling` 作为硬上限立即截断其速率；若达到 ceiling 仍持续高负载，`status` 标记 `at-ceiling` 并输出告警（限速日志），提醒检查程序行为或调整 ceiling。其他类仍可使用 ceiling 之外的设备容量。`critical`/受保护类不会被争用性动态收紧；若其未配置 ceiling 或未超过 ceiling 仍导致高 PSI，保持现状并告警。
- **同一 cgroup 内混合优先级**（如终端 UI 与编译进程）：M2 以组内最高优先级作为该 cgroup 的有效优先级并保守处理（可能牺牲抢占精度）；M4 通过 PID 级临时 scope 将低优先级重负载 PID 独立出来，单独应用其类别的 ceiling/动态上限。
- **限流引起更多写入排队**：`io.max` 只限制吞吐，不丢数据、不报错（写满上限只会变慢）；后台任务最终会完成。
- **进程在限流期间 fork/exit**：整组限流作用于 cgroup，新子进程自动受限；进程退出后若 cgroup 为空则释放记录；隔离 PID 退出后对应 scope 自然消失。
- **用户切换/注销**：对应 cgroup 消失时，释放其记录，清理失效 scope（尽力而为）。
- **挂起/恢复（suspend/resume）**：`Instant` 差值可能异常大；若采样间隔超过 `interval_ms × 5`，丢弃该次速率计算并重置基线，避免把休眠时间算进速率。

### 4.4 保活模式（Survival Guard，已实现 MVP）

面向“CPU/内存/磁盘多资源同时过载导致 `sshd`、管理面板失联”的场景（实测：2 vCPU / 700 MiB 云主机 `make -j2` 编译 Redis 时 `MemAvailable` 2 秒内从 143 MiB 跌到 20 MiB，随后 SSH 约 2 分钟不可用）。实现位于 `src/guard/survival.rs`（`src/guard/` 模块），由 daemon 在 `[survival] enabled = true`（默认）时运行；`--dry-run` 只输出决策、不写 cgroup。

**触发与释放（不依赖会被自身限流抬高的全局 PSI）**

- 压力信号：
  - `MemAvailable < max(mem_available_min_bytes=128 MiB, mem_available_min_ratio=10% × MemTotal)`（主触发，**不使用**全局 `psi_memory`，因为 `memory.high` 限流本身会让全局 memory PSI 长期偏高）；
  - `psi_cpu some avg10 >= cpu_pressure_high=40%`（CPU 饱和）；
  - `mem_pressure_high=10%` 仅在 `/proc/meminfo` 不可用时作为内存 fallback；
  - 保活模式**不使用**全局 `psi_io` 触发/释放（被 `io.max` 限流的任务自身会让全局 I/O PSI 虚高，与 2.1 的发现一致）。
- 采样周期 `sample_ms=500`（daemon 取 `min(monitor.interval_ms, survival.sample_ms)`），连续 `trigger_samples=2` 次满足压力 **且能选出至少一个可限流 cgroup** 才进入 Active；没有可限流对象时保持 Idle（避免在基线余量偏低时无意义地反复保护）。
- **释放与平滑退出（双阈值迟滞 + 漏桶确认 + 分级回退 + 抖动退避）**：
  - 触发阈值与释放阈值分离（Schmitt trigger）：内存释放要求 `MemAvailable ≥ 触发阈值 + release_mem_margin_ratio(1.5%) × MemTotal`；CPU PSI 释放要求 `some avg10 < cpu_pressure_high × release_pressure_ratio(0.75)`。处于两者之间的“迟滞死区”时保持当前限制，不累计 calm 信用，反而按漏桶每次衰减 1 点，避免噪声导致提前释放。
  - 连续 `release_samples=8` 次确认 calm 且 Active 持续超过 `cooldown_secs=5 s` 后，不一次性全部还原，而是分两级平滑退出：stage 1 先撤销 offender 的 `cpu.max`/`memory.high`/`io.max` 上限，保留保护性上限和 `cpu.weight`/`memory.low`；stage 2 再撤销受保护 cgroup 的保护性上限，仅保留保护值；每一级需再持续 `max(1, release_samples/4)` 个 calm 样本。任一级出现触发阈值压力立即回到 stage 0 并重新施加完整限制（快速回紧）；低延迟快层探测在恢复阶段发现压力也会提前触发全量复核（亚秒级）。为避免自身 CPU 限流造成“CPU PSI 居高不下”的释放死锁：Active 期间若所有采集 cgroup 的 CPU 实际使用率合计低于总核数的 50%，则忽略 CPU PSI 对追加重压/阻止 calm 的影响（此时高 PSI 来自被 cpu.max 限流任务排队，而非真实 CPU 不足）。
  - 若释放后在短窗口（`max(6×rearm_secs, 60s)`）内再次进入保活，视为抖动（flap），下一次释放所需的 calm 样本数按 2 的幂退避（1×→2×→4×，上限 4×），进一步抑制阈值附近的周期性振荡；长时间稳定后自动重置。
  - 释放后 `rearm_secs=10 s` 内不重新进入（给 PSI 滑动平均衰减时间）。
- 实验过程中曾出现“限流 → 全局 memory PSI 99% → 刚释放又重入”的振荡，已通过上述“MemAvailable 主触发 + rearm 冷却 + 迟滞/分级释放”修复。

**关键 cgroup 保护（只调高，不调低）**

- `protected_cgroups` **没有代码内置默认值**：示例 `config/10-system.toml` 提供 `/system.slice/ssh.service`、`/system.slice/systemd-logind.service`、`/system.slice/dbus.service`、`/system.slice/systemd-journald.service`。多个配置文件中的 `protected_cgroups` 按 `-c` 顺序拼接，用户可按本机环境追加。
- 动作：`cpu.weight` 提升到 `critical_cpu_weight=10000`；`memory.low` 按受保护 cgroup 当前工作集动态提高为 `max(critical_memory_low_bytes, 当前 memory.current + max(32MiB, 25%×current))`（上限 25%×MemTotal），让内核在祖先 `app.slice` 回收时优先跳过其完整工作集；同时设置 `memory.min = min(current, 256 MiB)` 作为有界硬保底，所有受保护 cgroup 的 `memory.min` 总和按 10%×MemTotal 等比缩放。两者连同 `cpu.weight` 均写入 write-ahead journal，释放时还原。若目标 cgroup 所在 slice 未启用 `cpu` 控制器（实测 `system.slice` 原为 `memory pids`），先沿祖先链在 `cgroup.subtree_control` 写 `+cpu`（写前记录原值，随 journal 还原）。

**受保护 cgroup 自身超高占用时的上限（protected ceilings）**

保活不等于无限豁免：如果 `protected_cgroups` 中的某个 cgroup 自己成了超高占用源（例如受保护服务自身异常、SSH 被大量数据转发占满），同样会给它启用**仅针对触发维度**的硬上限，同时保留 `cpu.weight`/`memory.low` 保护值：

- CPU：`cpu_pct > protected_high_cpu_ratio(80%) × cores × 100`（2 核 ⇒ >160%）时设置 `cpu.max = protected_cap_cpu_ratio(50%) × cores`（2 核 ⇒ `100000 100000`）；
- 内存：内存触发时 `memory.current ≥ protected_high_memory_ratio(50%) × MemTotal` ⇒ `memory.high = max(memory.low, protected_memory_cap_ratio(40%) × MemTotal)`；可选 `memory.max` 同 offender 规则；
- I/O：`read_bps + write_bps ≥ protected_high_io_bps(100 MiB/s)` 时套用 `io.max` 上限（`offender_io_*`）。
- 只对“确实触发”的维度生效（如仅 CPU 超高则只写 `cpu.max`，不会无故限制内存/IO）；仍受保护不被列为普通 offender；所有上限同样进入 write-ahead journal，释放时还原。

**重负载 cgroup 限制（offender）**

- 候选：非 `/`、不在 `protected_cgroups` / `exclude_cgroups` 内、且满足以下任一条件的叶子 cgroup：
  - `cpu_pct >= offender_min_cpu_pct=25%`；
  - `read_bps + write_bps >= offender_min_io_bps=10 MiB/s`；
  - 内存触发时 `memory.current >= max(offender_min_memory_bytes=16 MiB, memory_trigger_ratio=5% × MemTotal)`（避免把只是常驻内存、CPU/IO 空闲的服务当成 offender）。
- 排序得分：`cpu_pct/100 + io_bps/50MiB + memory_current/256MiB`（内存触发时优先按 `memory.current` 降序，再按综合得分）。
- **动态 offender 数（不设数量上限，渐进增加成员 + 严重压力立即补齐）**（`dynamic_max_offenders=true` 默认）：不再按 CPU 核数设上限，也不受 `max_offenders` 限制；数量只由合格候选池与压力决定。进入保活时先只限制排序最靠前的 1 个非保护重负载 cgroup；只要压力持续，每 5 秒从候选中再选 1 个当前最重的非保护 cgroup 加入限制集合，直到没有更多合格候选。已加入的成员只要 cgroup 仍存在且未被保护，就不会因排名变化被替换（仅在 cgroup 消失/变为受保护时移除并补位），因此不会出现 3↔4↔5 的目标轮换。若检测到严重压力（内存 PSI some avg10 ≥50%、CPU PSI ≥80%、IO PSI ≥60%，或 MemAvailable < 触发阈值的一半），则进入保活时或压力突增当刻立即把当前所有合格非保护候选一次性全部加入，不再逐个等待。候选排序：优先限制（bulk）优先，内存触发时按 `memory.current` 降序，否则按综合得分降序；CPU 总配额与 offender 内存总预算在所有成员之间共享，成员越多单个上限越平滑。关闭开关则严格按 `max_offenders` 固定取前 K 个。
- **自身保护**：daemon 启动时读取 `/proc/self/cgroup`，自动把自身 cgroup（如 `/system.slice/vitalguard-rs.service`）加入分类器的 `protected_cgroups`，永不被选为 offender，并同样获得 `cpu.weight` 与动态 `memory.low`/`memory.min` 保护，确保它能及时施加和还原限制。
- 动作（按 cgroup v2 实际可用接口，写入前确保控制器沿祖先链启用并记录 subtree 原值）：
  - `cpu.weight` / `cpu.max`：不再按实测 CPU 比例给每个应用分配窄 `cpu.max` 配额（配额会导致任务在被限流时排队，PSI 记成 CPU 压力并反过来阻止释放，同时应用被压到 0.1–0.7 核而卡顿）。改为 **降低 offender 的 `cpu.weight` 到 10**（受保护 cgroup 为 10000、普通 100），在争用时按权重让出 CPU，空闲时仍可正常使用；`cpu.max` 只保留宽松的每应用硬上限 `allowed = max(cores - reserve_cpus=1, 0.5×cores)`（单应用时仍保留系统核），并在 journal 原值更严格时不放松；所有 `cpu.max`/`memory.high` 更新都允许在 journal 原值范围内双向调整，不再只在第一次收紧后卡死；
  - `memory.high`：**增长上限，不强制回收现有内存**：每个 offender 的上限为 `max(offender_memory_min_bytes=64 MiB, current + max(64 MiB, 25%×current))`，并且不超过 `max(offender_memory_ratio×MemTotal, current)`；绝不设置到当前 `memory.current` 以下，并在原值允许范围内随实际用量上调/下调；`memory.max`（若开启）按该上限乘以 `memory_max_ratio` 设置；
  - `memory.max`（默认关闭，`enable_memory_max=true` 时设为 `memory.high × memory_max_ratio(1.5)`，可能 OOM-kill 编译进程，仅作为极限保活手段）；
  - `io.max`（`apply_io_limits=true` 默认）：`rbps=50 MiB/s, wbps=20 MiB/s, riops=2000, wiops=1000`，保留其他设备行；无法启用 `io` 控制器时跳过并记录 debug 日志。
- 所有被修改文件（`cpu.weight`、`memory.low`、`memory.min`、`cpu.max`、`memory.high`、`memory.max`、`io.max`）与祖先 `cgroup.subtree_control` 原值均先写入 `/run/vitalguard-rs/survival-journal.json`（write-ahead，原子 rename）；释放、进程退出、下次启动 `recover()` 时还原。禁用控制器可能瞬时 `EBUSY`，释放时短重试，未完成的条目保留在 journal 并在后续 tick/退出/下次启动继续重试。

**高压持续期的聚合预算与目标稳定性（v0.2.1 增强）**

- **聚合预算（增长上限，不强制回收）**：内存压力下对 systemd 用户应用聚合 slice（如 `/user.slice/user-1000.slice/user@1000.service/app.slice`）设置 `memory.high` 和 `memory.swap.max`（`max(256MiB, MemTotal × aggregate_swap_cap_ratio)`，默认 0.15）。`memory.high` 初始为当前 app.slice 实际用量 + 头寸（`max(64MiB, 2% MemTotal)`），之后只随实际用量回落下移、不向上扩张，**始终不低于当前实际用量 + 头寸**；实际内存回收由叶子 offender 的 `memory.high`（取计算值与聚合公平份额中的更严格者）完成。这样可以限制整体继续增长和 swap 被单个应用耗尽，同时避免把整个 app.slice 压到远低于实时用量导致内核同步回收、所有桌面窗口（以及同在 app.slice 下的 `vitalguard-rs-gui`）一起卡死。
- **叶子公平分配**：聚合预算按 offender 当前 `memory.current` 比例 water-filling 计算公平份额；叶子实际的 `memory.high` 取公平份额与 `select_offenders` 按可用余量计算值的更严格者，确保聚合层只限制继续增长、实际回收仍由重负载叶子 offender 承担。
- **内存优先排序**：内存触发时，offender 先按 `memory.current` 降序排序，再按综合 CPU/IO/内存分数；`memory_trigger_ratio` 默认由 0.20 调整为 0.05（32 GiB 桌面上约 1.6 GiB 即可入选，避免 3.6 GiB 级 Steam 客户端被 6.4 GiB 门槛排除）。CPU 触发时仍按综合评分排序。
- **目标集合稳定**：offender 集合变化按集合（忽略顺序）比较，并设置 5 秒最小持有时间（旧 cgroup 全部仍存在时），避免 1 秒级 `targets_changed` 抖动；`AppliedSignature` 对 protection/offender/budget 排序后比较，顺序变化不再触发重复写入。
- 退出阶段仍保留迟滞 + 漏桶 calm + 分级释放：stage 1 仅撤销叶子 offender 上限（保留聚合预算与保护），stage 2 撤销保护性上限，最后才恢复聚合预算与保护值并进入 Idle。

**remote 编译压测结果（测试云主机，2 vCPU / 700 MiB，`make -j2`，额外受保护服务列入 protected）**

- 空载 MemAvailable ≈128–153 MiB；编译开始后约 7 s `MemAvailable` 跌破 128 MiB → 保活触发：
  `protect=ssh.service,systemd-logind.service,dbus.service,systemd-journald.service,example.service；offenders=compile session cpu.max=100000/100000 mem.high=64MiB`；
- 编译期间 10 次新建 SSH 连接探针 **10/10 成功**（中位 2.36 s、最大 2.81 s，与空载基线 ~2.5 s 无显著差异）；此前无保活对照组 SSH 失联约 2 分钟并触发 `sshd MaxStartups throttling`；
- 额外受保护的进程保持存活且状态正常；其受保护 cgroup 上只出现 `memory.low=16 MiB` 与 `cpu.weight=10000`，未被 `memory.high`/`cpu.max` 限额；
- 编译超时终止后约 1 s 释放并还原：`root/system/user.slice` 的 `subtree_control`、`cpu.weight/memory.low/cpu.max/memory.high` 全部恢复原值，journal 清空，无重入振荡。

## 5. 执行层

### 5.1 启用 `io` 控制器（真实模式前置）

cgroup v2 中，只有父 cgroup 的 `cgroup.subtree_control` 启用了 `io`，子 cgroup 才会出现 `io.max` 等接口文件。当前根 `subtree_control` 只有 `cpu memory pids`。

- 对目标路径的每个祖先（`/sys/fs/cgroup` 起，到目标 cgroup 的父级）检查 `cgroup.subtree_control`，若不含 `io` 且该 cgroup 的 `cgroup.controllers` 含 `io`，写入 `+io`（幂等）。
- 根 cgroup 没有进程，启用 `+io` 不违反 no-internal-process 约束；systemd 在给 unit 设置 IO 属性时也会做同样的事。
- 并发：systemd 可能同时修改 `subtree_control`；遇到 `EBUSY`/冲突时短暂重试一次；日志记录当前内容。
- **【待验证】** systemd 在后续 unit 操作中是否会撤销我们添加的 `io` 或清除外部写入的 `io.max`；若不安全，改用 `systemctl set-property --runtime`（D-Bus `SetUnitProperties`）作为写 `io.max` 的后端。
- dry-run 不执行本步骤。

### 5.2 整组限流（cgroupfs `io.max`）

- 文件格式（每设备一行）：

  ```
  253:0 rbps=41943040 wbps=20971520 riops=4000 wiops=2000
  ```

  取值 `max` 表示不限。写入时按行覆盖该设备的限制，其他设备行保持不变（需先读回、替换对应 `MAJ:MIN` 行、整体写回，或按内核支持的逐设备写入语义验证）。

- 流程：
  1. 读当前 `io.max` 完整内容，保存为 `original_io_max` 快照（含原本就存在的用户/systemd 配置）；
  2. 构造新内容（保留非目标设备行），写入；
  3. 回读校验（可选，确认写入生效）；
  4. 若写失败：尝试写回原内容，标记失败，记录错误。
- 释放：
  - 若 `original_io_max` 非空：写回原始内容；
  - 若原本为空（无任何限制）：对该设备写 `MAJ:MIN rbps=max wbps=max riops=max wiops=max`（或验证内核期望的空值恢复方式 **【待验证】**）；
  - 手动优先：同一目标同时有手动限制与自动限制时，期望状态采用手动限制；释放自动限制不会删除手动限制。journal 条目区分来源（`auto` / `manual`），原始快照在目标完全释放前一直保留。
- 只对叶子 cgroup 写，且必须通过 classifier 的 `ThrottleGroup` 检查。

### 5.3 进程级隔离（systemd 临时 scope，M4）

**场景**：重负载进程与关键进程在同一个叶子 cgroup（例如 Konsole 及其子进程编译任务共享 `app-org.kde.konsole@xxx.scope`，或浏览器主进程与网络服务同属一个 app scope）。整组限流会连累 UI 进程，因此只把重负载的**非关键 PID** 迁入专用临时 scope 再限流。

**systemd 接口（systemd 263，已通过 busctl introspect 确认存在）**：

- Manager：`StartTransientUnit(name, mode, properties, aux)`、`AttachProcessesToUnit(unit, subcgroup, pids)`、`SetUnitProperties(unit, runtime, properties)`、`GetUnitByPID(pid)`；
- Scope：`AttachProcesses(subcgroup, pids)`、`GetProcesses()`；
- Unit 属性：`IOAccounting`、`IOReadBandwidthMax`、`IOWriteBandwidthMax`、`IOReadIOPSMax`、`IOWriteIOPSMax`（`a(st)`：`major:minor → 字节/秒或 IOPS，u64::MAX 表示不限`）、`IOWeight`（BFQ 用，暂不使用）、`Description`、`PIDs` 等。

**流程**：

1. 选择目标 manager：进程 cgroup 位于 `/user.slice/...` 时优先该 uid 的 user manager（`/run/user/<uid>/bus`）；位于 `/system.slice/...` 或根下时使用 system manager。抽象为 `SystemdManager` trait，便于 mock 测试。
2. 确定要迁移的 PID 列表：仅选择 `IsolatePid` 类别的重负载**非关键** PID；不迁移关键进程；一次通常 1 个 PID，避免把整组进程迁空。若某 PID 是原 unit 的 MainPID 且原 cgroup 仅它一个进程 → 放弃迁移，退回"跳过并告警"（避免 systemd 将原 unit 判为空/停止）。
3. 创建临时 scope：名称如 `vitalguard-rs-throttle-<pid>-<rand>.scope`（在目标 manager 上唯一）。实现首选在 `StartTransientUnit` 中一次性带 `PIDs` 与 IO 限制属性（原子迁入并受限；**【待验证】** systemd 263 下 `PIDs` 属性行为），备选先带 `IOAccounting=yes` 创建空 scope 再 `AttachProcesses("", [pid])`。具体属性列表见 [architecture.md](architecture.md) 第 9 节。
4. 收紧：`SetUnitProperties(unit, runtime=true, [IO*Max...])`（或直接对 scope cgroup 写 `io.max`，但通过 systemd 设置更符合其管理）。
5. 释放：
   - 安全优先：**不 stop/kill scope**（stop 会杀掉进程）。先通过 `SetUnitProperties` 把所有 IO 上限设为 `u64::MAX`/`max` 解除限流；
   - 可选迁回：保存原 unit 名与原始 cgroup 路径；若原 unit 仍存在，用 `AttachProcessesToUnit(original_unit, "", [pid])` 迁回（**【待验证】** 对 user manager 的跨 unit 迁移及其副作用）；失败则保留在 scope 中直至进程退出（systemd 自动清理）；
   - 无论哪种方式，都要在 journal 中记录 scope 名、原 unit/原 cgroup 路径、PID/starttime，供崩溃恢复与 `status` 展示。
6. 释放策略默认 `return_on_release = false`（只解除限流、不迁回），等 M4 验证迁回的安全性后再决定是否开启。

**风险与约束**：

- 迁移 PID 会改变 systemd unit 的成员关系；若迁移了某个 scope 的全部进程，原 scope 会被判为空而停止（即使进程仍活着）。因此必须遵循第 2 步的"不迁空、不迁 MainPID"规则。
- root 通过 D-Bus 连接 `/run/user/<uid>/bus` 的权限需验证（dbus-broker 的 EXTERNAL 鉴权可能只接受 session uid）。若不可行：备选方案包括 (a) 仅对 system manager 管理的服务做 PID 隔离；(b) 以目标用户身份运行一个小 helper 调 user manager；(c) 回退为整组/跳过策略。这是 [roadmap.md](roadmap.md) 中的待讨论项。
- 迁移后进程的 cgroup 路径变化可能影响其他工具（如桌面环境的 app 生命周期管理）；因此只在必要时（混合 cgroup）使用，并记录清晰日志。

### 5.4 write-ahead journal 与崩溃恢复

> 本节对应架构中的 reconciler + state 模块；实现时以 [architecture.md](architecture.md) 第 8–10 节为准。

- 运行期日志文件：`/run/vitalguard-rs/survival-journal.json`（tmpfs；系统重启后 journal 消失，cgroup 限制也随重建消失，无需持久化到 `/var/lib`）。
- 内容（每条记录对应一个 `TargetKey`）：
  ```json
  {
    "version": 1,
    "daemon_start": 1700000000,
    "entries": [
      {
        "kind": "group_limit",
        "cgroup": "/system.slice/backup.service",
        "status": "applied",
        "source": "auto",
        "device_limits": { "253:0": { "rbps": 20971520, "wbps": 10485760, "riops": 4000, "wiops": 2000 } },
        "original_io_max": "253:0 rbps=max wbps=max riops=max wiops=max\n",
        "applied_at": 1700000001
      },
      {
        "kind": "pid_scope",
        "status": "pending",
        "unit": "vitalguard-rs-throttle-1234-ab12.scope",
        "manager": "system",
        "pid": 1234,
        "starttime": 987654,
        "original_unit": "app-org.kde.konsole@abc.scope",
        "original_cgroup": "/user.slice/.../app-org.kde.konsole@abc.scope",
        "source": "auto"
      }
    ]
  }
  ```
- **写入时机（write-ahead）**：
  1. 施加新限制**之前**先原子写入 `pending` 条目（含原始 `io.max` 原文或原 unit/cgroup 信息）；原子写入 = 临时文件 → `fsync` → `rename`。
  2. backend 操作成功并回读校验后，将条目更新为 `applied`。
  3. 上限变化时更新 `device_limits` / `applied_limits`，保留原始快照。
  4. 释放完成后删除条目。
  - 这样即便在"已记录原始值但限制尚未生效"时崩溃，下次恢复写回原始值也是幂等无害的。
- **启动恢复**：daemon 启动后、进入自动策略前扫描 journal：`group_limit` 尝试写回 `original_io_max`（若 cgroup 已不存在则直接清理）；`pid_scope` 尝试解除 scope 限流（scope 不存在则清理）。成功删除条目；失败保留并告警，`doctor` 与 `status` 可展示残留条目。
- **退出恢复**：`SIGTERM`/`SIGINT`/IPC `shutdown` 时协调器以空期望状态释放全部条目；panic 无法保证完成释放，主要依赖下次启动恢复兜底。
- **损坏处理**：journal 读取/解析失败时复制为 `survival-journal.json.corrupt` 并拒绝继续写入（真实模式启动失败），不自动删除原文件；提示人工用 `doctor` 检查，确认处理后方可再次启动。
- dry-run 不读写 journal，仅在内存中模拟。

## 6. 可选增强（默认关闭，M4 评估）

### 6.1 `io.latency` 内核侧延迟抢占

- 在关键/高优先级叶子 cgroup 上设置 `io.latency`（`MAJ:MIN target=<ms>`），当该组延迟超过目标时，`blk-iolatency` 节流延迟目标更宽松的 peer cgroup（队列深度节流 + 人工延迟注入），工作守恒。
- 延迟目标可按优先级类映射（如 `critical` 更小、`interactive` 次之、`normal`/`bulk` 更宽松或省略）；具体目标值待标定。
- **【待验证】** 在 `kyber` 下的实际效果与单位；peer 关系是否受 cgroup 层级（sibling）限制，跨 slice（`system.slice` 与 `user.slice`）能否相互保护；与外部 `io.max` 并用时的交互。若有效，可作为"高优先级 I/O 抢占"的内核侧第二道防线；若无效/有副作用，则放弃。
- 启用时同样走 journal 保存原值/恢复流程。

### 6.2 `io.weight` 与 `io.prio.class`（BFQ / ioprio 专用）

- 仅当设备调度器为 `bfq` 时可由配置开启：按优先级类权重写 `io.weight`（或 `io.bfq.weight`）实现比例共享；可选通过 `io.prio.class`（`blk-ioprio`：`promote-to-rt`、`restrict-to-be`、`idle`）提升/限制 bio 的 I/O 优先级类。
- 默认不使用，因为目标机器为 `kyber`，不识别 ioprio；未来若用户主动将调度器切为 BFQ，可按配置启用。

### 6.3 `vm.dirty_*` 调优

- 可选把 `vm.dirty_background_bytes` / `vm.dirty_bytes` 调小（如 64 MiB / 256 MiB）以缩短写回抖动窗口；需保存原值并在退出时恢复。
- 风险：全局影响所有写入方，可能降低吞吐；默认关闭，仅在集成测试证明有收益且用户显式开启时生效。也可以只提供文档建议而不自动修改。

## 7. 安全清单（实现与 Review 必查）

- [ ] 关键进程及其祖先 cgroup 不因 I/O 争用被动态限流（有单元测试覆盖）；仅允许被其优先级类显式配置的 `ceiling` 硬上限约束，且 ceiling 不得低于对应 floor/下限校验。
- [ ] 优先级受害者顺序严格从低到高，低优先级类未到 floor 前不得收紧更高优先级类（单元测试覆盖）；`critical`/受保护类永不被争用性收紧。
- [ ] 所有类（含高优先级）`ceiling` 硬上限始终生效；高优先级类超 ceiling 必须被截断并产生 `at-ceiling` 告警。
- [ ] 手动限制与自动限制来源区分，释放自动限制不误删手动限制。
- [ ] `dry-run` 路径无任何写操作（代码审查 + 测试断言）。
- [ ] 所有 `io.max` 修改前有原始快照；退出/启动恢复逻辑有测试。
- [ ] 不迁移关键 PID、不迁空原 cgroup、不 stop 含存活进程的临时 scope。
- [ ] 配置边界值校验：`psi_low < psi_high`、`floor <= initial`、`floor <= ceiling`、factor ∈ (0, 1)、间隔范围、优先级类引用存在且无环/唯一。
- [ ] 对 `/proc`、`/sys` 的解析均有异常输入测试。
- [ ] 日志不刷屏；错误信息包含 cgroup 路径、设备号、errno/原因与修复提示。
