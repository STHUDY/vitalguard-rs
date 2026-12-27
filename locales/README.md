# 语言包

每个 `<lang>.toml` 是一个语言包，包含 `[meta]` 与 `[strings]`（扁平键值对）。

## 语言选择顺序

1. 命令行 `--lang <LANG>`（如 `--lang zh-CN`、`--lang en`、`--lang auto`）
2. 配置 `[general].language`（默认 `"auto"`）
3. 系统环境变量：`LC_ALL` > `LC_MESSAGES` > `LANG`（如 `zh_CN.UTF-8` → `zh-CN`）
4. 兜底 `en`

## 语言包查找目录（按顺序）

1. `$VITALGUARD_LOCALE_DIR`
2. `/usr/share/vitalguard-rs/locales`
3. 可执行文件前缀下的 `share/vitalguard-rs/locales`
4. 当前工作目录 `locales/`
5. 仓库源码目录 `locales/`（开发时）

若请求的 `<lang>.toml` 不存在：依次尝试基础语言（`zh-TW` → `zh` → `zh-CN` → `en`），最终回退英文；缺失的单个键也会回退英文，再回退键名本身。

## 新增语言

1. 复制 `locales/en.toml` 为 `locales/<lang>.toml`（如 `ja.toml`、`zh-TW.toml`）；
2. 翻译 `[strings]` 中所有键，保持键名不变（单元测试会检查键集合与英文一致）；
3. 更新 `[meta]` 的 `language` / `name`；
4. 确保安装包把 `locales/*.toml` 安装到 `/usr/share/vitalguard-rs/locales/`。
