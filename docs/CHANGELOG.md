# CHANGELOG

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
