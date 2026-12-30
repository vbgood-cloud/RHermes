# RHermes — 终端 AI 编程 Agent（Rust）

DeepSeek API 驱动的终端 AI Agent，Context 折叠账本（可逆压缩）、并行工具调度、长期记忆与自主技能进化。

- **入口**: `src/lib.rs` 提供 `run_default_app()`（通用 TUI），对应 `src/main.rs`
- **部署**: 可移动模式 (`home/` 目录旁)，绿色部署
- **配置**: `config.toml`(非敏感) + `.env`(API Key)

## Commands

| 命令 | 说明 |
|------|------|
| `cargo build` | 编译 debug |
| `cargo build --release` | 编译 release |
| `cargo test` | 运行全部 873 个测试（871 单测 + 2 集成；另有 3 个 jev 测试需凭证默认忽略） |

### 应用命令

| 命令 | 说明 |
|------|------|
| `rhermes` | TUI 交互模式（`--resume` 恢复上次会话） |
| `rhermes init` | 初始化向导（API Key + 模型） |
| `rhermes config init/check/save` | 生成模板 / 检查完整性 / 保存带注释配置 |
| `rhermes gateway setup/start/stop/status` | 守护进程模式（`channel list/enable/disable` 管通道启停） |
| `rhermes mcp setup/list/remove/import` | MCP Server 管理 |
| `rhermes debug export [session-id]` | 导出调试报告 |
| `rhermes acp` | ACP Agent 模式（stdio JSON-RPC，被 Zed 等编辑器拉起；D26） |
| `rhermes secret set/list/remove` | Secrets 只写不读的密钥（.env → run_command 子进程环境变量） |

## Architecture

```
src/
├── lib.rs            库入口：CLI 定义 (clap) + 应用入口
├── main.rs           通用 bin（转发 run_default_app）
├── acp/              ACP Agent 模式 (D26: stdio JSON-RPC server / fs·terminal 代理 / 权限闸门 / mcpServers)
├── core/             基础设施
│   ├── config.rs     TOML + .env 配置加载
│   ├── context.rs    Context 折叠账本 (D23: prefix 冻结 + entries + FoldBlock 可逆折叠)
│   ├── context_fold.rs  FoldStore 持久化 (blocks.jsonl) + bcp 全局句柄
│   ├── session_scope.rs 会话作用域 (D26 P2: task-local workspace + Context + origin/approver/approval_gate_active)
│   ├── secrets.rs    Secrets 只写不读（.env 键值对 → run_command 子进程环境变量）
│   ├── archive.rs    上下文压缩事件归档 (compressions/YYYY-MM-DD.jsonl)
│   ├── tool_bootstrap.rs AI 自装工具目录 home/bin + 可选预装 uv/Node.js (D25)
│   ├── path.rs       PathManager (可移动模式)
│   ├── prefix_cache.rs  前缀缓存管理器 (DeepSeek prefix cache)
│   └── http_client.rs   代理感知 HTTP 客户端工厂
├── agent/            智能体逻辑
│   ├── session.rs    AgentSession (Agent Loop, TUI/Gateway 共用)
│   ├── router.rs     SessionRouter (按用户分流)
│   ├── memory.rs     长期记忆 (SQLite+FTS5 + scope 隔离 + 蒸馏入库 + 召回阈值)
│   ├── skill.rs      技能引擎 (Markdown 文件)
│   ├── curator.rs    技能生命周期管理 (active→stale→archived)
│   ├── repair.rs     Tool-Call 修复流水线 (flatten/scavenge/truncation/storm)
│   ├── guardrails.rs 护栏（风暴抑制）
│   ├── event_sink.rs EventSink 事件输出抽象 (TuiSink / ChannelSink)
│   └── task.rs       子 Agent 系统
├── api/              DeepSeek API 客户端 (同步/流式, 自动重试)
├── provider/         Provider Pool + 熔断器 + 粘性调度/加权轮询
├── tools/            工具系统（共 39 个内置工具）
│   ├── registry.rs   注册表 (内部可变 RwLock、克隆共享同一工具表、with_fallback 回退链) + Tool trait + 参数定义
│   ├── builtin.rs    内置工具实现 + kb_* 知识库工具
│   ├── bcp_tools.rs  上下文折叠四工具 (D23: compress/decompress/search_context/bcp_status)
│   ├── dispatcher.rs 并行调度器 (parallel-safe vs serial, 按 call_id 对齐) + 审批闸门/hooks 挂点
│   ├── approval.rs   审批分级（风险 4 档 + 按来源策略 + Approver/TuiApprover）
│   ├── hooks.rs      生命周期钩子（pre_tool_use / post_tool_use）
│   ├── office/       Excel(calamine+rust_xlsxwriter) / Word(docx-rs) / PPTX(zip+quick-xml)
│   ├── search/       多引擎搜索 (duckduckgo/searxng/baidu/bing/serper)
│   ├── liteparse.rs  文档解析 / 截图 / 复杂度检查
│   ├── wasm_plugin.rs  Wasm 插件工具 (run_plugin)
│   └── wasm_host_functions.rs  Extism host functions 权限网关
├── knowledge/        知识库学习系统 (SQLite store / 图谱 svg / bento 面板 / SM-2 间隔复习)
├── channel/          多通道: TUI / 微信 / 企微 / Telegram / QQ
├── mcp/              MCP 客户端 (JSON-RPC stdio/SSE/Direct；adapter.rs 热刷新 watch · tool_wrapper.rs 工具包装 + resources 工具)
├── plugin/           WASM 插件宿主 (extism) + skill.md 适配器；插件文件放仓库根 plugins/
├── scheduler/        Cron 定时任务调度器
├── gateway/          守护进程模式
├── judge/            Jev 判断层 (D18: 门面 + 客户端 + 类型；纯增益非硬依赖, 失败即回退)
├── tui/             ratatui 终端 UI
│   ├── mod.rs       主界面与事件循环（App 结构体 + run 主循环 + 会话 IO；其余拆到 types/commands/input/views/events）
│   ├── theme.rs     主题系统 (D27: Palette 26 token / 内置预设 / extends 加载 / 定向持久化)
│   ├── command_registry.rs  命令注册表 (D24: 30 项统一管理 + InputMode 状态机，含 Approval 审批弹窗模式)
│   ├── composer.rs  多行输入 composer (D24: 软折行/粘贴/历史)
│   ├── selection.rs 选择弹窗 (D24: /model use 提供商切换)
│   ├── transcript.rs 完整会话记录弹窗 (D24 P4: Ctrl+T 快照+完整工具输出)
│   ├── markdown.rs  Markdown 渲染 (pulldown-cmark)
│   └── render_cache.rs  渲染缓存 (D21)
├── debug.rs          调试日志缓冲区
└── init.rs           交互式初始化向导
```

## Conventions

- **注释**: 中文 `//!` 模块注释 + `//` 代码注释；段落分隔使用 `// ----...`
- **错误处理**: 自定义错误枚举 + `String`，使用 `map_err`/`map_err(|e| ...)` 转换
- **并行安全**: 工具通过 `parallel_safe()` 标记，dispatcher 据此分组调度
- **异步**: 全部 `tokio`；标准模式：`#[tokio::main]` + `async fn`
- **测试**: `#[cfg(test)] mod tests { ... }` 内联在文件底部；使用 `tempfile` 做 IO 测试
- **模块导出**: `mod.rs` 统一 `pub use` 重导出，模块内 `mod` 声明
- **数据目录**: 可移动模式 `home/`；所有路径通过 `PathManager` 获取
- **全局状态**: `tools::set_global_*()` 函数设置单例（config/skill_engine/display_config）；Context 全局句柄 `core::set_global_context()`（D23，供 bcp 四工具）
- **工具注册表**: 启动期用 `register` 链式注册；运行期热更新只走 `upsert`/`remove`（`ToolRegistry` 克隆共享同一张表，不要复制快照）；会话级覆盖用 `with_fallback(base)`（ACP）
- **性能**: 大文件只读头部/尾部；`read_file` 受 `max_chars` 限制；Context 超窗自动折叠（D23 软 nudge + 硬兜底）
- **临时诊断**: 诊断/探针脚本放系统临时目录（如 `%TEMP%`），**不放 `tests/`**——cargo 会把 `tests/` 下每个 `.rs` 编译为集成测试目标，临时文件的语法错误会阻断全量 `cargo test`
- **敏感凭证**: 任何 API Key/Secret 不写入仓库文件（含测试、示例、日志）；临时验证走环境变量 + 运行时读取，用完即弃

## Notes

<!-- 临时记录、待办、快速笔记放在这里 -->
- D17: 分层网络代理方案 — 详见 [`docs/decisions/D17-proxy.md`](docs/decisions/D17-proxy.md)
- D18: Jev 决策模型集成方案（判断层） — 详见 [`docs/decisions/D18-jev-judge.md`](docs/decisions/D18-jev-judge.md)
- D19: 企微机器人切换智能机器人长连接（stream 模式，免回调） — 详见 [`docs/decisions/D19-wecom-stream.md`](docs/decisions/D19-wecom-stream.md)
- D20: edu 传输层可插拔（可行性验证） — 详见 [`docs/decisions/D20-edu-transport-split.md`](docs/decisions/D20-edu-transport-split.md)
- D21: TUI 渲染层升级（ratatui 0.30 + pulldown-cmark + syntect + 渲染缓存） — 详见 [`docs/decisions/D21-tui-ratatui-030.md`](docs/decisions/D21-tui-ratatui-030.md)
- D22: Portable 可移动性收口（运行时路径全部锚定 exe 目录 + package_portable.ps1） — 详见 [`docs/decisions/D22-portable-exe-anchoring.md`](docs/decisions/D22-portable-exe-anchoring.md)
- D23: Context 折叠账本（billion-context 式可逆压缩：FoldBlock/四工具/混合触发/缓存计量） — 详见 [`docs/decisions/D23-context-fold.md`](docs/decisions/D23-context-fold.md)
- D24: TUI Codex CLI 化 P1–P5（命令注册表 / 多行 composer / 命令面板与选择弹窗 / transcript·footer·活计时 / 工具完整输出可诊断） — 详见 [`docs/decisions/D24-tui-codex-p123.md`](docs/decisions/D24-tui-codex-p123.md)
- D25: AI 自装工具目录与可选预装（`home/bin` + uv/Node.js；默认关闭，init 向导开启） — 详见 [`docs/decisions/D25-ai-tool-bootstrap.md`](docs/decisions/D25-ai-tool-bootstrap.md)
- D26: ACP Agent 模式（stdio JSON-RPC / fs·terminal 代理 / request_permission 闸门 / mcpServers） — 详见 [`docs/decisions/D26-acp-agent.md`](docs/decisions/D26-acp-agent.md)
- D27: TUI 主题系统（26 token 色板 / 4 套内置预设 / 自定义 `home/themes/*.toml` + extends / `/theme` 弹窗预览 / 只改单键的注释保留持久化） — 详见 [`docs/tui-themes.md`](docs/tui-themes.md)（设计稿在 `docs/superpowers/specs/2026-12-08-tui-theme-design.md`）

### 构建产物部署（每次编译后必须执行）

编译成功后（`cargo build --release`），把二进制拷贝到部署目录：

| 产物 | 部署目录 | 入口 |
|------|----------|------|
| `target/release/rhermes.exe` | `e:\ai\new\` | 通用模式 |

```bash
cd /e/lab/RHermes && cargo build --release
cp target/release/rhermes.exe /e/ai/new/
```

- 文件被占用时先 `taskkill //F //IM <进程名>.exe`（Windows 下 taskkill 用双斜杠语法——仅适用于 Git Bash；PowerShell 里用 `/F /IM` 或 `Stop-Process -Id <pid> -Force`）再拷贝
- `e:\ai\new\` 是独立的可移动模式部署（有 `config.toml` + `.env` + `home/`）
- 历史 `e:\ai\stu\`、`e:\ai\teacher\` 目录为旧版（v0.7.x 教育版）遗留部署，保留不动，不再更新
- codeg 接入：`integrations/codeg/`（uvx 转发器 `rhermes-acp`）随版本同步到 `e:\ai\new\acp-shim\`，codeg 侧注册步骤见其 README
