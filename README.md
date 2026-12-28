# vitalguard-rs

vitalguard-rs 是一个 Linux 后台小工具：当电脑同时运行很多任务时，它会尽量让常用程序和远程连接保持顺畅，不让某个特别占资源的任务把整台电脑拖慢或卡死。

## 它解决什么问题

你在编译代码、备份文件、扫描磁盘或下载大量数据时，可能会遇到：

- 桌面突然卡住，鼠标和窗口反应变慢；
- 远程连接输入迟钝，甚至断开后连不上；
- 服务器上的管理页面或登录入口打不开。

vitalguard-rs 会在后台观察电脑的忙碌程度：发现某个任务占用过高时，暂时给它“降速”；压力过去后，自动恢复原样。同时，它会尽量保住远程登录、桌面窗口等你正在使用的功能。

## 主要特点

- **自动处理**：忙时自动限制，闲时自动恢复，不需要手动盯着。
- **限制通知**：进入保活限制/解除限制时通过桌面通知提醒当前用户；由每个用户的 `~/.config/vitalguard-rs/setting.json` 决定是否通知（依赖 `notify-send`/libnotify，示例见 `config/setting.json.example`）。
- **图形界面配置**：`vitalguard-rs-gui` 可通过 IPC 查看运行进程，在“进程设置”页点击“设置保护”（显示为保护中，永不限制）或“设置优先限制”（显示为优先限制中），并可选择写入任意配置文件（默认 `50-gui.toml`，也可直接编辑 `10-system.toml` 等基础配置中的保护名单），在独立“保活策略”页配置全局触发与限制力度预设与详细参数（触发阈值、聚合 `app.slice` 预算、平滑退出迟滞、限制强度、I/O 上限等），并可在“配置文件”页直接查看、新建、编辑任意 `.toml` 配置文件。保存时需要管理员密码认证（pkexec），由 root daemon 校验合并配置后原子写入并热加载（校验失败自动回滚），GUI 本身不直接写 `/etc`。GUI 源码位于发布树 [`gui/`](gui/) 目录（同时由独立 orphan 分支 `vitalguard-rs-gui` 维护，版本与主程序统一）。
- **保护名单自己定**：哪些程序需要保护，全部由你的配置文件决定，程序本身不预设。
- **改动可还原**：所有调整都会先记录，退出或异常重启后自动恢复。
- **先试后上**：提供“只看不做”的试运行模式，确认没问题再正式启用。
- **中英文界面**：自动跟随系统语言，也可以用 `--lang` 指定。
- **多种安装方式**：提供常见 Linux 发行版的安装包，也有解压即用的普通版本。

## 适合谁

- 在服务器上跑编译、备份、同步等任务，希望远程连接始终可用的用户；
- 桌面用户，希望在后台任务很重时窗口和输入仍然流畅；
- 希望保护名单、限制策略完全由自己掌控的用户。

## 当前状态

目前已经可以使用：环境检查、状态查看、试运行、后台保活（在资源紧张时保护关键服务并限制重负载任务）、配置文件组合加载、中英文语言包。更多功能（完整的读写限速、手动控制命令等）仍在开发中，详见 [docs/roadmap.md](docs/roadmap.md)。

## 运行要求

- 主流现代 Linux 发行版（Arch、Debian、Ubuntu、Fedora 等）；
- 日常查看状态不一定需要管理员权限，但启用后台保护需要管理员（root）权限。

## 安装

准备好安装包后，按系统选择对应命令（`*` 替换为实际文件名/版本）：

```bash
# Arch Linux / Manjaro（主程序 + 桌面 GUI）
sudo pacman -U vitalguard-rs-*.pkg.tar.zst vitalguard-rs-gui-*.pkg.tar.zst

# Debian / Ubuntu（主程序 + 桌面 GUI）
sudo apt install ./vitalguard-rs_*.deb ./vitalguard-rs-gui_*.deb

# Fedora / RHEL / Rocky / openSUSE
sudo dnf install ./vitalguard-rs-*.rpm

# 普通压缩包（解压后即可运行）
tar -xzf vitalguard-rs-*-linux-*.tar.gz
cd vitalguard-rs-*-linux-*
./vitalguard-rs --help
```

## 快速使用

```bash
# 1. 检查运行环境
vitalguard-rs doctor

# 2. 查看当前状态（只查看，不做修改）
vitalguard-rs status --dry-run

# 3. 试运行后台保护（只看不做，不会改动系统）
sudo vitalguard-rs -c /etc/vitalguard-rs/10-system.toml /etc/vitalguard-rs/20-desktop.toml daemon --foreground --dry-run

# 4. 系统安装包会在安装/升级时自动设为开机启动并 restart 服务；如需手动重启：
sudo systemctl restart vitalguard-rs
```

> 使用普通压缩包时，把第 3 步中的配置路径换成解压目录里的 `config/10-system.toml config/20-desktop.toml`，或在解压目录中直接运行 `./vitalguard-rs --help` 查看用法。

## 安装后有哪些文件

安装包会在系统里放置以下内容：

- 主程序：`/usr/bin/vitalguard-rs`
- 默认配置：`/etc/vitalguard-rs/10-system.toml`、`/etc/vitalguard-rs/20-desktop.toml`
- 语言包：`/usr/share/vitalguard-rs/locales/`
- 系统服务文件：`/usr/lib/systemd/system/vitalguard-rs.service`（Debian/Ubuntu 为 `/lib/systemd/system/`）
- 说明与许可证：`/usr/share/doc/vitalguard-rs/`、`/usr/share/licenses/vitalguard-rs/`

运行期间还会用到 `/run/vitalguard-rs/`（临时记录，重启后自动消失）。完整的文件列表、各安装包的差异以及彻底卸载/清除步骤见 [docs/install.md](docs/install.md)。

## 卸载

先停止后台保护，再卸载软件包，最后按需清理配置文件：

```bash
sudo systemctl disable --now vitalguard-rs

# 根据安装方式选择一行
sudo pacman -Rns vitalguard-rs        # Arch Linux / Manjaro
sudo apt purge vitalguard-rs          # Debian / Ubuntu
sudo dnf remove vitalguard-rs         # Fedora / RHEL / Rocky / openSUSE
```

完整清理命令（包括配置文件、语言包、服务文件和临时文件）见 [docs/install.md](docs/install.md)。

## 文档

- [docs/overview.md](docs/overview.md) —— 项目详细介绍：它是什么、怎么工作、能做什么、目前做到哪一步
- [docs/install.md](docs/install.md) —— 安装包内容、安装后创建的文件、彻底卸载与清理
- [docs/performance.md](docs/performance.md) —— 运行时的资源开销、评价与降低开销的方法
- [docs/architecture.md](docs/architecture.md) —— 程序结构与模块划分
- [docs/design.md](docs/design.md) —— 详细设计（监控、保护、限制与恢复）
- [docs/cli.md](docs/cli.md) —— 命令、配置项与系统服务说明
- [docs/development.md](docs/development.md) —— 开发、测试与打包
- [docs/roadmap.md](docs/roadmap.md) —— 后续计划

## 许可

Apache License 2.0，见 [LICENSE](LICENSE)。
