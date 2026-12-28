# 安装、文件清单与卸载

本文说明 `vitalguard-rs` 各安装格式会放置哪些文件、运行时会产生哪些临时文件，以及如何彻底卸载和清理。

## 1. 安装包格式

由 `scripts/package.sh` 生成的产物（默认在 `dist/` 下）：

| 格式 | 文件示例 | 适用系统 | 安装方式 |
|---|---|---|---|
| Arch / pacman | `vitalguard-rs-0.2.1-17-x86_64.pkg.tar.zst` | Arch Linux、Manjaro 等 | `sudo pacman -U <文件>` |
| Debian / apt | `vitalguard-rs_0.2.1-17_amd64.deb` | Debian、Ubuntu、Linux Mint 等 | `sudo apt install ./<文件>` |
| RPM / yum / dnf | `vitalguard-rs-0.2.1-17.x86_64.rpm` | Fedora、RHEL、Rocky、Alma、openSUSE 等 | `sudo dnf install ./<文件>`（或 `sudo yum install ./<文件>`） |
| 普通二进制 | `vitalguard-rs-0.2.1-linux-x86_64.tar.gz` 与同名裸二进制 | 任意 Linux | 解压后直接运行，不写入系统目录 |
| GUI（Arch / pacman） | `vitalguard-rs-gui-0.2.1-17-x86_64.pkg.tar.zst` | Arch Linux、Manjaro 等 | `sudo pacman -U <文件>`，依赖 `vitalguard-rs` |
| GUI（Debian / apt） | `vitalguard-rs-gui_0.2.1-17_amd64.deb` | Debian、Ubuntu、Linux Mint 等 | `sudo apt install ./<文件>`，依赖 `vitalguard-rs` |
| GUI（普通二进制） | `vitalguard-rs-gui-0.2.1-linux-x86_64.tar.gz` 与同名裸二进制 | 任意 Linux | 解压后运行 `./scripts/install-desktop.sh` 可选注册图标/桌面入口 |

0.2.0 起，主仓库发布树在 `gui/` 目录同时包含 `vitalguard-rs-gui` 完整源码（独立 orphan 分支 `vitalguard-rs-gui` 同步维护，版本与主程序统一）。GUI 包依赖主程序包 `vitalguard-rs`，请一起安装；GUI 以当前普通用户身份运行，通过 Unix socket 与 daemon 通讯。

系统安装包（Arch / deb / rpm）会自动创建 `/etc/vitalguard-rs/` 并放入基础配置（`10-system.toml`、`20-desktop.toml`）；systemd unit 使用 `-c /etc/vitalguard-rs` 加载整个目录，因此后续在 `/etc/vitalguard-rs/` 下新增 `*.toml` 文件后重启服务即可生效，无需修改 unit。桌面通知由每个用户自己的 `~/.config/vitalguard-rs/setting.json` 控制（示例见 `config/setting.json.example`）；需要安装 `notify-send`（Arch：`libnotify`，Debian/Ubuntu：`libnotify-bin`，Fedora/RHEL：`libnotify`）和 `runuser`（`util-linux`），未安装或用户未创建 `setting.json` 时不发送通知，仅记录调试日志、不影响保活功能。

安装或升级完成时还会自动执行 `systemctl enable vitalguard-rs.service` 设置开机自启，并自动 `systemctl restart vitalguard-rs.service` 重启服务以加载新二进制（仅在 systemd 正在运行时执行；chroot/容器中会自动跳过；服务原本未运行时 `restart` 也会将其启动）。

安装完成后可直接检查状态：

```bash
systemctl status vitalguard-rs
```

卸载时包管理器脚本会停止并 disable 服务（Arch 的 `pre_remove`、deb 的 `prerm`、rpm 的 `%preun`）。

## 2. 安装后创建的文件

### 2.1 系统安装包（Arch / deb / rpm）放入的文件

| 路径 | 内容 | 说明 |
|---|---|---|
| `/usr/bin/vitalguard-rs` | 主程序 | 所有安装包相同 |
| `/etc/vitalguard-rs/10-system.toml` | 系统/SSH 链路的保护配置 | 标记为配置文件：Arch 使用 `backup`，deb 使用 `conffiles`，rpm 使用 `%config(noreplace)`；升级时不会覆盖用户修改 |
| `/etc/vitalguard-rs/20-desktop.toml` | 桌面程序保护配置 | 同上 |
| `/etc/vitalguard-rs/50-gui.toml` | 由 `vitalguard-rs-gui` 通过管理员认证（pkexec）+ daemon IPC 写入的逐程序规则（保护中 / 优先限制中 / 未设置）、全局保活强度预设与 `[survival]` 详细参数 | 首次在 GUI 保存时由 root daemon 创建/更新；修改后 daemon 热加载合并配置 |
| `/etc/vitalguard-rs/*.toml` | 守护进程加载的任意配置文件，可在 GUI“配置文件”页直接编辑，也可在“进程设置”页选择为进程规则的写入目标（均经 pkexec + root daemon 校验后原子写入，失败自动回滚） | 安装后存在基础文件；GUI 新建文件保存后立即热加载 |
| `/usr/share/vitalguard-rs/locales/en.toml` | 英文语言包 | 所有安装包相同 |
| `/usr/share/vitalguard-rs/locales/zh-CN.toml` | 简体中文语言包 | 所有安装包相同 |
| `/usr/lib/systemd/system/vitalguard-rs.service` | systemd 服务单元 | Arch 与 RPM 使用此路径 |
| `/lib/systemd/system/vitalguard-rs.service` | systemd 服务单元 | Debian / Ubuntu 使用此路径 |
| `/usr/share/doc/vitalguard-rs/README.md` | 项目说明 | 所有安装包相同 |
| `/usr/share/doc/vitalguard-rs/docs/*.md` | 完整项目文档（overview、install、design 等） | 所有安装包相同 |
| `/usr/share/doc/vitalguard-rs/LICENSE` | 许可证 | Debian 与 RPM 放此处 |
| `/usr/share/licenses/vitalguard-rs/LICENSE` | 许可证 | Arch 放此处 |

`/etc/vitalguard-rs/`、`/usr/share/vitalguard-rs/locales/`、`/usr/share/doc/vitalguard-rs/` 等目录会随文件一并创建。

### 2.1.1 GUI 安装包放入的文件

| 路径 | 内容 | 说明 |
|---|---|---|
| `/usr/bin/vitalguard-rs-gui` | Iced 桌面 GUI | 所有 GUI 安装包相同 |
| `/usr/share/applications/vitalguard-rs-gui.desktop` | 桌面入口 | 任务栏/应用菜单显示图标与启动项 |
| `/usr/share/icons/hicolor/{16..512}x{...}/apps/vitalguard-rs-gui.png` | 多尺寸应用图标 | 另含 `scalable/apps/vitalguard-rs-gui.svg` |
| `/usr/share/doc/vitalguard-rs-gui/README.md` | GUI 说明 | 许可证位于 `/usr/share/licenses/vitalguard-rs-gui/LICENSE`（Arch）或同目录（Debian） |

GUI 包不包含 systemd 服务；运行依赖主程序包提供的 `vitalguard-rs.service` 与 `/run/vitalguard-rs.sock`。

### 2.2 普通二进制压缩包内容

解压 `vitalguard-rs-<版本>-linux-<架构>.tar.gz` 后得到同名目录，包含：

- `vitalguard-rs`：可直接运行的程序；
- `config/10-system.toml`、`config/20-desktop.toml`、`config/README.md`：样例配置；
- `locales/en.toml`、`locales/zh-CN.toml`、`locales/README.md`：语言包；
- `vitalguard-rs.service`：可选的 systemd 服务文件；
- `docs/`：完整项目文档；
- `README.md`、`LICENSE`。

压缩包不会自动往系统目录写文件；在解压目录内运行时可直接找到 `locales/` 与 `config/`。单独提供的裸二进制文件 `vitalguard-rs-<版本>-linux-<架构>` 不带语言包（缺少中文语言包时会回退英文）。

### 2.3 运行时使用的文件与系统改动

这些内容不属于安装包文件，而是在运行过程中产生，卸载前应先停止服务：

| 路径/位置 | 用途 | 生命周期 |
|---|---|---|
| `/run/vitalguard-rs/` | 运行状态目录 | 重启后自动消失 |
| `/run/vitalguard-rs/survival-journal.json` | 保活模式写入前的原值记录（write-ahead journal） | 限制释放或服务退出时清空；异常退出时残留并在下次启动时用于恢复 |
| `/run/vitalguard-rs/survival-journal.json.corrupt` | journal 损坏或无法读取时的副本 | 仅在恢复失败时出现；daemon 会拒绝继续写入，需人工检查处理后清理 |
| `/run/vitalguard-rs.sock` | CLI 与后台进程通信的 socket | 规划中（当前版本尚未创建） |
| systemd journal | 服务日志（`journalctl -u vitalguard-rs`） | 由系统日志统一管理 |
| cgroup 控制文件 | 保活模式会临时写入 `cpu.weight`、`memory.low`、`memory.min`、`cpu.max`、`memory.high`、`memory.max`、`io.max` 以及祖先的 `cgroup.subtree_control` | 释放/退出时还原；具体位置由系统 cgroup 层级决定，不是普通文件 |

> 重要：**卸载前先停止服务**，让程序按 journal 还原所有 cgroup 修改。如果曾经强杀进程且未正常退出，建议先重启系统，或在确认 `/run/vitalguard-rs/survival-journal.json` 已被下次启动恢复处理后再卸载。

## 3. 彻底卸载与清除

### 3.1 停止并禁用服务

```bash
sudo systemctl disable --now vitalguard-rs 2>/dev/null || true
```

确认已停止：

```bash
systemctl status vitalguard-rs
```

### 3.2 卸载安装包

按当初的安装方式选一条执行：

```bash
# Arch Linux / Manjaro
sudo pacman -Rns vitalguard-rs

# Debian / Ubuntu
sudo apt purge vitalguard-rs

# Fedora / RHEL / Rocky / Alma / openSUSE
sudo dnf remove vitalguard-rs
# 旧系统可用：sudo yum remove vitalguard-rs
```

说明：

- `apt purge` 会同时删除 `conffiles` 中登记的 `/etc/vitalguard-rs/*.toml`；`pacman -Rns` 与 `dnf remove` 对修改过的配置文件可能保留 `.pacsave` / `.rpmsave` / `.rpmnew` 备份，需要继续执行 3.3 清理；
- 普通二进制版本没有包管理器记录，直接删除解压目录与裸二进制文件即可，例如 `rm -rf vitalguard-rs-0.2.1-linux-x86_64 vitalguard-rs-0.2.1-linux-x86_64.tar.gz`。

### 3.3 清理所有残留文件

无论使用哪种安装包，执行以下命令可清空全部配置、语言包、文档、服务文件与临时记录（如不存在会自动忽略）：

```bash
# 配置目录（含用户修改、备份文件及手动创建的 config.toml）
sudo rm -rf /etc/vitalguard-rs

# 语言包、文档与许可证
sudo rm -rf /usr/share/vitalguard-rs
sudo rm -rf /usr/share/doc/vitalguard-rs
sudo rm -rf /usr/share/licenses/vitalguard-rs

# systemd 服务文件（不同发行版路径不同）
sudo rm -f /usr/lib/systemd/system/vitalguard-rs.service
sudo rm -f /lib/systemd/system/vitalguard-rs.service

# 运行时目录与 socket 残留（含 survival-journal.json）
sudo rm -rf /run/vitalguard-rs /run/vitalguard-rs.sock

# 让 systemd 重新加载服务定义
sudo systemctl daemon-reload
```

### 3.4 验证已清理干净

```bash
systemctl status vitalguard-rs 2>&1 || true
ls -ld /etc/vitalguard-rs /usr/share/vitalguard-rs /usr/share/doc/vitalguard-rs \
       /usr/share/licenses/vitalguard-rs /run/vitalguard-rs 2>&1 || true
command -v vitalguard-rs || echo "vitalguard-rs not found in PATH"
```

期望结果是服务不存在、上述目录均提示“No such file or directory”、`vitalguard-rs` 不在 `PATH` 中。

### 3.5 关于日志

服务日志保存在 systemd journal 中（`journalctl -u vitalguard-rs`），卸载后不会再产生新日志。系统日志由 journald 统一管理，一般无需单独删除；如确实需要清理，请参考发行版的 journal 清理方式，避免影响其他服务的日志。
