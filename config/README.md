# 配置文件目录

项目代码中不再内置任何默认进程名单或受保护 cgroup 名单；这些策略全部放在本目录的 TOML 配置文件中，按需组合加载。

| 文件 | 内容 |
|---|---|
| `10-system.toml` | 系统/会话基础进程、SSH/登录恢复通道关键进程；`[survival]` 默认保护 `ssh.service`、`systemd-logind.service`、`dbus.service`、`systemd-journald.service` |
| `20-desktop.toml` | 桌面合成器、面板、输入法的关键进程名单 |

## 多配置文件加载

CLI 支持 `-c` / `--config` 一次传入多个文件（按顺序合并）：

```bash
# 直接加载整个目录：自动展开其中 *.toml（非递归，按文件名升序；README.md 等被忽略）
vitalguard-rs -c config status --dry-run

# 一次指定多个文件（推荐，按需组合）
vitalguard-rs -c config/10-system.toml config/20-desktop.toml status --dry-run

# 文件与目录可以混合
vitalguard-rs -c config config/local-override.toml status --dry-run

# 也可以重复 -c
vitalguard-rs -c config/10-system.toml -c config/20-desktop.toml status --dry-run

# 真实保活模式
sudo vitalguard-rs -c config/10-system.toml config/20-desktop.toml daemon --foreground

# 不传 -c 时：若 /etc/vitalguard-rs/config.toml 存在则加载它；否则使用内置标量默认值（保护名单为空）
```

目录展开规则：只读取目录第一层的 `*.toml`（不递归子目录）；同一目录内按文件名字典序排序加载（因此 `10-system.toml` → `20-desktop.toml`），随后按 `-c` 参数整体顺序与其它文件/目录继续合并。目录中没有任何 `.toml` 文件会报错（退出码 2）。

## 合并规则

- **表（table）递归合并**：不同文件可以分别写 `[protection]`、`[survival]`、`[priority.classes.*]` 等节；
- **数组按顺序拼接（append）**：`critical_processes`、`protected_cgroups`、`exclude_cgroups`、`[[priority.rules]]` 等列表会依次追加，因此可以按“基础 + 桌面 + 面板”拆分多个文件；
- **标量后者覆盖前者（last wins）**：如 `interval_ms`、阈值等同名标量以后面文件为准；
- **目录**：`-c` 参数可为目录，展开为其中所有 `*.toml`（非递归、按文件名升序；忽略非 `.toml` 文件）；空目录（无 `.toml`）报错；可与文件混合/重复传入；
- 所有传入的文件都必须存在；合并后统一做完整校验，非法配置退出码 2。

## 安装到系统

可以只安装单个文件为 `/etc/vitalguard-rs/config.toml`，或安装本目录多个文件后通过 systemd 服务传多个 `-c` 参数，例如：

```ini
ExecStart=/usr/bin/vitalguard-rs -c /etc/vitalguard-rs/10-system.toml /etc/vitalguard-rs/20-desktop.toml daemon --foreground
```

完整配置项说明见 [docs/cli.md](../docs/cli.md)。
