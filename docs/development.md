# 开发与测试

> 状态：设计稿。当前仓库只有 Cargo 骨架（`src/main.rs` 为占位），实现从 M0 开始。

## 1. 环境要求

- Rust 工具链（edition 2024 需要较新的 stable；`rustc --version` 确认），`cargo`、`rustfmt`、`clippy`。
- Linux + systemd + cgroup v2。开发机基线见 [README.md](README.md#环境事实目标机器基线)。
- **日常开发不需要 root**。只有真实写入 cgroup / 迁移进程的集成测试需要 root。
- 当前开发机没有免密 sudo；需要特权测试时由用户显式执行或授权。

## 2. 构建与基础检查

```bash
cd /path/to/vitalguard-rs

cargo build
cargo test
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

cargo run -- --help
cargo run -- doctor                 # 应报告环境状态；非 root 时权限项为失败但不 panic
cargo run -- daemon --foreground --dry-run
```

当前 `Cargo.toml` 仅有包定义，尚未引入依赖；选型见 [architecture.md](architecture.md#10-拟用依赖待最终确认)。如需离线构建，需提前 vendor 依赖并记录方式。

### 2.1 打包发布

使用 `scripts/package.sh` 构建安装包（默认输出到 `dist/`，并写入 `SHA256SUMS`）：

```bash
./scripts/package.sh all           # 尝试构建全部格式，缺失工具的格式跳过并提示
./scripts/package.sh arch          # Arch / pacman: .pkg.tar.zst（makepkg，不能以 root 运行）
./scripts/package.sh deb           # Debian / Ubuntu: .deb（dpkg-deb，或内置 ar+tar 回退）
./scripts/package.sh rpm           # Fedora / RHEL / OpenSUSE: .rpm（需要 rpmbuild）
./scripts/package.sh binary        # 独立二进制 + tar.gz（含 config/locales/systemd unit）
./scripts/package.sh all --version 0.1.3 --release 1 --no-build --output dist
```

- 版本默认取 `Cargo.toml` 的 `[package].version`，release 默认 `1`；可用 `--version` / `--release` 覆盖。
- 交叉编译可传 `--target <TRIPLE>`（需先自行准备目标工具链；包架构按 triple 前缀映射）。
- `arch` 需要 `makepkg`（`base-devel`，AUR 包规范）；`rpm` 需要 `rpmbuild`（Arch 安装 `rpm-tools`，Debian/Ubuntu 安装 `rpm`）；`deb` 优先用 `dpkg-deb`，没有时自动使用 `ar` + `tar` 生成兼容的 `.deb`。
- 安装内容：`/usr/bin/vitalguard-rs`、`/etc/vitalguard-rs/` 目录及基础配置 `10-system.toml` 与 `20-desktop.toml`（以配置文件方式安装，升级保留用户修改；systemd unit 以 `-c /etc/vitalguard-rs` 加载整个目录）、`/usr/share/vitalguard-rs/locales/{en,zh-CN}.toml`、systemd unit `vitalguard-rs.service`（Arch/RPM 在 `/usr/lib/systemd/system/`，Deb 在 `/lib/systemd/system/`）、README 与 LICENSE。
- 安装/升级脚本：Arch `.INSTALL`（`post_install`/`post_upgrade`）、deb `postinst`、rpm `%post` 会在 systemd 运行时自动 `systemctl enable vitalguard-rs.service`，并在服务已运行时 `restart`、未运行时 `start`；卸载脚本会停止并 disable 服务。
- 普通二进制（`binary` 目标）同时产出可直接运行的裸二进制文件和包含配置/语言包/unit 的 `vitalguard-rs-<version>-linux-<arch>.tar.gz`。
- 生成的包默认不签名；发布前用 `gpg`/`rpm --addsign`/`dpkg-sig` 等自行签名，并校验 `dist/SHA256SUMS`。

## 3. 无特权开发流程

1. **采集/解析单元测试**：把 `/proc/pressure/io`、`/proc/<pid>/io`、`/proc/<pid>/stat`、`/proc/<pid>/cgroup`、`io.max`、`io.stat`、`io.pressure` 的样本存为 `tests/fixtures/` 文本，喂给解析函数。
2. **策略模拟测试**：构造 `Snapshot` 序列（脚本化 PSI 曲线 + 对象速率），断言状态迁移、选择对象、收紧/释放动作；用注入的时间推进，不依赖真实时钟。
   - 必测：进入/退出防抖、收紧到 floor、冷却期再次高压、候选为空保持 Normal、手动限制不被自动释放、暂停/恢复。
3. **分类测试**：构造进程树与 cgroup 路径，断言关键进程、祖先、前缀边界（`/a/b` vs `/a/bc`）、混合 cgroup 的 `IsolatePid` 判定。
4. **dry-run 冒烟**：`cargo run -- daemon --foreground --dry-run --log-level debug`，人工确认日志动作合理且无任何写入（可 `strace -f -e trace=openat,write -o /tmp/io-guard.trace ...` 辅助检查没有对 `/sys/fs/cgroup` 的写打开）。
5. **IPC 测试**：用临时 socket 路径启动 daemon（dry-run）测试请求/响应；确保关闭/清理 socket 文件。
6. **systemd 模块测试**：D-Bus 客户端抽象为 trait；用 mock 测试创建 scope、设置属性、释放、失败回滚流程，不在普通单测中连接真实 systemd。

## 4. 特权集成测试（需要 root，显式执行）

> 这些测试会临时修改 cgroup 并制造磁盘负载。请只在可恢复的开发环境运行；结束后确认限制已还原、临时 cgroup/scope 已清理。

### 4.1 前置验证（只读 / 最小写入）

```bash
# 查看 cgroup 与 PSI
stat -fc %T /sys/fs/cgroup
cat /proc/pressure/io
cat /sys/fs/cgroup/cgroup.controllers
cat /sys/fs/cgroup/cgroup.subtree_control

# systemd D-Bus 接口（只读）
busctl introspect org.freedesktop.systemd1 /org/freedesktop/systemd1 | grep -E 'StartTransientUnit|AttachProcessesToUnit|SetUnitProperties'
```

**【待验证】关键假设清单**（M3/M4 逐项确认并回写文档）：

1. 在祖先链写入 `+io` 后，目标叶子 cgroup 出现 `io.max`；systemd 后续操作不会清除外部写入的 `io.max` 或撤销 `io`。
2. 向 `io.max` 写入 `MAJ:MIN rbps=... wbps=... riops=... wiops=...` 能实际降低该 cgroup 的吞吐；读回格式与恢复方式（原始为空时写 `max`）符合预期。
3. `/proc/<pid>/io` 的 `read_bytes`/`write_bytes` 能反映真实块层负载，且聚合后与 cgroup 速率一致。
4. `io.latency` 在 `kyber` 调度器下是否有效（可选增强）。
5. root 是否能连接 `/run/user/<uid>/bus` 并调用 user manager 的 `StartTransientUnit` / `AttachProcessesToUnit`；迁移 PID 后原 unit 的状态与迁回行为。
6. 临时 scope 创建时带 `PIDs` 属性与创建后 `AttachProcesses` 两种方式在 systemd 263 上的行为差异。

### 4.2 受控负载测试步骤（建议流程）

1. 在**磁盘文件系统**上创建受控负载文件（不要用 `/tmp` 若它是 tmpfs，否则写入只进内存、测不到块层；如 `/var/tmp/io-guard-test.bin`：`dd if=/dev/zero of=/var/tmp/io-guard-test.bin bs=1M count=64 oflag=direct`），放到独立 cgroup/scope 中（如临时 cgroup 或 `systemd-run --scope -p IOAccounting=yes --unit=io-guard-test-load ...`）。
2. 同时记录基线：`cat /proc/pressure/io`、`iostat -x 1`（若已安装）、桌面帧时间/输入延迟（可用 `ps`/`top` 的手感或合成器自带性能面板作粗略指标）。
3. 运行 `sudo vitalguard-rs daemon --foreground --dry-run` 观察策略是否会选中负载并给出合理上限。
4. 运行真实模式，重复负载，确认：进入 Active、`io.max` 生效、PSI 下降、UI 卡顿改善、负载结束后自动 Release 并恢复原 `io.max`。
5. 终止 daemon（SIGTERM 与 SIGKILL 各测一次），确认限制被还原（SIGKILL 依赖下次启动恢复）。
6. 清理临时文件与测试 cgroup/scope。

> 安全提醒：不要在生产数据库、正在编译的重要工程或不可中断的备份任务旁做压力测试；不要用关键进程 PID 做迁移实验；测试前记录原始 `io.max` 与 cgroup 层级以便手工恢复。

### 4.2.1 已实测记录（VM：Debian 13 / Linux 6.12.113 / virtio-blk `vda`）

在用户提供的测试虚拟机（内网地址略，8 vCPU / 7.7 GiB RAM，根文件系统 ext4 on `vda3`，scheduler `none`，`io` 已在 `cgroup.subtree_control` 启用）上验证：

- **整盘 vs 分区**：临时 cgroup 写 `254:3 wbps=...` 返回 `No such device`；写 `254:0`（`vda`）成功。M0 已据此在 `collector::disk::resolve_devices` 增加分区→整盘归一化；`doctor` 显示 `254:0 (vda, mounts=/, rotational)`。
- **读限流**：`dd if=/dev/vda of=/dev/null bs=1M count=256 iflag=direct`，`rbps=20971520` → `io.stat` 1 秒内 `rbytes` 约 20 MiB/s，进程持续存活（未限流时约秒级完成）。
- **写限流**：在 ext4 上 `dd if=/dev/zero of=/var/tmp/... bs=1M count=64 oflag=direct`：
  - 基线：64 MiB / 0.045 s ≈ 1.5 GB/s；
  - `wbps=20971520 wiops=1000`（整盘 `254:0`）：64 MiB / 3.15 s ≈ 21.5 MB/s（≈20 MiB/s），限流生效；
  - `io.stat` 的 `wbytes` 与 `/proc/<pid>/io` 的 `write_bytes` 在限流期间一致（1s 时均为 ~21 MiB）。
- **M0 工具**：`doctor`（root）全部通过（退出码 0），`status --dry-run`、`daemon --dry-run --once` 及 SIGINT 优雅退出正常；写负载期间 dry-run 正确显示 cgroup 写速率（~1.4 GiB/s）与 PSI 上升。
- **持续写饱和**（4 进程 × 3 轮 × 2 GiB，共 24 GiB / 9.01 s，`O_DIRECT`）：持续聚合吞吐 **2.66 GiB/s**；PSI `full avg10` 峰值 **46.8%**；4K `O_DIRECT` 读延迟基线 2–3 ms，饱和期间 **8–20 ms**。
- **混合读写负载（无保护基线）**：4 写进程（各 2×512 MiB）+ 4 读进程（各 1 GiB，不同偏移读 `/dev/vda`），共 8 GiB，2.6 s 完成；`io.stat` 精确记录 `rbytes=4 GiB / wbytes=4 GiB`；PSI `full avg10` 峰值约 17.9%；daemon dry-run 正确把 `/io-guard-load` 识别为可限流重负载（写 2.00 GiB/s、读 656 MiB/s）。
- **混合读写负载 + `io.max` 手动限流**（0.5 GiB 写 + 1 GiB 读，`rbps=100MiB/s wbps=80MiB/s`）：10.38 s 完成，`io.stat` 记录 `rbytes=1 GiB / wbytes=0.5 GiB`；daemon 观测到 `/io-guard-load` 被精确限制在 `r=100.00 MiB/s w=80.00 MiB/s`；4K 直接读延迟保持 **2–7 ms**。
- **关键发现（控制信号）**：上述限流实验中，设备远未饱和、4K 读延迟正常，但全局 `/proc/pressure/io` `full avg10` 从 3.35% 一路升到 **56.11%**——被 `blk-throttle` 阻塞的后台任务自身计入 I/O stall。设计已调整：进入 Active 用全局 PSI（`G`），Active/Releasing 的收紧与释放改用受保护 cgroup 的 `io.pressure` 最大值（`P`），详见 [design.md](design.md) 2.1 与 4.1。
- **进程归因注意**：混合负载结束后，daemon 日志中曾观察到 SSH 会话 scope 出现与负载等量的读/写速率（会话 shell 进程的 `/proc/<pid>/io` 计入了已结束子进程的 I/O 或其他记账），而 cgroup `io.stat` 归属正确（`/io-guard-load`）；M1/M3 应以 cgroup `io.stat` 作为限流对象的速率来源，`/proc/<pid>/io` 仅作进程级参考，并继续验证异步/子进程记账语义。
- **“内存未满但磁盘飙升”专项实验（云主机 测试云主机，无 vitalguard-rs）**：
  - 空闲 15 s：MemAvailable 145–158 MiB，`systemd-journald`/`jbd2/vda3`/后台服务周期写突发峰值 1.4 MB/s（261 IOPS），Dirty 1348→436 KiB；
  - `O_DIRECT` 128 MiB 写/读：各 0.50 s、约 268 MB/s、4k+ ops，MemAvailable/Cached/Dirty 基本不变；
  - 400×(64 KiB 写+fsync)：0.44 s、70.3 MB/s / 2674 write IOPS、平均 1.09 ms/op，Dirty≈32 KiB，MemAvailable≈151–153 MiB；
  - 缓冲写 32 MiB：Dirty 升至 16.7 MiB，MemAvailable 仍≈151–154 MiB，随后回写突发 34.6 MB/s / 577 IOPS；
  - 结论与原因分析见 [design.md](design.md) 1.3：O_DIRECT/fsync 绕过 page cache、dirty 阈值/定时 flusher 与内存是否耗尽无关、ext4 日志与后台服务定时写入、内核 `jbd2`/writeback 线程不可被 `io.max` 直接限流。
- **注意**：该 VM 的 `/tmp` 是 tmpfs（3.9 GiB），写 `/tmp` 不经过块设备，不能用于磁盘负载测试；负载文件应放在 `/var/tmp` 等磁盘文件系统上。
- **尚未验证**：systemd 后续操作是否清除外部 `io.max` / `io` 控制器配置；`io.latency` 在 `kyber`/`none` 下的效果；user manager bus 的 PID 迁移；`/proc/<pid>/io` 对异步 buffered writeback 的统计偏差（O_DIRECT 路径已验证一致）。

### 4.3 测试隔离约定

- 特权测试用 `#[ignore]` 并在运行时检查 `IO_GUARD_RS_PRIVILEGED_TESTS=1`，否则跳过并打印提示。
- 测试使用唯一命名的临时 cgroup/scope（带 `vitalguard-rs-test-` 前缀）和临时目录，`Drop`/收尾阶段清理；失败时也尽力清理。
- 任何测试不得针对真实用户会话的关键进程执行 PID 迁移；PID 迁移测试用测试脚本进程（如 `sleep`/`dd`）完成。

## 5. 调试与排障

| 场景 | 手段 |
|---|---|
| 策略是否符合预期 | `--dry-run --log-level debug`；策略单测回放固定快照序列 |
| 守护进程状态 | `vitalguard-rs status --json`；`journalctl -u vitalguard-rs -f` |
| 采集值异常 | 对照 `cat /proc/pressure/io`、`cat /proc/<pid>/io`、`cat /sys/fs/cgroup/<path>/io.max`（需先启用 io） |
| 写入失败 | 检查 errno（EACCES/ENOENT/EBUSY）、`cgroup.subtree_control` 各层是否含 `io`、目标 cgroup 是否仍存在 |
| 限制未生效 | 确认设备号正确、调度器/内核配置、是否写到了叶子 cgroup、`cat io.max` 回读 |
| PID 迁移异常 | `busctl --user tree org.freedesktop.systemd1`、`systemctl --user status <scope>`、`systemd-cgls` |
| journal 残留 | `vitalguard-rs doctor`、手工检查 `/run/vitalguard-rs/survival-journal.json`（损坏备份 `.json.corrupt`）与对应 cgroup 的 `io.max` |

常用命令：

```bash
RUST_LOG=debug cargo run -- daemon --foreground --dry-run
systemd-cgls --user | head -50
systemctl --user list-units --type=scope | head
cat /proc/pressure/io
```

## 6. 代码质量与提交

- 合并前必须通过：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。
- 新增策略阈值/配置字段：同步更新 `docs/cli.md`、默认值与测试；影响架构的改动同步更新 `docs/architecture.md` 或 `docs/design.md`。
- 新增依赖：在 PR/提交说明中写明用途，优先选择维护活跃、无 async runtime 的轻量 crate。
- 提交信息英文祈使句；一个提交聚焦一件事。不要提交 `target/`、临时 trace/测试文件。
- 遵循 [AGENTS.md](../AGENTS.md) 的全部不变量与安全规则。
