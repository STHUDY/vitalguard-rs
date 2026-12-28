# vitalguard-rs-gui

`vitalguard-rs-gui` 是 [vitalguard-rs](https://github.com/STHUDY/vitalguard-rs) 的独立桌面 GUI 分支，使用 Tauri 2 + Svelte + TypeScript + ECharts 构建。

## 与主程序的关系

- 本包是独立项目，**依赖 `vitalguard-rs` 主程序包**提供后台守护进程与遥测数据。
- GUI 以普通用户只读方式运行，不需要 root 权限。
- 数据来源：
  - `/run/vitalguard-rs/status.json`：当前运行状态、保活状态、已施加限制（由 `vitalguard-rs` daemon 写入）；
  - `/var/lib/vitalguard-rs/history.jsonl`：历史事件与周期采样（由 `vitalguard-rs` daemon 追加）。
- 可通过环境变量覆盖路径用于开发调试：
  - `VITALGUARD_STATE_DIR`（默认 `/run/vitalguard-rs`）
  - `VITALGUARD_HISTORY_PATH`（默认 `/var/lib/vitalguard-rs/history.jsonl`）

## 功能

- **总览**：保活状态（Idle/Active）、触发原因、CPU/内存/I/O PSI、可用内存、受压与保护对象数量；
- **当前限制**：查看已写入 cgroup 的控制文件、当前值、原始值，以及 offender、保护性上限、受保护 cgroup 名单；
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
cargo build --manifest-path src-tauri/Cargo.toml --release
```

开发模式：

```bash
npm run dev
# 另一个终端：
cargo run --manifest-path src-tauri/Cargo.toml
```

生成的二进制位于 `src-tauri/target/release/vitalguard-rs-gui`。

## 许可

Apache License 2.0，见 [LICENSE](LICENSE)。
