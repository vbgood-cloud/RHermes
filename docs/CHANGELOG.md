# CHANGELOG

## Unreleased

### 合并
- **并入 master 的 TUI 评测修复（2026-12-29 `40c88ac`）**：`fca4302`（视口吞消息 / `/new` 重置模型 / 命令补全与拦截）经 merge commit 合入本分支，冲突 7 个全为文档统计行（代码 `src/tui/*` 与 `src/tools/*` 无交集，自动合并）；合并后 `cargo test` 796 passed / 3 ignored、零警告，统计按实测重算（119 文件 / 63,946 行 / 39 内置工具）。
- **三线合并（2026-12-28）**：`sophisticated-marlin`（审批分级 / hooks / Secrets / 记忆改造 / TUI 排队+审批弹窗+Side Chat / S1 注入修复）先后合并 `master`（Office 与截图写入原子替换）与 `minimum-beetle`（builtin/tui 拆分、毒锁恢复、thiserror、依赖收敛），均为 merge commit、未改写历史。冲突 10 个：合并 master 时 7 个文档计数（AGENTS / CLAUDE / FEATURES / README / architecture / codegraph.{md,json}，取本线数值后统一重算）+ 合并 minimum-beetle 时 `README.md`（两线未发布亮点并列）与 `tools/builtin.rs`、`tui/mod.rs`（以拆分结构为准，本线逻辑逐块移植进 11 个工具域模块 / 6 个 TUI 域模块）。合并后 `cargo test` 760 passed / 3 ignored（本线 750 + master 10；minimum-beetle 为纯重构、测试数不变），`cargo build --all-targets` 零警告；`docs/codegraph.{md,json}` 重新生成（118 文件 / 61,225 行）。

### 重构
- **工程重构专项（2026-12-27，五连，纯机械零行为变化）**：来自全库质量分析的改进清单，每项独立 commit，均验证 `cargo test` 696 passed / 3 ignored 与基线逐字一致、`cargo build --all-targets` 零警告：
  - `refactor(tools) a659082` — `tools/builtin.rs`（5461 行）拆为 11 个域模块（security / workspace / fs / exec / web / delegate / skill_tools / memory / kb / run_plugin / registry_ext）+ 35 行 re-export shim，1582 行测试整块搬至 `builtin_tests.rs`；mod 声明置于 `tools/mod.rs`（Rust 文件模块解析限制），对外 API 不变（`pub use builtin::*` 保留）；方法体逐行保真校验。
  - `fix(core) bdab5c4` — 毒锁恢复：新增 `src/core/lock.rs`（`lock_recover` / `read_recover` / `write_recover`，`.unwrap_or_else(|e| e.into_inner())` 模式），替换 32 处非测试 `.lock()/.read()/.write().unwrap()`（含 3 处多行格式勘察遗漏）；毒锁恢复取舍：持锁线程 panic 后数据可能中间态，长驻 Gateway 进程存活优先于数据一致性。剩余匹配经 `#[cfg(test)]` 块边界配对逐处核实全在测试内；tokio 异步锁（无毒化概念）不动。消除 Gateway/微信渠道连锁 panic 失联这一最大风险点。
  - `refactor(errors) 307f73f` — 12 个手写错误枚举（ValidationError / MemoryError / SkillError / ApiError / QqError / TgError / ConfigError / DebugError / JudgeError / McpError / PluginError / ToolError / SearchError）迁 thiserror 2，净删 103 行样板；文案快照比对逐字节一致（58 处测试直接断言错误文案全绿即证）；新增 `src/channel/error.rs` `ChannelError`（Send / Telegram(transparent) / Qq(transparent)），Channel trait `send_message / send_formatted / send_typing` 边界摆脱裸 `String`，6 个实现适配、上层 24 处调用点零改动。内层约 123 处 `Result<_, String>` 叶子 helper 有意保留（边界已类型化）。
  - `refactor(tui) 3860e9b` — `tui/mod.rs`（5150 行）拆为 types / commands / input / views / events + mod_tests（1499 行测试整块搬移），mod.rs 保留 App 结构体 + run 主循环 + 会话 IO（813 行）；19 个方法提升 `pub(super)`，字段零改动；66 个方法块逐行保真校验；外部路径 `tui::App / Message / Role / render_ascii_qr` 不变。
  - `chore(deps) 3ff34bf` — 删除死依赖 argon2（全库零调用，Cargo.lock 连带 -4 包）；移除 walkdir 直接依赖（Glob 工具改用 `ignore::WalkBuilder`，hidden/git_ignore/ignore/parents 全关保持「不过滤任何文件」语义；walkdir 因 ignore / syntect 间接依赖仍在依赖树）。ureq（Wasm host 同步 HTTP 设计取舍）、chrono+time 双库、blocking（ACP Unblock）、pdf-extract（无纯 Rust 替代）经评估有意保留。
  - 同步更新 README「项目状态」统计（96 文件 / 57,317 行 → 116 文件 / 57,497 行）与「近期亮点」。

### 新增
- **安装/初始化可逆（2026-12-29）**：新增 `src/install_ops.rs` 统一处理「覆盖前备份 / dry-run / 卸载」。
  - `rhermes init --dry-run`：只打印将写入的 `config.toml` / `.env` 与备份目标，不进入向导、不联网、不落盘（退出码 0）；`rhermes init --uninstall [--dry-run]`：只删生成器产出——`config.toml` 必须带「# RHermes 配置文件」头部，`.env` 仅在所有键都属于 RHermes 管理集合时删除（含用户 `secret set` 的自有键就保留），数据目录（记忆/技能/会话）一律保留。
  - 覆盖前自动备份：`init`（config.toml + .env）、`config save`、`mcp import`、`mcp setup`、`mcp remove` 写之前备份到 `<path>.bak`，占用则 `.bak.1` / `.bak.2` …，输出里说明备份路径。
  - `rhermes mcp import <file> --dry-run`：只打印将导入/覆盖/跳过的 Server 与备份目标；`rhermes mcp remove <name> --dry-run`：只打印将删除的条目（删除只移除指定 Server，不碰其它条目）。
  - 默认行为不变（不传 flag 原样执行）；新增 8 项单测（备份路径序列 / 备份保留旧内容 / 卸载只删自家文件 / 卸载 dry-run 不删 / init 写入计划 / mcp import dry-run 不落盘 / 覆盖前备份 / remove 只删目标）。
- **web_fetch 结构化摘要 + `section` 取节 + 页面缓存（2026-12-29）**：HTML 不再整页塞给模型——默认返回「标题 / 总字符数 / H1–H3 大纲（编号 + 标题 + 该节字符数）/ 开头正文（总预算 3800 字符）/ 取节提示」，新增 `section=<n>` 参数取某节全文（仍按 max_chars 截断，越界报「section 越界：共 N 节（1..N）」）。解析结果按 URL 缓存（TTL 1 小时 / LRU 32 条），二次取节或重复抓同页不再下载。`<untrusted>` 包裹、SSRF/重定向校验、超时与错误文案、非 HTML 行为保持不变；解析/大纲/摘要/缓存均为纯函数并有 5 项单测。
- **`rhermes mcp serve`：RHermes 作为 MCP server（2026-12-29）**：stdio JSON-RPC 2.0（一行一条消息），支持 `initialize` / `notifications/initialized` / `ping` / `tools/list` / `tools/call`，未知方法 `-32601`、坏 JSON `-32700`。只暴露只读白名单（`read_file` / `search_content` / `glob` / `web_search` / `web_fetch` / `get_current_time` / `skill_list` / `kb_list`），**不含** run_command / run_commands / write_file / 插件等写或执行工具；`inputSchema` 由现有 `ParamDef` 转 JSON Schema。5 项进程内 handler 测试 + 真实进程冒烟（initialize / tools/list）。客户端配置：`{"mcpServers":{"rhermes":{"command":"rhermes","args":["mcp","serve"]}}}`。
- **run_commands 批量命令工具（2026-12-29，内置工具 38 → 39）**：`commands` 支持字符串数组或 `{cmd, timeout}` 对象，默认并行 4 条（`parallel: false` 可串行），返回 JSON：每条 `index` / `exit_code` / `duration_ms` / `truncated` / `output`（输出保留末尾 1800 字符 + 截断标记）。任一条命令先过 `check_command_security` / `check_command_hard`，被拒则整批拒绝；工具本身在 approval 分级表中为 Exec 档，进入 `批量命令` 关键词组。描述里明确「并行、互不保证顺序与隔离」。
- **run_command 可选常驻 shell（`[agent] persistent_shell`，默认 false）**：开启后进程内保留一个 shell（Windows `cmd.exe /V:ON /Q /D /K`，Unix `sh`），命令以 sentinel 收尾取退出码（`!ERRORLEVEL!` / `$?`），连续命令共享 cwd/环境变量；超时或 shell 异常退出会杀掉进程树并自动重建。语义差异：stderr 合并进 stdout、内置快路径停用（cwd 由 shell 解释）。默认关闭时行为与之前完全一致。
- **run_command 内置快路径（极简只读命令）**：`pwd` / `echo ...` / `cat <单文件>` 在「无 shell 元字符 + 参数形态简单」时进程内直接实现（受保护文件如 `.env` 直接拒绝、路径走工作区边界校验）；其余一律回落真 shell。带管道、重定向、变量展开等元字符的命令绝不走快路径。
- **read_file 文件内容 LRU 缓存（2026-12-29）**：进程内缓存 key = (解析后绝对路径, mtime, 文件大小)，上限 64 条 / 8MB（超出按 LRU 淘汰，超预算文件不缓存）；文件改动（mtime/size 变）自然失效，`write_file` 成功后主动失效对应路径。read_file 的参数、输出、错误文案与 head/tail/range 语义不变；新增 `file_cache_stats()` / `clear_file_cache()` 测试辅助与前缀缓存无关的 3 项单测（命中 / 改动后失效 / 写后读）。
- **TUI 运行中提交改为排队（Steer 排队，2026-12-27 `643b984`）**：此前运行中按 Enter 直接丢弃输入（仅提示一次）；现在入队 FIFO，本轮 `Done` / `Error` / 取消收尾或命令回复到达后 `drain_queued_input` 自动发送下一条，`Ctrl+C` 全停并清空队列。2026-12-28 补充：本地即时命令（`/help` `/version` `/clear` 等只读/界面类）运行中立即执行不入队；写文件与 Router 命令仍排队。
- **记忆收尾（2026-12-27）**：① 召回重排：`search_in_scope` 取 `bm25(memories_fts)`，相关度 `rel = -bm25`，相对阈值 `RECALL_RELATIVE_FLOOR=0.25`（明显弱于最佳命中 <25% 的丢弃），最终分 `rel + 0.05*ln(1+access_count)`（访问频次加权）后取 top-k；② 逐轮原样入库 → **提炼后写入**：session 每轮改为后台 `distill_memory()`（单次 LLM 调用、无工具，输出一条 ≤80 字陈述句或 `NONE`）→ `remember_scoped(..., ["auto","distilled"])`；`parse_distilled()` 解析（去引号 / NONE / 过短过滤 / 截 200 字）；③ `/incognito`：切换会话隐身模式（不召回、不蒸馏、不自动提炼）；`AgentSession::{is_incognito,toggle_incognito}`；④ `/memory forget`：`MemorySystem::delete_by_scope()` 清空本会话作用域记忆并 rebuild FTS（`/memory` 无参/其它参数回用法）；⑤ gateway 渠道会话 `session_messages` 落盘（非 tui 渠道在 `handle_message` 后写入，此前只有 TUI 存）；TUI 命令注册表 +2（`/incognito`、`/memory`，28→30，Router 6→8），补全测试适配 `/memory` 与 `/model` 的 `/m` 歧义。测试 737 → 745（lib 743 + 集成 2），零警告。
- **记忆 P1/P2 收尾（2026-12-27）**：① 入库去重：`store()` 同 `scope` + 同内容已存在则复用既有 id（刷新访问计数），自动入库不再堆积重复问答；② 新增 `MemorySystem::update(id, content)`（SQLite 侧此前无 update）—— 同步 FTS（外部内容表须用 FTS5 `'delete'` 指令 + 旧列值 删旧索引再插新，直接 DELETE 索引行删不掉）；③ 中文检索兜底：FTS 零命中且查询含非 ASCII 时退回 `LIKE` 子串匹配（无 simple 扩展时 unicode61 中文 0 命中问题）；④ `memory_md_section()` 抽出 USER.md / MEMORY.md 注入段，Gateway 的 system prompt 也注入（此前只有 TUI 注入，渠道会话看不到文件型记忆）；TUI 改用同一实现；⑤ 清死代码：删除 `src/agent/memory_manager.rs`（345 行死模块，5 测试）、`should_nudge` / `set_nudge_interval`（及 `last_nudge`/`nudge_interval` 字段）、`aggregate_profile`、`export_memory_md` 与 `test_nudge_interval`。测试数：739 → 737（lib 735 + 集成 2；−6 删除的死测试 +4 新增：去重 / update / 中文兜底 / memory_md_section）。
- **记忆作用域隔离 + 召回临时注入（P0，2026-12-27）**：① `memories` 表新增 `scope` 列（作用域 = 会话 key `channel:chat_id`，`tui:local` / `telegram:123` …），老库自动 `ALTER TABLE` 并把历史条目回填到 `tui:local`；`search_scoped()` 按作用域过滤（新），`remember_scoped()` 写入当前作用域（新），旧 `search`/`remember` 保留语义。`AgentSession::memory_scope()` 默认取 `session_id`（Router 分配的 `channel:chat_id` 即用户身份），`with_memory_scope()` 可覆盖（ACP 统一 `acp`）；TUI `/回忆`、`/归档` 走 `TUI_SCOPE`。多用户渠道不再串记忆。② 召回结果不再 `push_to_log`（此前每轮在历史里永久占位）：改为 `recall_note`，构造请求时临时附一条末尾 system 消息（前缀之外，不破坏 prefix cache，不占历史/折叠）。新增 4 项单测（scope 隔离 / 全局 search / 旧库迁移 / 召回临时注入不进 log）→ 739 通过（lib 737 + 集成 2）。
- **Side Chat 旁路提问（2026-12-27）**：SessionRouter 新增 `/side <问题>`（TUI 命令注册表加 Router 项，全渠道可用）：只读取当前会话 Context 的 API 消息快照 + 旁路提示，发一次非流式、不带工具的请求回答，结果经 `reply_to_channel` 回到来源通道；**不写入主上下文**（不动 log / 折叠账本，问完就忘）。无参数回用法；无会话时不建会话仍可回答通用问题。`AgentSession::context_handle()` 新增只读句柄。新增 2 项 router 单测 + 注册表测试计数同步（27→28）→ 735 通过。
- **Secrets 只写不读密钥注入（2026-12-27）**：新增 `src/core/secrets.rs`（在 `rhermes` 库里）+ CLI 子命令 `rhermes secret set <NAME>`（隐藏输入）/ `list`（只列名字）/ `remove <NAME>`；存储复用 `<exe_dir>/.env`（已在受保护文件名单，read_file / search_content 等读不到），`list` 从不打印值。`run_command` 启动子进程时把 `.env` 的键值对注入为环境变量（值只进子进程环境、不进对话上下文）。注入范围于 2026-12-28 收窄为名单内的键，见「修复」。新增 7 项单测。
- **生命周期钩子（Hooks，2026-12-27）**：新增 `src/tools/hooks.rs` + 配置段 `[hooks]`（`pre_tool_use` / `post_tool_use` / `timeout_secs`，默认空脚本 = 不启用，零行为变化）。闸门位置复用 `ToolDispatcher::execute_tool_call`：审批闸门之后、工具执行之前跑 `pre_tool_use`（退出码非 0 → 拒绝本次调用，输出摘要回给模型）；工具执行后跑 `post_tool_use`（只观测/记录，失败只告警不影响结果）。环境变量：`RHERMES_TOOL` / `RHERMES_TOOL_ARGS`（参数 JSON）/ `RHERMES_ORIGIN`（来源通道），post 另有 `RHERMES_TOOL_OK` / `RHERMES_TOOL_OUTPUT`（前 2000 字符）。Windows 走 `cmd /C`，其他平台 `sh -c`；超时默认 10s。`ToolDispatcher` 新增 `with_hooks()`，TUI/gateway 构造点接上 `config.hooks`。新增 7 项单测（hooks 4 + dispatcher 2 + config 1）→ 726 通过。
- **工具审批分级（Approval Gate，2026-12-27）**：新增 `src/tools/approval.rs`——风险 4 档（只读 / 写入 / 执行 / 联网，未知工具如 `mcp__*` 与 Wasm 插件按执行档兜底）+ 按来源策略（`legacy` 默认 / `ask` / `auto` / `deny`，可按 `[approval.origins]` 分渠道覆盖）。闸门挂在 `ToolDispatcher::execute_tool_call`（串行与并行唯一出口）：只读档恒放行；`ask` 下 TUI 弹窗（`ApiEvent::ApprovalRequest` + oneshot 回包，y 允许一次 / a 本次会话始终允许 / n·Esc 拒绝，内部 `ask_lock` 串行化 + `timeout_secs` 超时按拒绝）；无审批通道的来源（微信/企微/QQ/Telegram 等）`ask` 也按拒绝处理；`allow_tools` 与 `command_allowed_prefixes` 命中不询问。硬性拦截（危险命令模式 / shell 元字符 / 受保护文件）仍在 `check_command_security` 先于闸门执行、不可被审批绕过（拆出 `check_command_hard`；闸门生效时 `run_command` 只跑硬检查，白名单由闸门先行裁决）。新增配置段 `[approval]`（`mode` / `origins` / `allow_tools` / `timeout_secs`，默认 legacy = 行为同改造前）；`SessionScope` 增加 `origin` / `approver` / `approval_gate_active`。新增 22 项单测（approval 10 / dispatcher 闸门 8 / config 4），`cargo test` 696 → 718 通过（另 3 ignored），`cargo build --all-targets` 零警告。方案见 [`docs/approval-gate-plan.md`](approval-gate-plan.md)。
- **Office 能力补齐（4.3 C/G/H/I/J/K）**：
  - `read_excel` 真正支持旧版 `.xls`：改用 `open_workbook_auto` 按扩展名分发，移除“请另存为 .xlsx”的路径；
  - `write_excel` 支持多工作表（`sheets`，与 `data` 二选一）与公式单元格（`{"formula":"=SUM(B2:B3)","result":30}`，可带缓存结果）；
  - `write_docx` 支持 Markdown 标题样式（Heading1–3）、有序/无序列表、GFM 表格与 `[TOC]` 目录域；`read_docx` 递归提取嵌套表格文本；
  - 新增 `write_pptx`：按页生成标题 + 项目符号，手写最小 OOXML 包（母版/空白版式/主题/幻灯片），内置工具 37 → 38。
- **已知限制**：docx 公式（OMML）暂不支持——docx-rs 0.4.20 无数学模型，为避免新增依赖，本次不实现。

### 修复
- **issue #6：`/help` 补 Ctrl+T / Ctrl+C 快捷键说明（2027-01-02）**：`TuiApp::help_text()` 的快捷键清单漏了 `Ctrl+T`（打开完整会话/工具输出记录弹窗）与 `Ctrl+C`（运行中取消当前轮次，空闲不退出），与底部 footer 提示及实际键位不一致；现已补进两行，`test_help_text_keys_and_registry_groups` 增加两条断言。
- **Linux 真机编译验证收尾（2027-01-01 `dd38f11`）**：在 10.126.126.220（Ubuntu 24.04 / rustc 1.98）上 `cargo check --tests` 通过后 `cargo test` 首轮为 877 passed / 5 failed + 13 条 dead_code 告警，本轮全部修掉：① `core::tool_bootstrap` 的 Windows-only 安装函数/常量（`install*` / `run_installer` / `cli_bootstrap` / `marker_path` / `recent_failure` / `FAIL_MARKER` / `RETRY_COOLDOWN` 及 `Duration` / `Command` 导入）全部 `#[cfg(windows)]`，3 个依赖 Windows 行为的测试同样加 `#[cfg(windows)]`（`test_ensure_tools_skips_existing` / `test_ensure_tools_respects_failure_marker` / `test_install_npm_from_missing_cli_leaves_no_shims`）；② `builtin_tests` 的受保护文件变量展开测试把 `%VAR%\\.env` 改为跨平台 `%VAR%/.env`（Windows 反斜杠写法单独 `cfg(windows)` 追加），大输出孤儿测试的尾行标记按平台取 `line_4000` / `4000`；③ `exec` 的 GBK 回退测试按平台断言（非 Windows 走 lossy），`kill_process_tree` 的 `root_alive` 在 Unix 分支 `let _` 消 unused 告警；④ `persistent_shell::chcp_done` 加 `cfg_attr(not(windows), allow(dead_code))`。Linux 结果：`cargo check --tests` 0 警告、`cargo test` 全绿（lib 879 passed，kb_e2e 2 passed，jev 3 ignored）；Windows 不变（lib 887 + 集成 2 = 889 passed、零警告）。
- **PR #5 合入：流式 SSE 跨包 UTF-8 乱码与 CRLF 分隔（2027-01-01，rebase 合并为 `91d8f53`）**：`provider/transport.rs` 的 `chat_stream` 原来每个 TCP chunk 直接 `String::from_utf8_lossy` 再拼 buffer，中文字符（3 字节）被分包截断时前后各出一个 `U+FFFD`（实测「磨损」→「磨」）；且只认 `"\n\n"` 事件分隔。现改为零依赖 `SseDecoder`（不完整 UTF-8 尾部暂存到下一 chunk 再解码，真正非法字节替换为单个 `U+FFFD`）+ `find_sse_event_delimiter`（同时识别 `\n\n` 与 `\r\n\r\n`，取最早出现者），新增 4 条单测（逐字节切分中文 / 4 字节 emoji / 非法字节+截断尾部 / CRLF 混合分隔）。`cargo test` 883 → 889 passed（887 lib + 2 集成）。
- **`#[cfg(unix)]` 测试编译修复（2027-01-01 `6f4267e`）**：`tools/liteparse.rs` 的 `test_screenshot_document_symlink_target_not_followed` 里 `SessionScope` 字面量缺 `origin / approver / approval_gate_active / memory_scope / incognito` 五个字段——该测试在 `#[cfg(unix)]` 下，Windows 从不编译所以本地 `cargo test` 全绿，但 Linux/macOS 上 `cargo test` 直接编译失败（PR #5 报告）。现已补全五行。
- **L 级收尾批次（2026-12-31，12 条）**：
  - **L-1 HTTP 客户端构造不 panic**：`core/http_client.rs` 3 处 `expect` 已于此前改为 `try_*`（返回 `Result`）+ `create_*` 便捷版（失败记 error 退回默认客户端）；本次清掉剩余同类 `src/api/mod.rs` `DeepSeekClient::new` 的 `.expect("创建 HTTP 客户端失败")`——新增 `DeepSeekClient::try_new() -> Result<Self, String>`，`new()` 失败记 error 并退回 `reqwest::Client::new()`（不 panic）。
  - **L-2 打开图片查看器按平台分支**：新增 `lib::image_viewer_command`（Windows `cmd /C start "" <path>`、macOS `open`、Linux/Unix `xdg-open`）与 `open_in_image_viewer`（spawn 失败返回 `Err`，调用方 warn 不静默），TUI 与 gateway 的二维码打开统一走它；新增 `test_image_viewer_command_per_platform`。
  - **L-3 通道状态文件统一走 PathManager**：`gateway/mod.rs` 写入端（每 30s）与 `gateway status` 读取端不再手拼 `config_path.parent()/home/channel_status.json`，改用 `path_mgr.resolve_runtime_path("home/channel_status.json")`（exe 目录锚定，D22）。
  - **L-4 Wasm 不支持热重载**：`docs/modules/plugin.md` 明确标注 `ExtismPlugin::reload()` 恒返回 `Err`（WasmPluginTool 持字节快照，需重启/重扫 `plugins/`；`skill_md` 适配器同样返回 Err）；删除 `extism_adapter.rs` 无用 `let _ = access;`，`reload()` 错误文案明确「Wasm 不支持热重载」。
  - **L-5 技能 frontmatter description 转义**：`save_skill_to_disk` 已用 `escape_yaml_double` 转义 `"` / 换行 / 制表符 / 反斜杠并与解析侧 `unescape_yaml_double` 对称（此前已修）；本次补端到端测试 `test_frontmatter_description_survives_save_and_reload`（create 落盘 → 全文单行 → 重新加载 description 原样）。
  - **L-6 路径边界校验不 panic**：`tools/workspace.rs::resolve_within_roots` 去掉 `current_workspace().expect("allowed_roots 非空")`，工作目录缺失时返回 `Err("工作目录未初始化，无法校验路径边界")`。
  - **L-7 read_file 缓存 key 路径归一（L-32）**：新增 `normalize_cache_path`（`canonicalize` 解析符号链接/junction/`..`，失败退回原路径；Windows 再转小写），`cache_key_for` 与 `FileCache::invalidate` 共用同一归一化（换种写法失效/命中一致）；不破坏既有 ctime/inode 签名测试；新增 2 项测试。
  - **L-8 常驻 shell LRU 淘汰**：`ShellSession` 新增 `last_used: Instant`（每次取用刷新），超过 `MAX_SESSIONS=8` 时用 `pick_lru_victim`/`evict_lru_if_full` 淘汰最久未用会话（此前是 HashMap 任意键）；新增 LRU 单测 2 项。
  - **L-9 常驻 shell 杀树复用 exec**：`persistent_shell::kill_tree` 不再自己拼 `taskkill /PID /T /F` / `kill -9`，改为调用 `tools::exec::kill_process_tree(pid, true)`（`pub(crate)` 暴露，保留 Windows `/T /F` + 后代枚举兜底）。
  - **L-10 配置模板补齐字段**：`Config::annotated_template()` 与 `config.example.toml`（同源重新生成）补 `agent.guardrails_enabled / guardrails_max_retries / guardrails_storm_window_secs / guardrails_storm_max_repeats`（附注释指向 `docs/guardrails.md`）、`[knowledge].review_floor`、`[search].engines / engine_proxy / searxng_url`；新增 2 项测试（字段存在且模板可解析 / 示例与模板逐字同源）。
  - **L-11 退出等待通道任务**：`ChannelManager::shutdown_and_wait` 改 `&self`（tasks 包 `Mutex`，`lock_recover` 取用），TUI（`app.run()` 返回后）与 Gateway（主循环结束/无 Transport 分支退出后）调用 `shutdown_and_wait().await` 再 `shutdown_mcp`，退出前 join 通道后台任务；新增 `test_shutdown_and_wait_via_shared_arc`。
  - **L-12 `/cancel` 纯函数化**：gateway 抽出 `is_cancel_command(content)`（整条消息 trim 后精确等于 `/cancel`）与 `cancel_notice(cancelled)`，主循环改为调用；新增 `test_cancel_command_recognition_and_notices`。
  - 统计同步：`cargo test` 883 passed / 3 ignored（+10 单测），`src/` 123 文件 / 68,826 行；`docs/codegraph.{md,json}` 重新生成。
- **补充复核批次（2026-12-30，9 条）**：
  - **N1** 常驻 shell：命令自带 `<` 重定向时不再追加 `< nul` / `< /dev/null`，`sort < src.txt` / `python x.py < data.json` 不再空跑。
  - **N2** 常驻 shell：命令含 `|` / `&` 链式结构时包一层再重定向（`( … ) < nul` / `{ …; } < /dev/null`），nul 只作用于外层，`sort & echo tail`、`sort | findstr` 不再吞 sentinel/挂到超时；单条命令仍直接追加（`cd` 持久语义不变，链式命令里的 `cd` 不保留已注明）。
  - **S2-R1** 渠道 `/cancel`：整条消息等于 `/cancel` 时对当前 key 调 `LaneHub::cancel` 并回提示；去掉 `#[allow(dead_code)]`。
  - **M-8** 取消改为可收尾路径：取消信号通过 `CancelToken`（`watch<bool>`）交给 runner，gateway 在 `turn.run()` 外层 `select!` 后**始终执行 `finish_turn`**（`RouterTurn::mark_cancelled` 记标记），不再 drop 整个回合。
  - **M-7（新）** `QueueFull` 时通过通道回「排队已满，请稍后再发」，消息不再静默消失（新增 `notify_queue_full`）。
  - **N3** 孤儿测试对含空格路径不再失效：`start /B` 无法可靠引用带空格路径，测试改为优先选无空格临时目录（找不到则跳过并说明），不再把带引号路径当窗口标题。
  - **N4** 孤儿收尾在根进程已退出时**跳过** `taskkill /PID <旧 pid> /T /F`（避免 PID 回收后误杀无关进程树），只按 PPID 枚举后代。
  - **L-6** 去掉 2 处非测试 `expect`（`lanes.rs` 的 `get().expect`、`wasm_host_functions.rs` 的 `status.expect`）。
  - **L-7** POSIX `process_running` 改用 `ps -p <pid> -o pid=`，不再把 `kill -0` 的 EPERM 误判成「进程不存在」。
- **审查 B · M 级 7 条（2026-12-30）**：
  - **M-1** architecture 工具表补 `run_commands`，系统行与 39 个内置工具对齐。
  - **M-2** README 工具分母 `12/37` → `12/39`（11 个常驻 + 命中分组；分母为 39 内置工具）。
  - **M-3** CI：`cargo build/test` 加 `--locked`；新增 `cargo clippy --all-targets --locked` **非阻断**步骤（当前约 290 条 lint，清零另立任务）；`cargo fmt --check` 未加——仓库尚未整体 rustfmt（`cargo fmt --check` 不通过），加步骤会立刻红。
  - **M-4** 记忆检索/列举不再 `filter_map(|r| r.ok())` 静默吞行：新增 `collect_ok` 逐行 warn 并统计跳过数（3 处调用点）。
  - **M-5** ChannelManager 保存每个 channel 的 JoinHandle；新增 `shutdown_and_wait()`：广播后逐个 join（最多 5s），任务 panic/异常以 `tracing::error!` 记录，不再被 `.ok()` 吞。
  - **M-6** 流式回合增加整轮硬上限 10 分钟（`STREAM_TURN_DEADLINE`）；单事件等待 120s 常量化为 `STREAM_EVENT_TIMEOUT`，注释同步改正（原注释误写 30s）。
  - **M-7** 日志默认级别 `rhermes=debug` → `rhermes=info`；日志文件超 10 MB 时轮转为 `<log>.1`（覆盖旧 `.1`，不引 tracing-appender）；Gateway 入站消息内容日志降为 `debug` 并截断 80 字符。
- **审查 A · M 级 15 条（2026-12-30）**：
  13. `run_commands` 单条 `{cmd,timeout}` 现在**覆盖**全局 `timeout`（此前反了），并把"未传"与"传了 60"区分开（`Option<u64>`）。
  14. 孤儿管道判定改为**按输出进展**：连续 250ms 零字节进展才算孤儿，大输出仍在流动时不误报（另设 30s 兜底），不再 abort 活跃 reader。
  15. `run_one_shot` 的 stdout/stderr 缓冲各设 **10 MB 硬上限**：超限继续排空但停止累积，输出末尾标注「已截断」。
  16. `read_file` 缓存改为**实例化 `FileCache`**（容量/字节上限可配），测试用局部实例断言，不再依赖进程级全局计数（消除测试相互干扰）。
  17. 缓存 key 增加平台细签名：Unix `ctime`+`inode`、Windows `created`；NTFS 的 mtime 本身 100ns 精度，FAT 等粗粒度 FS 仍可能漏判（已在注释中说明）。
  18. `web_fetch` 摘要预算：`max_chars` 缺省时才用 3800 默认值；显式传参按 `min(max_chars, 8000)` 生效，超过 8000 会在摘要末尾明说「已按上限截断」。
  19. 网页文档缓存只存 **2xx**；缓存 key 做最小规范化（scheme/host 小写、去尾斜杠，保留 query）。
  20. MCP `initialize` 声明支持版本表（`SUPPORTED_PROTOCOLS=["2024-11-05"]`），客户端版本不在表内就回服务端最新版本，不再原样回显。
  21. MCP 批量数组请求逐条处理并返回响应数组（空批量回 -32600），不再静默丢弃。
  22. MCP 协议层错误与执行期错误分离：未知/未暴露工具、缺 `name`、`arguments` 非对象 → **-32602 Invalid params**；缺省/错误 `"jsonrpc"` → -32600；`isError: true` 只用于工具执行失败。
  23. MCP stdio 主循环每条消息独立 task（慢工具不阻塞后续请求），stdout 用 `Arc<Mutex>` 串行写；单条 content 文本上限 20,000 字符。
  24. `mcp serve` 配置读取失败 → 写 stderr 并返回错误（非 0 退出），不再静默用默认 workspace。
  25. 备份文件用 `create_new(true)` **抢占式**创建（`.bak`/`.bak.N`，兜底「时间戳+pid」），并发备份不会互相覆盖。
  27. `mcp import/setup/remove` 改用 `toml_edit` 点式编辑 config.toml：只改 `mcp.enabled` / `mcp.servers.<name>`，**保留用户手写注释与其它配置**（新增直接依赖 `toml_edit 0.22`，原本已在锁文件里）。
  28. `run_commands` 工具描述显式声明：批量始终走一次性 spawn，不继承 `persistent_shell` 的 cd/环境变量。
- **审查 B · S2 十项（2026-12-30）**：
  1. **gateway stop/start 跨平台**：新增 `process_running()`（Windows `tasklist` / POSIX `kill -0`）与 `terminate_process()`（Windows `taskkill /F` / POSIX `kill -TERM`），替换三处裸 `taskkill`/`tasklist`；Linux/macOS 上 `gateway stop` 与重复启动检测不再 NotFound/静默失效。
  2. **通道状态错误截断按字符**：`truncate_chars()` 替代 `&e[..40]` 字节切片，中文错误串不再可能 panic。
  3. **渠道分车道重构**（`src/gateway/lanes.rs`）：同 key 串行/异 key 并发；队列**有界**（容量 32，满则丢弃 + warn）；lane 空闲 10 分钟自动回收；每 lane 提供 `cancel(key)` 打断当前回合（尚未绑定命令）。带 5 项单测（串行、并发、空闲回收、队列满、取消）。
  4. **ACP 并发 prompt 不再丢旧 worker**：覆盖前 `replace_worker()` 先 abort 旧句柄，`session/cancel` 能取消上一轮（单测断言旧任务被 cancelled）。
  5. **scheduler 记忆/技能接通**：触发任务时把 `shared.memory` / `shared.skill_engine` 传入 `AgentSession::new`（此前写死 None，定时任务永远没有记忆与技能）。
  6. **Wasm `host_exec` 安全与超时**：走 `check_command_security()`（危险模式/命令链/受保护文件），`allow_exec=false` 直接拒绝；用 `exec_timeout_secs` 做真实超时（轮询 + kill，读线程不阻塞）；新增 4 项单测（含超时 1s 内返回）。
  7. **Provider 日志不泄露 key**：主 Transport 日志改打 `api_key_len` + 8 位不可逆指纹，不再打印首尾 4 位（也消除 `[..4]` 切片 panic 风险）。
  8. **微信 bot token 权限**：写入后 Unix 上 `set_permissions(0o600)`，与 secrets.rs 一致。
  9. **`tool_bootstrap` 平台闸门**：非 Windows 直接返回「仅支持 Windows，已跳过」并 warn，不再每次启动报「启动安装进程失败」。
  10. **gateway 测试覆盖**：lanes 5 项 + `truncate_chars`/进程探测 2 项 单测。
- **审查 A · S2 十项（2026-12-30）**：
  1. **Windows 孤儿管道树杀真的生效**：根已退出时 `taskkill /T` 是空操作；改为按 `ParentProcessId` 关系枚举后代（PowerShell 读进程表，Windows 不重置 PPID）逐个 `taskkill /F`。返回文案区分「已强制结束」与「未能结束残留进程」，不再谎报。测试用唯一命名的 `ping.exe` 探针 + `tasklist` 断言进程真的没了。
  2. **内置快路径 `cat` 尊重 `cwd`**：相对路径以 `cwd` 参数为基准解析（仍走工作区/数据目录边界校验），与 shell 语义一致。
  3. **常驻 shell sentinel 改整行匹配**：每会话随机 nonce（`__RHERMES_END_<hex>__`），整行匹配 `<nonce> <code>`（行首容忍 PROMPT 空格）；输出里出现旧字面量不再截断/串位，解析失败按会话损坏丢弃重建。
  4. **常驻 shell stdin 隔离**：命令追加 `< nul`（Windows）/ `< /dev/null`（Unix）——`more`/`sort`/`git commit` 读 stdin 时立即 EOF，不再吞 sentinel 挂到超时（不加括号包命令，保住「会话内 `cd` 持续」语义）。
  5. **Windows 中文输出**：一次性命令前缀 `chcp 65001>nul &`，常驻 shell 启动后先发一次 `chcp 65001`；非 UTF-8 字节用 `encoding_rs` 做 GBK 兜底解码（新增直接依赖，原本已在锁文件里）。
  6. **`run_commands` 审批**：摘要逐条列出命令（共 N 条/第 i 条），不再只给 240 字符 JSON；`approval_key` 改为整批归一化命令（含 cwd）的哈希，「总是允许」不再放行后续任意批次；闸门激活时批内**每一条**都要过白名单才整批放行。
  7. **`run_commands` 资源约束**：commands 硬上限 20 条；新增 `total_timeout`（默认 300s）总 deadline，到期未执行的条目补「未执行（批量总超时 Ns）」占位，结果不再静默丢失；单条结果压缩为「成功一行摘要 / 失败尾部 600 字符」，会话侧预算提到 12000 字符。
  8. **`web_fetch` 响应体硬上限**：改用 `bytes_stream()` 流式累计，超过 5MB 立即中止（chunked/无 Content-Length 也受约束）。
  9. **`walk_sections` 深度上限 256**：深层嵌套 HTML 不再递归爆栈（超限停止下钻）。
  10. **备份副本纳入受保护名单**：`config.toml.bak` / `.env.bak` / `.bak.N` / 时间戳备份都按原件同样受保护，`type .env.bak` 读不出密钥。
- **S1-1 `init --uninstall` 误删用户凭证/配置（2026-12-29）**：`.env` 不再整文件删除，改为**按行移除**「我方键」——只认 `config.toml` 里 `[providers.<name>]` 对应的 `<NAME>_API_KEY`（`Config::save_api_key` 只遍历 providers），不再用 `*_API_KEY` 后缀通配；用户自己的键（如未配 openai provider 时的 `OPENAI_API_KEY`、`GITHUB_TOKEN`）、注释与其它行原样保留。移除后若一个键都不剩才删文件。**所有删除/改写前一律先备份**（`config.toml` 删除前也备份），输出打印备份路径与「删了什么/留了什么」；dry-run 按新语义输出将删的键与备份目标。只有注释/空行的 `.env` 视为用户文件保留（顺手修 M-26）。
- **S1-2 常驻 shell cwd 被忽略 / 跨会话串味（2026-12-29）**：`persistent_shell` 由进程级单例改为**按 key 分桶**（`HashMap<key, ShellSession>`），key = 会话身份（`SessionScope` 的 workspace + memory_scope）+ cwd：同 key 复用（会话内 `cd`/环境变量保留），cwd 或会话变化即新建 shell —— `cwd` 参数在第二次调用起仍然生效，不同会话的 `cd` 不再互相污染；超时/损坏只丢弃对应 key；会话数上限 8，超出淘汰空闲会话。新增 cwd 变更与会话隔离两项测试。
- **TUI 评测 issue #2 / #3 / #4 修复（2026-12-29）**：
  - **#4 视口滚动裁剪吞消息**：`views.rs` 抽出纯逻辑 `visible_window(heights, skip_from_top)`（返回首个可见块下标 + 首块顶部裁剪行数），只在尚未选中任何可见块时整块跳过；首块入列即锁定 `first_skip`，其后所有块无条件可见。原实现首块入列后 `skip_remain` 未清零，紧随其后的短消息（系统提示 / 工具 `✗` 卡片 / 整轮短回复）被整块吞掉，且 `first_skip` 被同步扣小导致顶部反常回弹。
  - **#2 `/new` 清空运行态字段**：`start_new_session` 改用新增的 `Stats::reset_session()`，只清 `round_cost_cny` / `total_cost_cny` / `cache_hit_rate` / input·output·cache tokens / `routed_model` / `last_latency_ms`，保留 `model`（标题栏与 `[pricing.models]` 计价查表）、`mode`、`balance_cny`。
  - **#3 斜杠命令补全与拦截**：① `update_suggestions` 取消「唯一匹配即改写输入框」抢跑（删除 `App::just_autocompleted` 字段），改为面板高亮 + Tab/Enter 显式补全；② Tab 补全后不再重筛候选列表，多候选可循环切换（`/s` → `/skill` `/stop` `/summary` `/side`）；③ `lookup` 的 Router 分支改为「命令名 + 空白 + 参数」形态（新增 `is_command_with_args`），`/learnern` `/modelxyz` `/stopx` 不再按 Router 放行；④ `suggest_for` 增加 Damerau-Levenshtein 编辑距离 ≤ 2 兜底（`/lern → /learn`、`/hlep → /help`、`/sumary → /summary`；输入与命令名均需 ≥3 字符，`/xyz` 仍无建议）；⑤ 命令面板弹窗渲染前补 `Clear`，修弹窗空闲单元格透出底层文字。
  - 新增 7 项单测（`visible_window` / `Stats::reset_session` / 前缀不抢跑 / Tab 循环 / 错别字拦截 / Router 边界 / 编辑距离），调整 2 项旧断言（`/stopx` 原断言 Router、`/me` 原断言自动补全）。`cargo test` 782 → 789 通过（787 lib + 2 集成），`cargo build --all-targets` 零警告。
- **run_command 孤儿管道与孙进程收尾（2026-12-29）**：不再用 `Command::output()` 死等管道 EOF——改为 spawn + 后台分别读 stdout/stderr，直接子进程退出后只给 250ms 宽限；到期仍无 EOF 就停止读取并杀**进程树**（Windows `taskkill /PID <pid> /T /F`；Unix 子进程自成进程组后 `kill -9 -<pid>`），结果追加「残留子进程占用输出管道，已强制结束」。超时路径同样杀整棵树（此前 `kill_on_drop` 只杀直接子进程，孙进程能带着密钥环境变量活下来）。正常命令的输出/退出码/超时文案不变；新增 2 项单测（孤儿管道 3s 内返回、超时后孙进程被一起杀掉）。
- **审查严重级修复（S2–S5，2026-12-28 `fa394ea`）**：① 文件型记忆（USER.md / MEMORY.md）按 `scope` 隔离到 `memories/scopes/<安全名>/`（`scope_dir_name` 转义 + FNV 哈希防大小写撞名），旧全局文件继续归 `tui:local`（升级不丢记忆），Gateway 不再全局注入、改由 Router 建会话时按会话 scope 注入，`memory` 工具按 task-local scope 读写；② ACP 审批闸门与 dispatcher 对齐（ACP 强制 legacy，权限仍由客户端 PermissionGate 负责；另修正 ACP `session_id` 前缀并非 `acp` 的漂移）；③ Gateway 入站按会话分车道并发（同会话有序、不同会话不互相阻塞；慢回合不持有 `SessionRouter`）；④ `run_command` 超时用 `kill_on_drop` 终止子进程，不再留持有密钥环境变量的孤儿。
- **审查中级/低级修复（M1–M9 / L1–L6，2026-12-28 `f737f2c`）**：M1 运行中本地即时命令立即执行；M2 审批摘要 240 字符、弹窗加宽换行、`AllowAlways` 对 `run_command` 按归一化命令文本记忆（不再一放全放）；M3 hooks 环境变量限长（ARGS 4000 / OUTPUT 2000，超长截断标记，避开 Windows 32KB 环境块）；M4/M5 会话消息写入与 memories+FTS 双写包事务；M6 `/incognito` 同时挡住 `session_messages` 落盘与 `memory` 工具写入；M7 审批弹窗叠加 Transcript 后恢复模态；M8 受保护文件检查展开 `~` / `$VAR` / `${VAR}` / `%VAR%`；M9 `[memory] distill_enabled` 开关 + 召回注入截断 2000 字符；L1 调度器信号量不再 `expect`；L2 记录 `timeout_secs=0` 的持锁语义；L3 secrets 拒绝含换行值；L4 记忆文件写入加锁、截断与统计改按字符；L5 补 TUI 审批弹窗按键/回包/模态测试；L6 ACP 接 hooks 并按 `acp` 作用域注入文件记忆。
- **行为差异记录**：`write_file` 的目录目标拒绝（`reject_directory_target`）放在 `create_dir_all(parent)` **之前**（合并 master 时比原版更严一档）——目标为目录时先报「是目录」，不再先尝试建父目录；无测试依赖该顺序。
- **`run_command` 不再把 `.env` 全部键值注入子进程（S1 安全修复，2026-12-28）**：此前 `run_command` 把 `<exe_dir>/.env` 里的**所有**键值对都塞进子进程环境，而该文件同时存着 `DEEPSEEK_API_KEY` 等 provider key —— 模型只要跑一次 `printenv` 就能导出全部密钥。现在 `src/core/secrets.rs` 维护一份名单文件 `<exe_dir>/secrets.keys`（一行一个键名）：`upsert_secret` 成功时登记、`remove_secret` 成功时移出，`run_command` 只注入名单内的 `.env` 条目，名单文件不存在等于不注入任何键。`rhermes secret list` 同步改为只列名单内（且确实存在于 `.env`）的键名，provider key 不再出现在列表里。新增 5 项单测（upsert 登记 / remove 移出 / 只注入名单内键 / 名单缺失不注入 / list 排除 provider key）。注意：升级前用旧版 `secret set` 存下的键不在名单里，需重新 `rhermes secret set` 一次（或手动补 `secrets.keys`）才会注入。
- **`search_content` 补齐受保护文件与边界校验（2026-12-17）**：此前显式指定 `.env` / `config.toml` 等受保护文件可直接搜索，目录遍历（`hidden(false)`）也会把这类隐藏文件搜出来，还会读出**指向工作目录外的文件符号链接**的内容（`read_file` 对同一路径会拒绝）。现在显式路径指向受保护文件时直接报错，遍历到的受保护文件跳过；符号链接条目按 `canonicalize` 后的真实目标判断，出**当前会话**工作目录或落在受保护名单即跳过（工作目录内 `notes.txt -> .env` 这类别名链接同样拦截；目录链接 / junction 遍历器本来就不进入，本轮同样按真实目标跳过条目本身）；NTFS 数据流写法（默认流 `.env::$DATA`、命名流 `.env:backup`）按文件本体判断。新增 9 项单测；符号链接用例需要建链权限，已在 Linux 上执行通过，无权限的环境（如未开开发者模式的 Windows）自动跳过；NTFS 数据流用例仅在 Windows 上执行。
- **init 向导输入框的默认模型按 provider 区分**：在线查询模型列表失败时，`deepseek` / `newapi` / 自定义 provider 的输入框默认值由 Ollama 的 `llama3.2` 改为与配置默认值一致的 `deepseek-v4-flash`；在线查询成功后选「自定义输入」时，`ollama` / `lmstudio` 的默认值由云端模型名改为 `llama3.2`（已配置的模型仍优先）。`init.rs` 补首个单测。
- **Office 写入工具补齐受保护文件检查，`write_pptx` 改为原子替换**：`write_pptx` / `write_docx` / `write_excel` 此前只校验工作目录边界，可把工作目录内的 `.env` / `config.toml` 覆盖成文档；现按 `write_file` 的受保护名单拒绝，`.env/.` 这类归一后才撞名的写法、经符号链接别名指向受保护文件的目标同样拦截（`read_docx` / `read_excel` / `read_pptx` 与写入工具共用这一校验）。`write_pptx` 改为先在内存生成、再写 tmp + rename 原子替换：生成失败不再毁掉原有文件，tmp 路径已被占用（含符号链接）时直接报错、不覆盖也不跟随，失败不留半截文件；标题 / 要点里的 XML 非法字符（换页符、垂直制表符等）替换为 U+FFFD，不再生成损坏的 PPTX。补强 docx 目录域、xlsx 公式两处测试断言。
- **文档**：`CLAUDE.md` 与帮助文档中的 `rhermes code` / `rhermes code --resume` 改为实际的 `rhermes` / `rhermes --resume`（`code` 子命令已于 `6af467e` 主动移除，不带子命令直接进入 TUI）。
- **部署**：以上修复已重新构建 release 并部署到 `e:\ai\new\`（SHA256 `B0DD7F13697AE70358E37CD4CB33A70CEF2BB38786D9A10392C3F89CF2FF1913`，旧文件备份在 `target/tmp/deploy-backup/`）。`cargo test` 实测 683 项通过（681 单测 + 2 集成，另 3 项需凭证默认忽略），Linux 上单测 680 项通过。
- **`write_file` 补上解析后的受保护文件复检（2026-12-17）**：此前只对原始写法做字面检查，`.env/.` 在所有平台、Windows 下目标已存在时的 `.env.`（尾点 / 尾空格）与 8.3 短名 `ENV~1` 都能绕过，把工作目录内的 `.env` / `config.toml` 写坏（短名那一种落盘后文件名会变成 `ENV~1`，且取决于所在卷是否启用 8.3 短名）。现在路径解析结果再查一次名单，目标已存在时按真实目标再查，都赶在建目录 / 写 tmp 之前；这步复检抽成 `check_protected_write_target`，Office 写入 / 读取工具改为共用。新增 3 项单测（修复前 `.env/.` 与 `.env.` 两个用例在 Windows 上均未被拒绝）；别名链接用例需要建链权限，已在 Linux 上执行通过。**尚未处理**（已知，待定）：① 受保护文件不存在时，Windows 的尾点 / 尾空格写法（`.env.`、`.env `）仍会新建出真正的 `.env`，内容就是模型给的，`config.toml:` 这类数据流写法会留下一个空的 `config.toml`；② `<目标>.write_file.tmp` 若被预先放置成链接（Windows 硬链接、Unix 符号链接），写入会落到链接指向的文件上；③ 对已存在的受保护文件用 `.env:backup` 写法，主内容不会被改，但会短暂建出一个数据流并以 IO 错误收场。（① ② ③ 已于 2026-12-25 补齐，见下条。）
- **`write_file` 受保护文件防护补齐 3 项遗留，并补 `w.json` 入名单（2026-12-25）**：① `<目标>.write_file.tmp` 改为 `create_new` 打开（Windows 上同时不跟随重解析点），tmp 路径被预置成普通文件 / 符号链接 / 硬链接时直接报 `AlreadyExists`，不覆盖也不跟随；写入或 rename 失败会清理 tmp（与 `write_pptx` 一致；副作用：崩溃残留的旧 tmp 会让下一次写入报错，需手动清理）。② `check_protected_write_target` 先按落盘名字归一（`normalized_target_path`）再判：末级去掉命名数据流后缀、**每一级**路径段剥掉尾点 / 尾空格，归一后的路径若存在按 canonicalize 真实目标判（覆盖 8.3 短名 `ENV~1`），否则从最深已存在的祖先 canonicalize 拼回未存在后缀（`protected_via_ancestors`），拦下 `.env.` / `.env ` / `.ssh.\id_rsa` / `ENV~1:backup` 这类新建落盘到受保护文件的写法；目标已存在分支改用 `is_protected_path_or_stream`，已存在的 `ENV~1:backup` 等数据流写法同样拒绝。③ 字面检查改用 `is_protected_path_or_stream`，`.env:backup` 按文件本体拒绝（副作用：Linux 上名为 `.env:backup` 的普通文件也会被拒）。④ `PROTECTED_FILES` 增加 `w.json`；`liteparse` 去掉自己那份缺少 `w.json` 的名单副本，改为复用 `builtin::is_protected_path`。新增 10 项单测（5 项为 Windows 专属：硬链接 tmp、末级尾点 / 尾空格、`.ssh.\id_rsa` 中间目录尾点、8.3 短名 + 数据流、落盘名字归一；目录符号链接 `keys -> .ssh` 与 tmp 符号链接用例在无建链权限的 Windows 上跳过，已在 Linux 上执行通过）；Windows 单测 694 项、Linux 687 项全部通过。评审又发现两点在本轮一并修正：目标尚不存在时改为**所有平台**都做祖先 canonicalize（此前只在 Windows 做，Unix 上 `keys -> .ssh` 目录链接 + 新建 `keys/authorized_keys` 可绕开），并在 Windows 上先按落盘名字（逐段剥尾点、去数据流、经 `GetLongPathNameW` 展开 8.3 短名，不跟随链接）判一次，避免 `.env` 本身是指向普通文件的符号链接时 `.env.` 经 canonicalize 解析到普通文件名而漏判。**新发现、尚未处理**（待定）：ⓐ `write_docx` / `write_excel` 直接 `File::create` 目标文件，工作目录内的硬链接或悬空符号链接仍可把写入带到受保护文件或工作目录外（`write_file` / `write_pptx` 走 tmp + rename 不受影响）；ⓑ 把工作目录根目录本身作为写入目标时，`{目标}.write_file.tmp` 会先建在根目录的父目录（随后 rename 失败并清理，崩溃时可能残留；Unix 根路径是符号链接时 rename 会把该链接替换成文件），`write_pptx` 同理。（ⓐ ⓑ 已于 2026-12-26 修复，见下条。）
- **部署（2026-12-25）**：以上修复已重新构建 release 并部署到 `e:\ai\new\`（SHA256 `84E2F12900D762F76318C0CC167FBDF6BBF26F41686F0D97E2E730CFE9CD4738`，旧文件备份在 `target/tmp/deploy-backup/rhermes-20261217-1027.exe`）。`cargo test` 实测 694 单测 + 2 集成通过（另 3 项需凭证默认忽略），Linux 单测 687 项通过。
- **Office 写入改为原子替换，写入目标为目录时提前拒绝（2026-12-26）**：ⓐ `write_docx` / `write_excel` 此前直接 `File::create` / `wb.save` 目标文件，工作目录内预置的硬链接或悬空符号链接可把写入带到受保护文件或工作目录之外；现先在内存生成完整文档（docx-rs `pack` 到 `Cursor`、rust_xlsxwriter `save_to_buffer`），再走与 `write_file` / `write_pptx` 共用的 `atomic_write_with_tmp`（`create_new` 写 tmp + rename，失败清理 tmp），目标是链接时只替换目录项、不改链接指向的文件；`write_file` / `write_pptx` 的 tmp 逻辑也收敛到该函数。ⓑ `write_file` / `write_pptx` / `write_docx` / `write_excel` 在解析出路径后、写 tmp 之前调用 `reject_directory_target`：目标本身是已存在的目录（含把工作目录根目录当目标、Unix 上工作目录根路径是符号链接）时直接拒绝，不再在目录父目录建出 tmp 或把根符号链接替换成文件。评审又发现同类问题还出在 `screenshot_document` 的 PNG 落盘（`std::fs::write` 可经预置硬链接 / 悬空符号链接写穿），本轮一并改为 `check_protected_write_target` + `reject_directory_target` + `atomic_write_with_tmp`，并为三个 Office 写入工具补上目录目标用例（原 `test_write_pptx_cleans_tmp_when_rename_fails` 改为断言目录被提前拒绝）。新增 14 项单测（tmp 已有文件、tmp 符号链接、硬链接目标不覆盖 `.env`、悬空符号链接不跟随、目录目标、符号链接根工作目录；依赖建链权限的用例在 Windows 上跳过、Linux 上执行通过）；Windows 单测 704 项、Linux 701 项全部通过。

### 构建
- **dev profile 调试信息瘦身（2026-12-27）**：`Cargo.toml` 新增 `[profile.dev] debug = "line-tables-only"` 与 `[profile.dev.package."*"] debug = false`。此前 dev 默认 full debuginfo 在 Windows 上为主程序与各测试二进制生成 0.5~0.8 GB/个 的 PDB，一次全量链接约 2.7 GB，曾两次把系统盘撑满导致 `LNK1318` 链接失败。调整后：`target/` 11 G → 3.2 G（PDB 2.7 G → 约 0.3 G：`rhermes.pdb` 133 M、测试二进制 83 M、`jev_p1_e2e` 57 M），行号回溯保留（backtrace 仍可定位到源码行）；需要完整调试信息时用 `CARGO_PROFILE_DEV_DEBUG=2` 临时覆盖。`cargo test` 718 passed / 3 ignored、`cargo build --all-targets` 零警告不变。

## v0.8.7 — 2026-12-12

### 新增
- **TUI 主题系统（D27）**：新增 `src/tui/theme.rs`——26 个语义颜色 token 的 `Palette`、4 套内置预设（`default` / `light` / `nord` / `gruvbox-dark`，`default` 与改造前逐像素一致）、自定义主题文件（`home/themes/<名字>.toml`，支持 `mode` / `extends` 链 / `syntax` 语法主题，颜色支持 `#rgb` / `#rrggbb` / ANSI 名 / `reset` / `idx:N`）。`App` 全局持有 `Theme`，标题栏、主面板、统计条、footer、输入栏、选择/记录弹窗与 Markdown 渲染（含 syntect 语法高亮）全部改为从主题取色；全屏画布只在 `bg != reset` 时铺底，浅色主题因此真正变白。渲染缓存 key 增加 `theme_gen`，切主题即刻重绘旧消息。`/theme` 命令七种形态（无参弹窗实时预览 / `list` / `set` / `new` / `reload` / `path` / `syntax`）+ `/config set ui.theme`；持久化只定向改写 `[ui].theme` 单键，`config.toml` 的其余内容与手写注释逐字节保留（`theme::persist_selection`）。配置新增 `[ui] theme = "default"` 段，`RHERMES_THEME` 环境变量可覆盖启动主题；`PathManager::themes_dir()` 纳入 `ensure_dirs`。用户指南见 [`docs/tui-themes.md`](tui-themes.md)。release 已构建并部署 `e:\ai\new\`（SHA256 `C395C2E1377F59B3FFA7C9E3D9E6C08AF16DFED2BC0C1BB0D06D195F1B73B620`；部署时终止了占用旧二进制的 `rhermes acp` 进程，编辑器下次调用会重新拉起）。
- **测试**：主题相关新增 40 项单测（主题模块 21 / Markdown 与语法主题 4 / 渲染缓存 1 / App 接线与 `/theme` 命令 11 / config 2 / path 1），主题名白名单、`extends` 环与深度、颜色解析、注释保留持久化（含 CRLF）、弹窗预览/回滚/落盘均有覆盖；当前 602 单测 + 2 集成全绿，编译告警 0。
- **codeg 接入（ACP）**：新增 `integrations/codeg/`——极小 uvx 包 `rhermes-acp`，把 stdio 原样转发给部署目录的 `rhermes.exe acp`（codeg 自定义 Agent 仅支持 npx / uvx / binary 分发，无法直接填本地命令）。构建后端用 uv 自带 `uv_build`，不联网、不污染部署目录；实测 `uvx --from E:/ai/new/acp-shim rhermes-acp --version` → `0.8.6`，经转发器的 `initialize` 握手返回 `agentInfo: RHermes 0.8.6`。codeg 内注册步骤（Settings → Agents → Add custom agent）见 `integrations/codeg/README.md`；本机已于 2026-12-07 直接写入 codeg 数据库完成注册（`custom_agent` + `agent_setting` 两行，`agent_type = custom:rhermes`，改前备份 `codeg.db.bak-20261207-2126`），重启 codeg 后生效。：`McpAdapter` 新增 `watch` 广播，收到 `notifications/tools/list_changed` 刷新后推送新快照；`full_registry` 为每个 Server 派生同步任务，把新增/删除/变更的工具直接 `upsert`/`remove` 进 `ToolRegistry`（注册表改为内部可变、克隆共享同一工具表）。后续 `all_tool_defs()`、`tool_list_prompt()` 与会话请求即时看到新工具，无需重启进程。
- **MCP resources 包装为工具**：每个支持 `resources/list` 的 Server 自动注册 `mcp__<server>__list_resources`（无参）与 `mcp__<server>__read_resource`（必填 `uri`）；`resources/read` 多段内容按 uri/mime 分段输出，`blob` 资源输出 base64 长度占位而非丢弃。进程级 MCP 与 ACP 会话级 MCP 均接入，与 Server 自有同名工具冲突时跳过不覆盖。
- **会话/ACP 工具可见性**：`select_tools` 拆出 `select_tools_with(registry)`，白名单过滤时始终纳入 `mcp__*`；ACP 会话注册表改为 `ToolRegistry::with_fallback(base)`，本会话只覆盖 fs/terminal 代理工具，MCP 热刷新与会话级 MCP 工具都能实时进入 LLM tools。
- **ACP 使用教程**：新增 `docs/acp-guide.md`——按 Zed / JetBrains 系 / Neovim(CodeCompanion) / Emacs(agent-shell) / VS Code(ACP Client) / codeg 六类客户端给出可直接粘的配置片段、入口操作与日志位置，并附 12 项验收清单、故障排查表与已知限制；同步修正 D26 §7 中过期的 Zed `agent.agents` 配置形状为 `agent_servers`。
- **测试**：新增 15 项单测（注册表 3 / MCP 资源与热同步 11 / 工具筛选 1）；`cargo test` 551 单测 + 2 集成全绿，编译告警保持 0。

### 修复
- **流式死流不再盲重试（2026-12-08）**：上游只发 SSE keepalive、不给任何 `data:` 事件时（实测 `cjdx/DeepSeek-V4.1-Flash` 经 magpie 转发即如此，curl 60s 仅收到 `: keepalive`），`reqwest` 最终以 `error decoding response body` 结束，旧逻辑把它当普通网络错误重试 3 次、每次白等 60s。新增 `ApiError::StreamAborted { events, detail }`：零数据事件判为不可重试并给出「上游未返回任何数据，请换模型」的可行动提示，中途断流仍保留重试；`provider/transport.rs` 与 `api/mod.rs` 两条流式路径统一接入，另补 2 项单测。release 已重新构建并部署 `e:\ai\new\`（SHA256 `C6EB642D985EC1E12E48AF6883AB9AABE6935E1155E903AB0EF59F1AA7EB7390`）。
- **`web_fetch` 代理失效导致所有站点失败（2026-12-07）**：部署配置 `[proxy.rules] web_fetch = true` 指向 `socks5://127.0.0.1:7891`，该端口在监听但上游已失效（curl 经它 15s 超时，直连 200），而 `WebFetch` 直接复用代理客户端、失败即报 `error sending request`。修复：`WebFetch` 同时持有显式直连客户端（`create_direct_client`，`.no_proxy()`），代理请求失败时回退直连一次并告警；代理与直连都失败时错误文案点名代理地址与 `web_fetch = false` 开关；HTTP 客户端统一 `connect_timeout(10s)`，避免半死代理长时间挂起。新增 1 项单测；冒烟：失效代理下约 10.6s 回退直连取得 HTTP 200。当前 552 单测 + 2 集成全绿，告警 0；release 已部署 `e:\ai\new\`（SHA256 `03CBC653B32402382AD12BDB6BC53E1E968233D2F0F6B3483F414EC64A983A7E`）。部署配置同步把 `web_fetch` 规则改为 false（备份 `config.toml.bak-20261207`）。
- **`ApiEvent::ProviderMeta` 从不发送**：`provider/transport.rs` 流式路径已解析 `x-omniroute-*` 响应尾注，但流结束前的 `if provider_meta.*.is_some() … {}` 是空块（git 历史显示该发送行在 `33f015e` 中被移除后遗留），路由元数据永远到不了界面。补齐 `tx.send(ApiEvent::ProviderMeta(provider_meta))`（任一字段存在才发，位于 `Done` 之前），TUI 直连通道状态栏分支（`tui/mod.rs:967`）由此收到事件。已知边界：SessionRouter 路径 `agent/session.rs:542` 仍直接丢弃，`EventSink` 无 `on_provider_meta`，渠道侧暂不可见。`cargo test` 551 单测 + 2 集成全绿，编译告警 0；release 产物已重新构建并部署 `e:\ai\new\`（SHA256 `44D51D10CB13AC14F3348D46FA8967277666B5669B7D06ACCA74D391AF8F4E66`；部署时按约定终止了占用旧二进制的 `rhermes acp` 进程）。
- **历史文档补复核记录**：`docs/doc-code-audit-report.md` 新增 2026-12-07 复核记录（A1 已解决 / A4 仍成立 / B4 部分解决，正文保持 v0.7.27 原貌不改写）；`docs/code-review-report.md` 头部现状更新为 v0.8.6 / 95 文件 / 50,488 行；CHANGELOG 历史条目经核对无需勘误（保持不可变）。相关现行文档（`architecture.md` §3.3/§5.2/§十五、`modules/provider.md`、`OMNIROUTE_INTEGRATION.md`）同步为「transport 已发送、仅 TUI 直连通道消费」。
- **文档同步（2026-12-07 晚）**：测试计数统一为 554（552 单测 + 2 集成），代码规模 95 文件 / 50,578 行，`core` / `provider` / `tools` 行数更新，`web_fetch` 代理回退补入架构文档与 FEATURES；`codegraph.md` 重新生成。

- **v0.8.7 发布前全量修复（21 项清单）**：
  - **安全边界**：`read_pdf` 纳入工作目录与受保护文件校验；`run_command` 白名单改精确匹配（去前缀绕过）、黑名单分段匹配并拦截受保护文件；ACP `TermProxy` 复用同一套命令安全检查；`web_fetch`/`web_search` 的 URL 校验改用 `Url` + `IpAddr` + DNS 解析 + 逐跳重定向（≤5 跳），封堵 `127.1`、整数 IP、`user:pw@` 等 SSRF 绕过。
  - **会话与交互**：`/clear` 只清屏，新增 `/new` 丢弃会话并轮换会话 ID；Ctrl+C 可取消当前轮（流式/工具派发/轮次顶部三处协作退出，取消后丢弃迟到事件）；`/help` 快捷键文案与 footer 对齐；`/recall` 剥离命令名后再检索。
  - **上下文与计费**：工具关键词表收敛为单一来源并新增 `/tools`，每轮提示本轮筛选项且按词边界匹配；费用单价支持 `[pricing.models.<模型>]` 配置（未配置回落默认价，状态栏标注「估算」）；`--resume` 把历史回填进模型上下文（仅首个 TUI 本地会话一次）。
  - **工具与文档解析**：`write_excel`/`write_docx` 自动创建父目录；`search_content` 的 `context_lines` 真正输出上下文；`screenshot_document` 截图落盘（`output_dir` 默认 `home/screenshots/`，`pages` 支持 `1-3`）；`parse_document` 临时配置继承 OCR 地址等全局项、不再隐式强开 OCR；`read_excel` 不再宣称支持 `.xls` 并给出另存提示；OCR 仅走远程服务的口径同步文档。
  - **初始化与写入**：`rhermes init` 写 `.env` 改为合并（保留已有键与 0600 权限）；工具自动安装不再阻塞启动；`/learn` 读取空内容时明确报错而非静默空结果。
  - **其他**：API Key 输入改为掩码；补标准 MIT LICENSE 文本（版权行占位待填）；README 补充 `/learn` / `/stop` 用法。

- **SSRF IPv6 字面量在 Unix 漏检（2026-12-13）**：`Url::host_str()` 对 IPv6 地址保留方括号（`[::1]`），直接 `IpAddr` 解析失败后落入 DNS 分支——Windows 把 `[::1]` 解析成回环地址后仍被拦截，Linux/macOS 则直接报“域名解析失败”，既绕过了统一的内网拦截文案，也让 CI 的 `cargo test --lib` 失败。入口先剥离方括号再按 IP 判断，`[::1]` / `[::ffff:127.0.0.1]` 等恢复稳定拦截；Windows 与 Linux 各 653 单测全绿。
### 变更
- **编译告警清零（26 → 0）**：删除死代码 `OutboundMessage` / `collect_files` / `map_mcp_log_level` / `ENV_KEY_NAME` 与 TUI 未用字段，协议兼容字段（Telegram/OpenAI 流式）标注 `#[allow(dead_code)]`，子命令枚举改 `pub` 修复私有类型泄漏；测试专用 `urlencoding` 加 `cfg(test)`。
- **文档同步**：`AGENTS.md`/`README.md` 测试计数修正为 538（536 lib + 2 集成）；D26 §8 改为 v0.8.5 留档并更新「下一步」。
- **文档-代码一致性同步（2026-12-07）**：`README.md` 版本徽章 / 代码规模（95 文件 / 50,488 行）/ 内置工具数 / 顶层模块数对齐 v0.8.6，近期亮点补 v0.8.4–v0.8.6 与未发版项，QQ 行改为「`gateway channel list|enable|disable` 已支持、`gateway setup` 向导未纳入」；`CLAUDE.md` 测试计数 518 → 553 并补 `acp` / MCP 热刷新；`AGENTS.md` 补 D25/D26 决策、`tool_bootstrap.rs`、注册表约定；`docs/architecture.md` 全面核对（模块行数、行号引用、MCP 热刷新与 resources、Flatten 已接生产、Thinking/ProviderMeta 生产者现状、粘性调度与流式重试、`[context]` 配置、命令树与技术栈补 acp）；`docs/modules/mcp.md` 按热刷新 + resources 工具重写，`provider.md` 修正粘性调度 / 流式重试 / 事件分发，7 篇模块文档行数更新；`docs/guardrails.md`、`docs/OMNIROUTE_INTEGRATION.md` 修正过期结论；`docs/codegraph.md` / `.json` 重新生成（v0.8.6，95 文件，50,488 行）。

## v0.8.6 — 2026-12-06

### 修复
- **ACP 回合阻塞 SDK dispatch（cancel 失效 / 权限自锁）**：`session/prompt` 处理器此前在 dispatch loop 内 `await` 整轮 Agent Loop；SDK 的 dispatch 逐条串行，导致 `session/cancel` 通知与 `session/request_permission` 的客户端应答无法入队——取消返回 `end_turn`、写文件/执行命令权限请求自锁超时。修复为处理器只装配 worker、回合等待移入 `cx.spawn` 后台任务，响应由后台任务回出；`TurnEnd` 归一为 `Completed/Aborted/Shutdown`，`prompt_stop_reason()` 统一判定 stopReason。新增 4 项单测。定向 TCK：ACP-CANCEL-001/002、ACP-CLIENTCAP-002、ACP-PERM-001/002 转绿；**全量 TCK 复测 72 passed / 0 failed / 78 skipped，需求级 67 PASS / 0 FAIL，verdict conformant**。

> ✅ **发布状态（2026-12-06）**：**v0.8.6 已发布**（原计划的 v0.8.5.1 因 Cargo 只接受 SemVer 三段式而改为补丁号 0.8.6）。tag `v0.8.6` 已推送 origin；release 产物部署 `e:\ai\new\`。

## v0.8.5 — 2026-12-05

### 新增
- **D26 ACP Agent 模式**：`rhermes acp` 子命令——stdio JSON-RPC 服务器（官方 `agent-client-protocol` SDK 5.6.1，协议 v1），可被 Zed / JetBrains / Neovim 等 ACP 客户端拉起。`initialize`/`session/new`/`session/prompt`/`session/cancel`/`session/load`/`session/set_mode` 全链路；`EventSink`→`session/update` 流式映射（消息 chunk / 工具调用三态 / 折叠事件透出）；**fs/terminal 工具代理**给编辑器客户端（diff 呈现，客户端未声明能力时回退内置实现）；**request_permission 标准分级闸门**（写/命令必问、读类放行，allow_always 会话记忆，回退路径同样闸门化）；**mcpServers 会话级接入**（stdio，复用 McpAdapter，60s 接入超时不阻断建会话）；session/load 历史回放（SQLite 精确加载 + JSON 回退）；命令宣告 13 条；modes=provider 池（session/set_mode 切换）；未知会话 -32002。详见 [`docs/decisions/D26-acp-agent.md`](decisions/D26-acp-agent.md)。

### 修复
- **ACP 用量与 load 上下文（D26 P2 收口）**：`AcpSink::on_usage` 映射 `usage_update`（used=本轮 prompt_tokens，size=`[context].window_tokens`；窗口未知或 tokens 全 0 时跳过，不填 cost）；`session/load` 把同一份持久化历史经 `AgentSession::seed_history` 回灌 Context（System/空白文本跳过），load 后的 prompt 接着历史对话继续，不再从空上下文起步。新增 5 项单测。
- **搜索/列表工具的路径边界**：`search_content` 与 `glob` 从字符串 `starts_with` 改为 `resolve_within_roots`（lexical normalize + 祖先 canonicalize + 按路径段比较），修复 `../outside` 与同前缀兄弟目录（`ws` vs `ws2`）逃逸；`glob` 同时归一 Windows 反斜杠后再匹配 glob，修复 `**/*.txt` 在 Windows 永不命中的问题。新增 1 项回归测试。
- **全局单例改会话作用域（D26 P2）**：新增 `core/session_scope.rs`，用 `tokio::task_local!` 承载「会话工作区 + Context」；`ToolDispatcher` 为并行 `JoinSet` 子任务显式复制作用域，bcp 四工具经 `with_session_context` 命中所属会话。`GLOBAL_WORKSPACE` / `GLOBAL_CONTEXT` 降级为无作用域旧路径的回退。ACP 多会话不同 cwd 不再互相覆盖（移除进程级 `set_current_dir`；`run_command`/fs 代理按会话工作区解析相对路径）。新增 6 项隔离测试（core / builtin / dispatcher / session）。
- **工具清单与注册表对齐**：`all_tool_defs()` 未初始化时回退到内置注册表（不再用 17 项快照）；三处 system prompt 的「共 17 个」改为 `tool_list_prompt()` 动态生成；`select_tools` 补下发 BCP 四工具（`compress`/`decompress`/`search_context`/`bcp_status`），修复软 nudge 引导调用但模型看不到工具定义的问题。
- **自动记忆提炼真正执行 tool_calls**：`auto_refine_memory` 改为最多 4 轮的工具循环，执行 `memory` 调用后再取最终回复（此前只读 content，正文为空导致空转且误报 success）。
- **记忆保留上限**：会话每回合自动落库的 `auto,conversation` 记忆每 100 条清理一次，仅保留最新 2000 条；记忆召回从 Agent Loop 内移到每回合一次，避免工具轮重复注入。
- **重试与护栏**：408/429 纳入可重试；`guardrail_retry_count` 每用户回合重置；硬兜底折叠未生效时不再谎报「已自动折叠」。
- **安全**：`docs/OMNIROUTE_INTEGRATION.md` 移除明文 API Key；新增 `scripts/check_secrets.ps1` 并在 CI 扫描工作区凭证。

> ✅ **发布状态（2026-12-05）**：**v0.8.5 已发布**。提交 `ac5082a`，tag `v0.8.5` 已推送 origin；release 产物部署 `e:\ai\new\`。TCK 第 6 轮 64 passed / 25 failed / 61 skipped（25 项失败全为 `AgentTimeout`，0 协议断言失败）；Zed 1.29.3 实测通过接入/流式/modes，完整清单见 [`docs/evidence/D26-tck/summary.md`](evidence/D26-tck/summary.md)。

## v0.8.4 — 2026-12-03

### 修复
- **修复 Linux/macOS CI 长期红灯（自 11-28 起，阻断 v0.8.0 之后全部 Release）**：三处**只在 Windows 成立**的路径断言补平台门控 —— `core/path.rs::test_resolve_runtime_path`（`D:\...` 仅 Windows 是绝对路径，Unix 下会被当作相对名锚定到 `exe_dir`）；`tools/builtin.rs::test_lexical_normalize_cannot_escape_root`（`C:` 仅 Windows 是盘符根前缀，Unix 下是普通段、可被 `..` 弹出）；`tools/builtin.rs::test_resolve_within_workspace_rejects_absolute_outside`（`C:/...` 仅 Windows 是绝对路径，Unix 下会被拼进工作区）。改后 Unix 亦可正常 `cargo test --lib`。

### 变更
- **内部命名 ACP → BCP**：把 "ACP" 之名让位给即将实现的 Agent Client Protocol（Zed 主导的编辑器↔Agent 协议，官方 Rust crate `agent-client-protocol`）。上下文折叠四工具 `acp_status` → `bcp_status`（compress / decompress / search_context 不变）；`src/tools/acp_tools.rs` → `bcp_tools.rs`（结构体 `BcpCompress` / `BcpDecompress` / `BcpSearchContext` / `BcpStatus`、`bcp_prompt_section()`）；TUI 命令 `/acp` → `/bcp`。历史章节与 D24 决策文档中的 `/acp` / `acp_status` 为发布时原貌，保留不改。

> ✅ **发布状态（2026-12-03）**：**v0.8.4 已发布**。v0.8.3 及此前 v0.8.0–v0.8.2 的 tag 均已推送远端。

## v0.8.3 — 2026-12-03

### 新增
- **技能资源目录**：技能可带同名子目录（与 .md 同级）存放脚本/数据；加载自动检测并注入 `Skill.dir`，执行时任务上下文注入绝对路径；`skill_create` 新增 `scripts` 参数一键写入资源文件；删除技能同步删除资源目录，Curator 归档同步移动资源目录；TUI 系统提示词补充目录约定
- **D25 AI 自装工具目录（home/bin）**：`PathManager::tools_bin_dir()` 固定 `<data_root>/bin`；`run_command` 子进程 PATH 前缀注入该目录（不改系统 PATH）；启动默认预装 uv 与 Node.js/npm/npx 绿色包（`agent.bootstrap_tools = true` 可关闭，安装失败不阻断启动）；系统提示词同步约束 AI 安装位置
- **D24 TUI Codex CLI 化（P1-P3）**：
  - P1 命令注册表 `src/tui/command_registry.rs`：23 命令统一管理（本地 18 + Router 5；`/skills` 为 `/skill` 别名）+ `InputMode{Normal,Palette,Selection}` 状态机；未知斜杠命令给相近建议、不再当普通文本外发；`ApiEvent::Thinking` 空实现修复（💭 折叠尾行展示）
  - P2 多行 composer `src/tui/composer.rs`（自研，tui-textarea 依赖 ratatui ^0.29 与 0.30.2 不兼容）：字符级光标、中文双宽软折行、>8 行内部滚动、输入历史；**Shift+Enter / Ctrl+J 换行**；bracketed paste（crossterm `bracketed-paste` feature，多行粘贴不误提交、100k 截断）
  - P3 选择弹窗 `src/tui/selection.rs` + 命令面板 Codex 风格重写：`/model use` 无参开提供商选择（★ 标当前、数字直达），确认走既有 router 链（纯 UI 壳，切换/熔断/持久化逻辑零改动）
  - **P4 补做**：`Ctrl+T` 完整会话记录弹窗（`src/tui/transcript.rs`，快照 + 滚动）、底部 footer（快捷键 + Context 估算/窗口）、运行活计时分钟格式（`1m 05s`）
  - **P5 第一批（完整输出可诊断）**：`ApiEvent::ToolResult` 携带完整输出；聊天区 head+tail 预览（前 6 行 + 末 4 行 + `… +N lines`）；`Ctrl+T` transcript 展示「完整工具输出」
  - **footer 修正**：Context 指标改为 D23 折叠预算；router 模式优先读活跃全局 Context，修复估算恒为 0 和「模型上下文大小」误导
  - **思考流修复**：`provider/transport.rs` 的 `reasoning_content` 空实现接通，TUI 可看到模型思考过程；新增 `/acp` 直接查看 Context 折叠账本状态
- **D23 Context 折叠账本**：billion-context 式可逆压缩——FoldBlock + `compress`/`decompress`/`search_context`/`acp_status` 四工具（`src/tools/acp_tools.rs`）+ `core/context_fold.rs` 持久化（blocks.jsonl）+ 软 nudge/硬兜底混合触发 + 缓存计量
- **`/model` 命令族三合一**：`list`（池内 provider 优先+★ 标当前）/ `use <name>`（切换 + 熔断重置 + 粘性 + 持久化到 config.toml）/ `set <model>`（运行时 + 持久化）；`Transport` trait 新增 `set_provider/provider_names/current_provider` 默认实现（向后兼容）

### 修复
- **TUI 日志盖屏**：`init_logging` 的 `MultiWriter{stderr+文件}` 对全模式统一生效，TUI 下 stderr 日志从光标处打印直接盖住输入框（ratatui diff 渲染不自动修复）。引入 `LogMode{Tui,Cli}`——TUI 仅写文件，CLI/向导/守护进程保持 stderr+文件；顺带 panic hook 先恢复终端再打印（`350a7de`）
- **401/轮换故障**：`ProviderConfig.weight` serde default 吞掉主 provider 缺省 10 致 1:1:1 轮转 + `chat_stream` 单发单选无重试。weight 改 `Option<u32>`（主 10 / 备 1 缺省）；pool 引入**粘性调度**（sticky，选中保持直到失败）+ `chat_stream` 指数退避重试与故障转移（`79bf940`）
- 单测非确定性根因（机器级临时区耗尽）、SSE 吞错限流告警、`HeaderValue` panic 转 `InvalidApiKey` 错误、Kahn 拓排悬空边 panic 兜底（P0 批次 `23f2bb8`）
- **`/clear` 渲染缓存**：清屏时同步失效 `RenderCache`（补上 `clear()` 设计意图的调用点，消除 dead-code 警告；`c7007f3`）

### 文档
- P3 文档事实性校正（测试数/规模统计/通道事实/CI 加固，`1000a57`）；D21/D22/D23/D24 决策文档；README/FEATURES/AGENTS 同步本轮全部改动

## v0.8.2 — 2026-10-27

### 移除
- **Web 通道整体删除**：src/channel/web/（axum 内嵌聊天页 + /api/chat + /api/reply）为不可用半成品（send_message 空实现、
replies 缓存无写入方、全仓库无调用方、admin_token 从不校验、含教育版遗留 course_suffix），且 gateway 无注册分支、配置无 [channels.web]。文档同步为 5 渠道（TUI/微信/企微/Telegram/QQ）。

## v0.8.1 — 2026-10-27

### 移除
- **GUI 通道整体移除**（v0.7.41 引入的方案 A 图形客户端）：删除 src/channel/gui/（mod/page/sink）、src/bin/rhermes_gui.rs 与 [[bin]] rhermes-gui；
run_gui_app() 入口、gateway 的 gui 通道注册/状态展示/启停命令、GuiConfig/[channels.gui] 配置段、GUI_TOKEN 读取、router 的 GuiSink 分支全部移除；axum 裁剪 ws feature。smoke-gui/ 冒烟目录随 GUI 一并废弃。

## v0.8.0 — 2026-10-27

### 移除教育版（breaking）
- **删除 `src/edu/` 全模块**（P2P 教学班、师生认证、反思闭环、教师仪表板）及 `tests/edu_p2p_e2e.rs`
- **删除 `rhermes-stu` / `rhermes-teacher` 两个 bin** 与对应 CLI（`rhermes edu ...`、teacher/stu 命令族）；`src/bin/` 仅剩 `rhermes_gui.rs`
- **依赖瘦身**：移除 iroh / iroh-gossip / iroh-blobs / blake3 / hex / bytes / anyhow / postcard
- **代码摘除**：`Config.edu`（EduConfig 族）、SessionRouter 的 edu 切课/分流/班级推送、AgentSession 的学习模式白名单与反思闭环、init 向导教育配置项、TUI edu 斜杠命令
- **`/learn` 知识库学习模式完整保留**（kb_* 工具、SM-2 复习、图谱、Bento 面板），不受影响
- 部署目录 `e:\ai\stu\`、`e:\ai\teacher\` 为旧版遗留，保留不动，不再更新

## v0.7.41 — 2026-10-15

### 修复
- **上下文自动压缩从未触发**（`core/context.rs`）：`approx_tokens` 缓存字段的唯一写入者 `build_request_body` 不在生产路径上被调用，导致 `needs_compress` 恒为 false、80% 阈值压缩逻辑整体为死代码。改为实时 `estimated_tokens()`，压缩链路恢复可达
- **`extend_prefix` 产出非法 JSON**：早期实现直接往已冻结的 prefix bytes 尾部拼接裸文本。改为并入 layer3（volatile）后重新 `freeze()`，保证 `immutable_prefix` 始终是合法的 system 消息 JSON
- **volatile 层从不进请求体**：`all_messages()` 改用 `prefix_mgr.full_system_prompt()`（layer1+layer2+layer3）注入 system 消息，替代只含 layer1 的 `system_prompt`
- **工具路径逃逸**（`tools/builtin.rs`）：旧实现只做字符串 `starts_with` 检查、却用未规范化的原始路径实际读盘。新增 `resolve_within_workspace` / `resolve_within_roots` 双重校验（lexical normalize 消解 `..` + 已存在祖先 canonicalize，防 junction / 8.3 短名 / 符号链接逃逸）；读类工具放行 data_root，写类工具保持原边界不放行。liteparse 与 office 三个工具（excel/word/pptx）同步接线

### 加固
- **测试全局状态隔离**：`GLOBAL_WORKSPACE`（`OnceLock`）被 dispatcher / builtin / office 三个测试模块以不同语义初始化，导致「单独跑全过、混在全量跑必挂」的顺序依赖失败（office 两个 roundtrip 与 dispatcher 四个用例全量跑必挂）。三个模块统一为「以全局量当前值为临时目录基址 + 显式初始化」，`root_for_test()` 确保返回的根目录真实存在；437 项单测在 1 / 4 / 默认线程数下均稳定全绿
- **企微长连接**（`channel/wecom/stream.rs`）：`req_id` 随机源从 `subsec_nanos()%36` 改 `rand::random()`；subscribe ack 判定改为 `req_id` 精确匹配或 cmd 匹配；`heartbeat.reset()` 消除首次 tick 与 subscribe 的竞争；`force_close()` 主动 abort 后台任务，释放「机器人唯一长连接槽位」；**修复真机 payload 字段名臆测**——单聊实际只有 `chattype`+`from.userid`，旧代码猜测的 `chatid`/`sender` 导致消息 100% 丢弃；handler 注册提前到 `connect()` 之前修竞态。附约 400 行回归测试（含 3 个 mock ws 网关）

### 工程
- `.gitignore` 补充 `test-output.txt`、`Microsoft/`（PowerShell 缓存）、`.acl-reports/`（ACL 诊断报告）

### 文档
- 新增 [`docs/decisions/D20-edu-transport-split.md`](decisions/D20-edu-transport-split.md)：edu 传输层可插拔可行性验证 —— iroh 三件套引入 184 个 crate（占依赖图 21%），但**生产代码硬耦合仅 2 处**（`model.rs` 的 `SectionKey.teacher` 字段与构造器），用 Cargo feature 门控即可摘除，无需 IPC

## v0.7.40 — 2026-10-04

### 修复
- **企微长连接 TLS 切 `native-tls`**：复测确诊企微网关按 **TLS ClientHello 指纹**区别对待 —— python ssl（OpenSSL + ALPN `http/1.1`）连续 5 次成功，而 rustls/ring 连上即被 reset。`tokio-tungstenite` 特性由 rustls 改 **native-tls**（Windows SChannel），`reqwest` 同步调整

## v0.7.39 — 2026-10-02

### 工程
- **固化安全与工程约定**：临时诊断/探针脚本**不得放进 `tests/`**（cargo 会把该目录每个 `.rs` 编译为集成测试目标，语法错误即阻断全量测试）；任何 API Key / Secret 不写入仓库文件（含测试、示例、日志）

## v0.7.38 — 2026-10-02

### 修复
- 修复企微原生客户端 **rustls CryptoProvider panic**
- 企微通道补 `Channel::status()` 覆写 —— 否则 `ChannelManager` 拿到默认实现（全 `false`），gateway「等待通道就绪」固定**空等 30 秒**、状态栏恒显 `⏳ wecom`

## v0.7.37 — 2026-10-02

### 修复
- **确诊并根治企微长连接失败**：弃用第三方 `wecom-aibot-rust-sdk`，改为**自研原生客户端** `NativeStreamApi`（协议帧与官方完全同构；trait 隔离使替换只动通道层）

## v0.7.36 — 2026-10-02

### 清理
- **删除死代码 `src/cost.rs`（560 行）** —— `CostController` / `ModelTier` / `CostPreset` 等全项目零引用

## v0.7.35 — 2026-10-02

### 改进
- 企微配置向导的 Secret 改为**明文输入**，便于粘贴后核对完整性（此前的 `853000` 类凭证错误多为复制不完整）

## v0.7.34 — 2026-10-02

### 变更
- **移除企微 `poll` 模式**，只保留 API 模式长连接；旧 webhook + 自建应用 `message/list` 轮询链路整体删除。存量 `mode = "poll"` 经 `#[serde(other)]` **静默映射为 `stream`**

## v0.7.33 — 2026-10-02

### 改进
- 企微认证失败**详情透传**：服务端 `errcode` / `errmsg` 直接呈现给用户，不再只报「连接失败」

## v0.7.32 — 2026-10-02

### 修复
- 修复企微认证校验在 **async 上下文 panic**（`blocking_lock` 的使用限制）

## v0.7.31 — 2026-10-02

### 修复
- 修复企微长连接「**假成功**」：`connect` 从「发出订阅帧即返回」升级为**等待认证确认**（ack `errcode=0` 才算成功）

## v0.7.30 — 2026-10-02

### 变更
- **D19 配置统一**：企微所有入口切换长连接（API 模式），webhook 全部退役

## v0.7.29 — 2026-10-02

### 新增
- **D19 P1**：企微智能机器人长连接通道（首发基于第三方 SDK，本地 ws mock 全链路验证）

## v0.7.28 — 2026-10-02

### 文档
- 新增 D19 设计：企微机器人切换智能机器人长连接（stream 模式，免回调）—— 补齐 `docs/decisions/D19-wecom-stream.md`
- **文档-代码一致性全量审计**（`ca9d443`）：修正 24 篇 + 补写 `docs/modules/` 8 篇 + 新增 `docs/doc-code-audit-report.md`

### 新增（教育版）
- **S2.3 推送驱动 + `/class` 学生命令族** —— 课堂接入三端可用（`aebeb33`；该提交信息标注为 v0.7.27，但实际位于 tag `v0.7.27` **之后**，未随该 tag 发布）

## v0.7.27 — 2026-10-01

### 文档
- learn 用户指南修正：初始化命令纠错（`setup` → `init`）、新增「三个初始化别搞混」对照表、补微信端导入说明

## v0.7.26 — 2026-10-01

### 文档
- learn 用户指南新增「导入知识库快速开始」章节

## v0.7.25 — 2026-10-01

### 修复
- **学习模式答题后 Agent 无响应**：模型返回空文本时静默结束 → 增加空响应兜底（最多补问 2 次）

## v0.7.24 — 2026-10-01

### 修复
- `/summary` 与 `/stop` 时同步更新知识图谱与 Bento 战绩

## v0.7.23 — 2026-10-01

### 修复
- `/learn` 建库时库名被 LLM 改写为英文 / 下划线

## v0.7.22 — 2026-09-30

### 新增（D18 P2 / P3）
- **P2 技能生命周期巡检**：`Curator::run_with_judge()` —— 判断层结论置信达标时覆盖时间规则，未达标 / 失败 / 未启用一律回退
- **P3a 修复可信度门控**：仅当修复产出 tool_calls 时用 noul 判定（阈值 0.75），只有明确不可信（p ≤ 0.25）才注入纠正重试
- **P3b 学习反思三档位**：0.25 / 0.6 / 0.95（禁插值；失败保持启发式分数）
- **P3c 搜索结果预筛**：一次 fan-out 判定全部结果，p < 0.5 滤除；过滤后为空则回退全量
- `Judge::min_confidence()` 暴露门控阈值

### 修复
- 知识图谱中文文件名被改写为下划线

### 文档
- 新增 learn 用户指南（详细版，含 FAQ 与实操剧本）

## v0.7.21 — 2026-09-28

- D18 P1 端到端测试：winnow@11435 生产链路验证通过

## v0.7.20 — 2026-09-28

### 新增
- **D18 P1**：记忆保存判断接入判断层（生产端点）—— 判定为临时信息则跳过落库（fail-open）

## v0.7.19 — 2026-09-28

- D18 P0 门槛测试支持端点 / 模型参数化，winnow:e4b 评估通过

## v0.7.18 — 2026-09-27

### 新增
- **D18 判断层基础设施**：新增 `src/judge/` 模块（`Judge` / `Question` 三变体 / `JudgeClient` / `TypedAnswer`）+ P0 门槛测试

## v0.7.17 — 2026-09-27

### 变更
- 全仓库行尾统一为 LF
- 文档同步代码现状；新增 D18 Jev 判断层决策方案

## v0.7.16 — 2026-09

### 新增
- **教师端 AI 答疑循环**（`spawn_answer_loop`）：收到学生提问自动调 LLM（60s 超时）并以 `Answer` 广播回班

### 修复
- 教师 AI 答疑四项修复

## v0.7.15 — 2026-09-16（S2.2）

### 变更
- **REPL 迁移为第一个 `SectionHost` 驱动**：`run_live` 改为 `SectionHost::start(session)` → `repl(&host)`；
  本地 `render_event` 删除，统一走 `host::render_event`；`ask` / `chat` 走 `host.ask` / `host.chat`

### 验证
- CLI 黑盒冒烟输出与 v0.7.13 逐字一致；全量 404 测试通过

## v0.7.14 — 2026-09-16（S2.1）

### 新增
- **`src/edu/host.rs` — SectionHost**：驱动无关的教学班会话宿主。`HostCommand` 进 / `HostEvent` 出
  （broadcast 多订阅者），驱动不再直接接触 `StudentRuntime`
- 纯函数 `build_labels` / `translate` / `render_event`（输出与 v0.7.13 逐字一致）
- 15 条单测 + 1 个含负控的 e2e

## v0.7.13 — 2026-09-16

### 修复（真机 CLI 冒烟暴露的 3 个缺陷）
- `EduStore::open` 不创建父目录 → 便携目录首次运行失败
- `init-teacher` 被通用 `init` 顶掉（clap 变体重名）→ 显式 `#[command(name = "init-teacher")]`
- `student add` 按位置读 argv（4 / 5 参数混淆）→ 抽出纯函数 `parse_student_add`
- `identity::sanitize` 纯中文名退化问题

## v0.7.12 — 2026-09-16

### 新增
- **edu 身份持久化**：`edu_identities/<owner>.key`，一把钥匙进多个班
- **配置驱动**：`[edu.teacher]` 持久化凭据 + `[[edu.student.teachers]]` 多老师清单 + `[[edu.teacher.serve]]` 托管清单

### 修复
- 撤销 / 待认证混淆；`TopicRotate` 只报纪元不带新 topic；iroh `after_handshake` 双向调用 → 白名单只在 Server 侧强制；学生先拉白名单再订阅 Topic

## v0.7.11 — 2026-09-16

### 新增
- **edu 多老师拓扑**：`SectionKey { teacher: EndpointId, section_id }` 全局班键 —— 一位学生可同时接入多位老师、互不串台

### 修复
- 轮换丢发送槽、撤销误伤他班、`WhoAmI` 串班

## v0.7.10 — 2026-09-15

- edu P2P 端到端联调：补齐客户端 + 修复 4 个真实缺陷

## v0.7.9 — 2026-09-11

### 新增
- **edu 去中心化 P2P 教学班通信**：iroh 双 ALPN（`/class-auth/1.0` 开放 + `/class-app/1.0` 受控）、
  Topic 隔离（`BLAKE3("rhermes-section-topic" ‖ seed ‖ epoch)`）、iroh-blobs 作业文件分发、
  R3 组合撤销（落库 + 轮换 epoch + 旧 Topic 广播 + 新表签名广播）

## v0.7.8 — 2026-09-11

### 新增
- `/learn` SM-2 难度系数 EF（调和式）：`EF' = EF + 0.1 − (5−q)(0.08 + 0.02(5−q))`，钳 [1.3, 2.8]
- Bento 待复习面板

## v0.7.7 — 2026-09-10

### 新增
- `/learn` 遗忘曲线（间隔复习）：`retention = 2^(-Δt/S)`，S 分档增长因子 ×2.5 / ×2.0 / ×1.5 / ×0.7，钳 [0.5, 180]
- 可配置复习红线 `[knowledge].review_floor`（默认 60）
- 图谱按有效掌握度自动变浅

## v0.7.6 — 2026-09-04

- 图谱文字对比度修复 + `/learn` 持续教学 + 学习进度复位

## v0.7.5 — 2026-09-03

- `/learn` 建库进度心跳：每分钟推送实时进度（TUI 因有进度条而跳过）

## v0.7.4 — 2026-09-03

- `/learn` 建库闭环校验：节点数不足自动重试（最多 3 次，最少 5 节点）

## v0.7.3 — 2026-09-03

- `/learn` 知识库导出与导入（`.kb.json`）—— 备份 / 换机 / 分享

## v0.7.2 — 2026-09-01

### 修复
- `/learn` 大文件内容丢失 → `kb_append` 分段读取（`CHUNK_CHARS = 20000`，>24000 字符落盘后逐段读）

## v0.7.1 — 2026-08-30

### 新增
- **OmniRoute 适配**：DSML tool_calls 解析 + Provider 权重 + think 过滤
- `/learn` 支持目录建库；session 懒创建；调试日志

### 修复
- 学习模式 kickoff 统一加「不展示思考过程、回复全部中文」指令
- 工作目录绝对路径解析；ProviderPool 改为**主 provider 优先**路由
- 配置模板补 `providers.omniroute` 与默认 URL

## v0.7.0 之前（未打 tag 的过渡期）

- `/learn` 知识库学习系统落地：图谱点亮 + 引导式学习 + Bento 战绩
- `/learn /stop` 全通道支持；`/summary` 阶段总结
- **TUI 作为 Gateway 的一个 channel**（D13 统一会话架构）
- TUI 统一 channel 后，`/learn` 在 Telegram / 企微 / 微信 / QQ 均可使用
- edu 分支合并入 master

## v0.7.0 — 2026-08-18

### 新增
- **Extism Host Functions 安全网关**（P28 核心）：`src/tools/wasm_host_functions.rs`
  - 6 个宿主函数：`host_log`（永远注册）/ `host_http_get` / `host_http_post` / `host_read_file` / `host_write_file` / `host_exec`（默认禁用）
  - 每插件权限声明 `<name>.host.toml`（allowed_hosts / allowed_paths / allow_exec），无声明 = 最小权限纯计算
  - 域名白名单支持 `*` / `*.example.com`；路径白名单 canonicalize 防 `../` 逃逸
  - Manifest 强制内存上限 + 超时；Wasm execute 改走 `spawn_blocking`
- **统一 Plugin 系统**（P28，commit cc5c39e）：`src/plugin/` 四文件
  - `Plugin` trait：`descriptor()` / `execute()` / `health()` / `reload()`
  - `PluginRouter`：RwLock 注册表 + 全局 OnceLock 单例
  - `ExtismPlugin`（复用 WasmPluginTool + host functions）与 `SkillMdPlugin`（SKILL.md frontmatter）两种适配器
  - `plugins/registry.toml` 显式声明优先（per-plugin 权限），无配置时目录扫描（向后兼容）
  - `run_plugin` 内置工具：`__list__` 列出插件，Agent 可直接调用
- **MCP P2 协议扩展**
  - `notifications/tools/list_changed` 自动热刷新（tools 改 `Arc<RwLock>`，后台 task 重拉 tools/list）
  - `resources/list` + `resources/read` 支持（`McpResourceInfo` / `list_resources()` / `read_resource()`）
- Wasm 插件 `load_with_access()`：权限显式注入（registry.toml 场景）

### 变更
- 版本 0.6.9 → 0.7.0
- extism 依赖确认实际解析 1.30.0（Cargo.toml 声明 "1.5"）
- `McpAdapter::tools()` 返回 `Vec<McpToolInfo>` 快照（原 `&[McpToolInfo]`），支持热更新后读取

### 测试
- 246 → 267（+21：host functions 权限 7 + Plugin 系统 11 + 其他 3），全部通过

## v0.2.0 — 2026-06-02

### 新增
- **15 个内置工具**：read_file / write_file / search_content / run_command / glob / get_current_time / web_search / web_fetch / delegate_task / run_skill / skill_list / skill_search / skill_create / skill_patch / read_pdf
- **三段式 Context 架构**：stable + volatile + history，最大化 prefix cache 命中率
- **Context 自动压缩**：80% 阈值自动触发 6 段结构化摘要
- **记忆系统**：SQLite + FTS5 全文搜索，自动召回/写入
- **技能引擎**：Markdown playbook，CRUD，使用统计，进化建议
- **子 Agent 系统**：delegate_task 委托独立 Agent 执行
- **会话持久化**：Ctrl+Q 保存，-r 恢复
- **调试系统**：SessionDebug + rhermes debug export
- **输入排队**：响应期间可输入，自动排队等待
- **search_content 改用 ripgrep 库**：自动跳过二进制/.gitignore
- **配置化**：DisplayConfig / DebugConfig / AgentConfig
- **系统提示词**：14 个工具列表 + 自进化规则

### 修复
- 子进程 stdin 抢占 TUI 键盘输入
- UTF-8 字符边界 panic（truncate 函数）
- 工具结果截断过小（2000→15000 字符）
- 模型重复调用同一工具

### 变更
- 版本 0.1.0 → 0.2.0
- 仅支持便携式模式
- 添加 /version 命令

### 测试
- 119 个单元测试，全部通过

---

## v0.1.0 — 2026-05-30

初始版本：项目骨架 + PathManager + 基础 TUI
