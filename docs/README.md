# vitalguard-rs 开发文档

> 保活卫士（`vitalguard-rs`）开发文档索引。当前为设计稿，随实现同步更新。

| 文档 | 内容 | 状态 |
|---|---|---|
| [overview.md](overview.md) | 项目介绍：背景、核心能力、已实现与规划中的功能、安全说明 | 已实现部分同步更新 |
| [install.md](install.md) | 安装包格式、安装后创建的文件、运行时文件、彻底卸载与清理 | 与打包脚本同步 |
| [performance.md](performance.md) | 常驻性能开销：实测数据、开销来源、评价与优化建议 | 与当前实现同步 |
| [architecture.md](architecture.md) | 总体架构、模块职责、数据流、运行时模型、目录结构 | 设计稿 |
| [design.md](design.md) | 详细设计：PSI 监控、分类保护、策略状态机、cgroup v2 执行、**多资源保活模式（4.4）**、systemd 进程隔离、安全回滚、可选增强 | 设计稿 + 保活 MVP 已实现 |
| [cli.md](cli.md) | CLI 命令、配置项、IPC 协议、systemd unit | 设计稿 |
| [development.md](development.md) | 开发环境、构建、测试、特权集成测试、调试与排障 | 设计稿 |
| [roadmap.md](roadmap.md) | M0–M4 里程碑、验收标准、待讨论的架构问题 | 设计稿 |

## 推荐阅读顺序

1. 先读仓库根目录 [README.md](../README.md) 了解项目概况。
2. [overview.md](overview.md)：完整了解项目目标、已实现能力与规划。
3. [install.md](install.md)：安装内容、文件清单与彻底卸载。
4. [architecture.md](architecture.md)：建立模块边界与数据流的整体印象。
5. [design.md](design.md)：理解为什么选 cgroup v2 `io.max`、如何保护关键进程、状态机如何避免抖动。
6. [cli.md](cli.md)：接口、配置和部署形态。
7. [performance.md](performance.md)：性能开销实测、评价与优化方向。
8. [development.md](development.md) 与 [roadmap.md](roadmap.md)：如何验证、打包与后续计划。

## 术语

| 术语 | 含义 |
|---|---|
| PSI | Pressure Stall Information，`/proc/pressure/io` 暴露的 I/O 压力指标 |
| 关键进程 | 受保护的前台/系统进程（合成器、面板、输入法等），名单可配置；默认归入 `critical` 优先级类 |
| 受保护 cgroup | 含关键进程的叶子 cgroup 或其祖先 cgroup，不因 I/O 争用被动态限流（仅可受其类显式 `ceiling` 约束） |
| 优先级类 | 有序类 `critical > interactive > normal > bulk`（可配置）；争用时低优先级类先被收紧 |
| `ceiling` | 优先级类的硬上限（含抢占上限），对高优先级类同样生效，防止失控程序独占设备 |
| 受保护类 | `critical` 与手动 `protect` 归入的类，不进入争用性动态限流受害者集合 |
| 叶子 cgroup | 实际承载进程的 cgroup（systemd 的 scope/service 通常就是叶子） |
| 重负载对象 | 在压力状态下 I/O 速率超过阈值的非关键进程或 cgroup |
| 临时 scope | 通过 systemd 创建、用于隔离单个重负载 PID 的 transient scope |
| 限流窗口 | 对某个对象施加 `io.max` 生效的时间段 |

## 环境事实（目标机器基线）

以下是在当前开发机（Arch Linux）上只读检查得到的结论，设计与排障时参考：

- systemd 263，`/sys/fs/cgroup` 为 `cgroup2fs`，PID 1 为 systemd。
- 根 cgroup `cgroup.controllers` 含 `io`，但 `cgroup.subtree_control` 只有 `cpu memory pids`；守护进程需要 root 权限沿路径启用 `+io`。
- 内核配置：`CONFIG_BLK_CGROUP=y`、`CONFIG_BLK_DEV_THROTTLING=y`、`CONFIG_BLK_CGROUP_IOLATENCY=y`、`CONFIG_BLK_CGROUP_IOCOST=y`、`CONFIG_IOSCHED_BFQ=y`。
- NVMe 磁盘当前调度器为 `kyber`（可选 `none mq-deadline kyber bfq`），因此 `ionice` / `io.weight` 不能作为主要手段。
- systemd 263 D-Bus 接口已确认存在：`StartTransientUnit`、`AttachProcessesToUnit`、`Scope.AttachProcesses`，以及 `IOReadBandwidthMax`、`IOWriteBandwidthMax`、`IOReadIOPSMax`、`IOWriteIOPSMax`、`IOWeight` 等属性。
- 开发机日常用户无免密 sudo，普通测试必须不依赖 root；真实限流测试需要显式授权执行。
