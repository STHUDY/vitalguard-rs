# vitalguard-rs-gui

`vitalguard-rs-gui` 是 [vitalguard-rs](https://github.com/STHUDY/vitalguard-rs) 的独立桌面 GUI 分支，使用 Tauri 2 + Svelte + TypeScript + ECharts 构建。

## 与主程序的关系

- 本包是独立项目，**依赖 `vitalguard-rs` 主程序包**提供后台守护进程与遥测数据。
- GUI 以普通用户只读方式运行，不需要 root 权限。
- 通讯方式：通过 Unix domain stream socket（默认 `/run/vitalguard-rs.sock`）发送 JSON Lines 只读请求：
  - `{"cmd":"status"}`：当前运行状态、保活状态、已施加限制；
  - `{"cmd":"history","limit":8000}`：历史事件与周期采样（由守护进程保存在内存环形缓冲区）；
  - `{"cmd":"processes"}`：当前运行进程列表（pid/comm/exe/uid/cgroup/分类）；
  - `{"cmd":"set_protected_processes","processes":[...]}`：保存 GUI 管理的保活进程列表（仅允许 root 或活跃桌面会话用户；由 root daemon 校验后原子写入 `/etc/vitalguard-rs/50-gui.toml` 并热加载）；
  - `{"cmd":"ping"}`：协议/版本探测。
- 不通过只读共享文件通讯；daemon 在内存中维护当前状态与最近 20000 条历史记录，通过 socket 提供服务。
- 可通过环境变量覆盖 socket 路径用于开发调试：
  - `VITALGUARD_SOCKET`（默认 `/run/vitalguard-rs.sock`）

## 功能

- **总览**：保活状态（Idle/Active）、触发原因、CPU/内存/I/O PSI、可用内存、受压与保护对象数量；
- **当前限制**：查看已写入 cgroup 的控制文件、当前值、原始值，以及 offender、保护性上限、受保护 cgroup 名单；
- **保活进程**：查看运行中的进程并勾选/添加自定义匹配规则；保存后由 `vitalguard-rs` daemon 写入 `/etc/vitalguard-rs/50-gui.toml` 并热加载，GUI 不直接写系统配置；
- **历史记录**：ECharts 压力曲线、可用内存与限制数量趋势、保活/释放事件时间线，支持 15 分钟到全部时间范围切换；
- 自动刷新（状态 1 秒、历史 5 秒），守护进程离线或状态文件过期时给出提示。

## 构建

要求：

- Rust / Cargo；
- Node.js + npm；
- Linux 桌面构建依赖（Tauri 2）：`webkit2gtk-4.1`、`gtk3`、`libsoup3`（Arch：`pacman -S webkit2gtk-4.1 gtk3 libsoup3`）。

```bash
npm install
npm run check        # svelte-check 类型检查
npm run build        # 构建前端到 dist/
# 生成独立可执行文件（必须启用 custom-protocol 以嵌入前端资源）
cargo build --release --manifest-path src-tauri/Cargo.toml --features custom-protocol
# 或一步完成：
npm run build:app
```

> 重要：生产二进制必须带 `--features custom-protocol` 构建；否则 Tauri 会尝试连接开发服务器 `http://127.0.0.1:1420`，出现 `Could not connect to 127.0.0.1: Connection refused`。

开发模式：

```bash
npm run dev
# 另一个终端（开发模式不启用 custom-protocol，加载 devUrl）：
cargo run --manifest-path src-tauri/Cargo.toml
```

生成的二进制位于 `src-tauri/target/release/vitalguard-rs-gui`。

## 许可

Apache License 2.0，见 [LICENSE](LICENSE)。

## Wayland / 性能排障

GUI 基于 Tauri 2 + WebKitGTK，默认跟随系统的 `GDK_BACKEND`（KDE Wayland 下通常优先 Wayland）。如果出现界面卡顿、花屏或 `GTK failed to initialize GL` 警告，可以尝试以下启动方式：

```bash
# 禁用 WebKit DMABUF 渲染（NVIDIA + Wayland 上常见卡顿/白屏问题）
WEBKIT_DISABLE_DMABUF_RENDERER=1 ./vitalguard-rs-gui

# 或改用 XWayland
GDK_BACKEND=x11 ./vitalguard-rs-gui

# 仍卡顿时强制禁用 WebKit 合成加速
WEBKIT_DISABLE_COMPOSITING_MODE=1 ./vitalguard-rs-gui
```

界面侧已移除开销较高的实时毛玻璃（backdrop-filter），并且只在对应页面可见时轮询历史/进程列表。
