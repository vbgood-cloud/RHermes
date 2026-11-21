# D22: Portable 可移动性收口 — 运行时路径全部锚定 exe 目录

> 决策编号: D22
> 日期: 2026-11-21
> 状态: **已实施** — v0.8.2 之后，全链路可移动
> 前置: 无（横切修复，不改协议、不改配置格式）
> 代码: `src/lib.rs`、`src/core/path.rs`、`src/gateway/mod.rs`、`src/channel/wechat/mod.rs`、`src/tools/builtin.rs`、`src/agent/skill.rs`、`src/agent/session.rs`、`src/init.rs`、`scripts/package_portable.ps1`（新）

## 一、为什么改

项目主打「可移动绿色部署」（U 盘/任意目录），`PathManager` 早已按 `current_exe` 锚定 `home/`，
但审计发现 **9 处运行时路径仍相对进程 CWD 解析**。后果：从快捷方式、双击、或异目录终端启动时，
PID 文件、token、归档、日志、二维码会写散到任意目录；`rhermes init` 甚至把 config.toml 部署到 CWD。

| # | 缺陷 | 位置 |
|---|------|------|
| 1 | `rhermes.log` 相对 CWD 打开 | `src/lib.rs` init_logging |
| 2 | 缺 exe_dir 访问器与统一锚定入口 | `src/core/path.rs` |
| 3 | gateway pid_file/log_file 直接用 config 字符串 | `src/gateway/mod.rs` start/stop/status |
| 4 | wechat token_path 直接用 config 字符串 | `src/channel/wechat/mod.rs` load/save/clear |
| 5 | wasm plugins_dir（"plugins"）相对 CWD | `src/tools/builtin.rs` full_registry |
| 6 | `Config::load(Path::new(""))` 等效读 CWD | `src/agent/skill.rs:211` |
| 7 | 压缩归档写 `./compressions/` | `src/agent/session.rs` |
| 8 | init 向导 `PathManager::with_root(cwd)` 部署到 CWD | `src/init.rs:63-71` |
| 9 | 登录二维码写 CWD | `src/gateway/mod.rs`、`src/lib.rs`、wechat login_flow |

## 二、改了什么

### 2.1 核心机制：使用点锚定，配置保持相对值

**关键取舍**：不在 `Config::load` 时把相对路径解析成绝对——`config.save()` 会把绝对路径
烙进 config.toml，目录搬家即坏。统一改为**使用点锚定**：

```rust
// src/core/path.rs（新增）
pub fn exe_dir(&self) -> &Path                       // exe 所在目录
pub fn resolve_runtime_path(&self, path: &str) -> PathBuf
// 空串 → 空 PathBuf（调用方判空）；绝对路径原样；相对 → exe_dir.join(p)
```

所有消费 config 相对路径的位置统一 `PathManager::detect().resolve_runtime_path(&...)`。

### 2.2 日志（缺陷 1 + 栈溢出修复）

`lib.rs` 新增 `log_file_path()`（`<exe_dir>/rhermes.log`）。

**踩坑记录**：最初在 `init_logging` 的 writer 闭包里逐事件调用 `log_file_path()`，
而 `PathManager::detect()` 内有 `tracing::info!` → 形成事件→建writer→detect→新事件→建writer…
**无限互递归**，订阅器就绪后第一个事件即打爆 main 线程栈（release 直接栈溢出 0xC00000FD，
debug 因帧布局不同未复现）。修复：`init_logging` 在订阅器建立**之前**解析一次路径，
闭包只捕获 `PathBuf`。教训：**路径原语（detect）里不要埋 tracing 事件**。

### 2.3 各缺陷修复

- gateway start/stop/status：pid_file/log_file 经 `resolve_runtime_path` 锚定（start 原本就有
  `path_mgr`，stop/status 新增）；二维码写 `exe_dir/wechat_qrcode.<channel>.png`。
- wechat：load/save/clear token 锚定（save 补建父目录）；login_flow 二维码锚定。
- builtin.rs：`full_registry` 中 plugins_dir 一次解析，`load_plugins` 与 `init_plugin_router` 共用。
- skill.rs：`Config::load(detect().config_path())`，子 Agent 拿到与主进程一致的配置。
- session.rs：压缩归档目录 `Path::new(".")` → `detect().data_root()`（落 `home/compressions/`）。
- init.rs：向导部署 `PathManager::detect()`（config/home 落 exe 旁）；CWD 仅作 workspace 默认值。

### 2.4 打包脚本（scripts/package_portable.ps1）

产出 `dist/rhermes-portable/` + zip（exe 60MB 压缩后 ~26.5MB）：
rhermes.exe + config.template.toml + .env.example（占位 Key）+ vendor/simple（jieba 词典）+
README-PORTABLE.md（内嵌快速开始与可移动约定）。

**注意**：脚本必须带 **UTF-8 BOM**，否则 Windows PowerShell 5.1 按 GBK 解析中文注释直接语法错误；
here-string 一律用单引号（`@'...'@`）避开扩展与转义。

## 三、验证

- `cargo test --offline -j 1 --lib` → **300 passed, 0 failed**（含新增 test_resolve_runtime_path /
  test_exe_dir_accessor）。
- `cargo build --release --offline` → 通过；`--version`/`config check`/`gateway status` 全部正常退出。
- **异地 CWD 冒烟**（CWD=C:\Windows、exe 在临时便携包）：`--version` 正常；`rhermes.log` 精确落 exe 旁；
  gateway status 显示 PID/日志路径为便携包内路径；C:\Windows 与 C:\ 根目录零残留（C:\home 为 9 月历史遗留空目录）。
- 部署 e:\ai\new：TUI 自 C:\ 启动 6s 无 panic，日志锚定 `E:\ai\new\home`。

## 四、代价与未做项

- 代价：无运行时开销（detect 缓存于调用点局部）；`resolve_runtime_path` 每次调用做一次路径判断。
- 未做（有意保留）：TUI 读 CWD 的 AGENTS.md（有意读用户项目上下文，best-effort）；`debug export` /
  `config init -o` 的输出路径默认 CWD（用户显式命令）；mcp/import 与各 temp_dir 用法（约定允许）。
- CI release.yml 仍打裸 exe（CI 无 vendor 二进制），本地打包用脚本补齐 vendor。
- 补充（P0 修复批）：`detect()` 新增 `RHERMES_DATA_ROOT` 环境变量覆盖数据根（非空时生效，
  `exe_dir` 仍锚定 exe）——用于测试/集成隔离（兑现 tests/kb_e2e.rs 的既有隔离意图）。
  **部署注意**：生产环境不应设置该变量，否则数据根会切到该值而非 `exe_dir/home/`。
