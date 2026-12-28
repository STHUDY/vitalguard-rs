# vitalguard-rs-gui

`vitalguard-rs-gui` 是 [vitalguard-rs](https://github.com/STHUDY/vitalguard-rs) 的独立桌面 GUI 分支，使用 **Rust + Iced 0.14** 构建，不依赖 WebKitGTK、Node.js 或前端构建链。默认通过 Vulkan 使用 GPU 渲染以获得流畅滚动，Vulkan 不可用时自动回退到 tiny-skia 纯软件渲染。

## 与主程序的关系

- 本包是独立项目，**依赖 `vitalguard-rs` 主程序包**提供后台守护进程与 IPC 服务。
- GUI 以普通用户只读/受限控制方式运行，不需要 root 权限。
- 通讯方式：Unix domain stream socket（默认 `/run/vitalguard-rs.sock`），JSON Lines：
  - `{"cmd":"status"}`：当前运行状态、保活状态、已施加限制；
  - `{"cmd":"history","limit":4000}`：历史事件与周期采样；
  - `{"cmd":"processes"}`：当前运行进程列表；
  - `{"cmd":"set_protected_processes","processes":[...]}`：保存 GUI 管理的保活进程（仅 root 或活跃桌面会话用户允许；由 root daemon 校验后写入 `/etc/vitalguard-rs/50-gui.toml` 并热加载）；
  - `{"cmd":"ping"}`。
- 不通过只读共享文件通讯。
- 可通过环境变量 `VITALGUARD_SOCKET` 覆盖 socket 路径。

## 功能

- **总览**：保活状态、触发原因、CPU/内存/I/O PSI、可用内存、受压与保护对象数量、最近事件；
- **当前限制**：已施加的 cgroup 控制文件、当前值、原始值、offender、保护性上限、受保护 cgroup 名单；
- **保活进程**：运行进程按 comm 聚合展示，支持搜索、勾选、自定义匹配规则、保存并热加载；
- **历史记录**：自绘 PSI 压力曲线、可用内存趋势、保活/释放事件时间线，支持 15 分钟到全部时间范围切换；
- **自定义标题栏**：无边框窗口，系统标题栏由应用顶部导航栏替代，支持拖拽移动、双击最大化及最小化/最大化/关闭按钮，右下角可拖拽调整大小；
- **通知设置**：以当前用户身份读写 `~/.config/vitalguard-rs/setting.json`，配置总开关、桌面通知、进入保活/退出还原通知；保存时保留其它未知字段，并支持重新读取；
- 仅当对应页面可见时轮询历史/进程数据（10 秒），状态每秒刷新；中文界面自动加载系统 CJK 字体。

## 图标与桌面集成

图标位于 `assets/`（`icon.svg`、`icon.png` 及 16–256px 各尺寸 PNG）；GUI 启动时会把 256×256 RGBA 图标设置为窗口图标，并设置 Wayland `application_id` / X11 `WM_CLASS` 为 `vitalguard-rs-gui`。

在 Wayland/KDE 等桌面中，任务栏图标需要通过 `.desktop` 文件和图标主题匹配。安装到当前用户的 `~/.local/share`（不需要 root）：

```bash
./scripts/install-desktop.sh /home/sthudy/Project/Rust/vitalguard-rs/dist/vitalguard-rs-gui
```

脚本会把各尺寸图标安装到 `~/.local/share/icons/hicolor/.../apps/vitalguard-rs-gui.*`，并生成 `~/.local/share/applications/vitalguard-rs-gui.desktop`，之后任务栏、应用菜单和窗口切换器都会显示图标。

## 打包与发布

```bash
./scripts/package.sh arch deb binary
```

产物输出到 `dist/`：

- `vitalguard-rs-gui-<version>-<release>-x86_64.pkg.tar.zst`（Arch / pacman，依赖 `vitalguard-rs`）
- `vitalguard-rs-gui_<version>-<release>_amd64.deb`（Debian / Ubuntu，依赖 `vitalguard-rs`）
- `vitalguard-rs-gui-<version>-linux-x86_64` 与 `.tar.gz`（裸二进制 + 图标/桌面入口/安装脚本）
- `SHA256SUMS`

## 构建

要求：

- Rust stable（edition 2024，需要 Rust 1.88+）
- Linux 桌面环境（Wayland 或 X11；Iced 默认启用两者）
- 推荐可用的 Vulkan 驱动（NVIDIA/AMD/Intel）；若 Vulkan 不可用会自动回退到 tiny-skia 纯 CPU 渲染，不需要 OpenGL/EGL

```bash
cargo build --release
```

生成二进制：`target/release/vitalguard-rs-gui`，直接以普通用户运行：

```bash
./target/release/vitalguard-rs-gui
```

> 相比之前的 Tauri/WebKitGTK 版本，Iced 为原生 Rust 窗口应用，不使用 WebKit 浏览器内核。程序启动时会把 wgpu 后端限定为 Vulkan，避开 Wayland 无 EGL 环境下的 `khronos-egl` panic；Vulkan 初始化失败时由 Iced 自动回退到 tiny-skia 软件渲染。

## 许可

Apache License 2.0，见 [LICENSE](LICENSE)。
