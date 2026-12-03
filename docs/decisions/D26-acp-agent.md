# D26: ACP Agent 模式 — 完整 Agent Client Protocol 支持

日期：2026-12-03
状态：**实施中** — P0 已落地（`rhermes acp` 骨架 + initialize/session/new/prompt/cancel + 流式映射，冒烟全通）；P1 fs/terminal 代理 + 权限闸门已落地（回退路径闸门化冒烟通过）；待 P1 收尾 mcpServers 接入，P2/P3 按计划。

## 0. 背景与调研结论

ACP（Agent Client Protocol）是 Zed 主导的开放协议，标准化「编辑器/客户端 ↔ 编码 Agent」通信（MCP 连工具，ACP 连 agent，互补）。调研核自 [agentclientprotocol.com](https://agentclientprotocol.com) spec v1 与 crates.io：

- **传输**：JSON-RPC 2.0 over stdio，**换行分隔 UTF-8 JSON**（无 Content-Length 头，比 LSP 简单）；HTTP/WebSocket 仅 RFD，不做
- **生命周期**：`initialize`（协商 protocolVersion=1 + 双方能力）→ `session/new`（cwd + mcpServers → sessionId）→ `session/prompt`（ContentBlock[] → stopReason: end_turn / max_tokens / max_turn_requests / refusal / **cancelled**）→ `session/cancel` 通知；可选 `session/load`、`session/resume`、`session/set_mode`、`authenticate`
- **推送**：`session/update` 通知，sessionUpdate 判别值约 19 种（agent_message_chunk / agent_thought_chunk / tool_call / tool_call_update（kind: read/edit/execute…、status: pending/in_progress/completed/failed、可带 diff）/ plan / available_commands_update / current_mode_update / usage_update / compaction_update 等）
- **反向调用**：Agent 可调 `session/request_permission`（allow_once/allow_always/reject_once/reject_always；**记住选择是 Agent 的责任**）、`fs/read_text_file`、`fs/write_text_file`、`terminal/create|output|wait_for_exit|kill|release`、`elicitation/create`（后两者需能力协商）
- **Rust SDK**：官方 [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol) v5.6.1（SDK 1.0，Apache-2.0），Agent/Client/Proxy 角色 trait + stdio 连接器 + **TCK 兼容性测试**；版本迭代快（95 个版本）→ Cargo.lock 锁定
- **生态**：Gemini CLI 原生、Claude Code / Codex 官方适配器；客户端 Zed / JetBrains / Neovim / VS Code / Emacs 等 50+

**现状**：项目内 "ACP" 命名已更名 **BCP**（见 `D23-context-fold.md` 更名注记），"ACP" 之名专为本协议保留。RHermes 的 MCP 客户端同为换行分隔 JSON-RPC stdio，帧层经验直接复用。

## 1. 已拍板的四项架构决策

| # | 决策 | 结论 |
|---|------|------|
| D1 | 文件/终端类工具执行位置 | **代理给 ACP 客户端**：客户端声明 fs/terminal 能力时，`read_file`/`edit_file`/`write_file` → `fs/*`，`run_command` → `terminal/*`（编辑器可展示 diff 并应用更改）；grep/glob/web/office/knowledge 等无对应 ACP 原语的工具保持内置执行。客户端**未声明能力时回退内置工具**（内置实现保留，不删） |
| D2 | 权限默认策略 | **标准分级**：写文件与执行命令必须 `session/request_permission`；读类静默放行；`allow_always`/`reject_always` 按会话记忆（协议规定客户端不管记忆）。config 可覆盖：`[acp] permission = "standard" \| "yolo"` |
| D3 | 多会话 | **本次一并做掉**：废除 D23 遗留的全局 Context 单例，改 per-session 路由（SessionRouter 先例）；多 `session/new` 并发安全 |
| D4 | 发版 | 完成即发 **v0.8.4**（TCK 全绿 + Zed 实测通过为发版门槛） |

其余未问自决的小决策：只实现 **protocol v1**（v2 为 unstable preview）；`authenticate` 不支持（API Key 走本地 config.toml/.env，声明能力即可）；只做 Agent 角色不做 Client 角色；`elicitation/create` 列为可选后续。

## 2. 分阶段实施

### P0 — 骨架与核心链路（~1.5 天）

1. `Cargo.toml`：+ `agent-client-protocol`（feature: stdio/process/schemars）
2. `src/core/debug.rs` 日志：+ `LogMode::Acp`（stdout 专属协议、日志只写文件；panic hook 同纪律）
3. `src/lib.rs`：+ `Commands::Acp` 子命令 → `src/acp/`（新模块）stdio server loop（tokio）
4. `initialize`：回 protocolVersion=1 + agentCapabilities（`load: false` 起步，P2 翻开）
5. `session/new`：cwd 落地；新建 `AcpSession`（AgentSession + per-session Context + 权限记忆表）；**per-session Context 路由**（`core/context_fold.rs` 全局单例 → 会话键控注册表；TUI 路径同步迁移，见 §3 风险）
6. `session/prompt`：ContentBlock → AgentSession 流式执行
7. `EventSink → AcpSink`：on_chunk→agent_message_chunk；思考流→agent_thought_chunk；on_tool_calls→tool_call(in_progress)；on_tool_result→tool_call_update(completed/failed，输出截断规则)；on_usage→usage_update；on_done→prompt 返回（**必须晚于全部 update**）
8. `session/cancel`：AgentSession 暴露取消钩子（复用 TUI ESC 路径）→ 以 `stopReason=cancelled` 正常收束（禁止返回错误）

### P1 — 工具代理与权限闸门（~1.5 天）

9. `src/acp/tools_proxy.rs`：FsReadProxyTool / FsWriteProxyTool / TerminalProxyTool——客户端能力声明时注册替代内置同名工具，未声明时回退（D1）
10. 权限闸门：ToolDispatcher 前置 hook，按分级表（D2）触发 `session/request_permission`；阻塞等待应答需处理取消/超时；allow_always 记忆入 `AcpSession`
11. `session/new` 下发的 **mcpServers** 喂给既有 `src/mcp/`（stdio 传输必须支持；会话级 MCP 实例管理）
12. 工具输出 contentBlock 封装 + 截断 + 绝对路径/1-based 行号约定

### P2 — 会话与体验补全（~1.5 天）

13. `session/load` + `session/resume`：映射既有会话持久化（SQLite/JSON），历史回放为 user/agent 消息序列
14. `compaction_update`：BCP 折叠账本事件透出（折叠发生时通知客户端）
15. `available_commands_update`：24 条 TUI 命令的合适子集
16. `session/set_mode` + `current_mode_update`：映射 `/model use`（provider 切换）
17. `agentCapabilities.promptCapabilities`：metadata / contextEdit 按需翻开

### P3 — 验证与发布（~1 天）

18. 官方 **TCK** 全绿（工作区外跑，规避沙箱镜像路径限制）
19. **Zed 实测清单**：流式上屏 / diff 展示与应用 / 权限弹窗与 always 记忆 / 取消 / 多会话并发 / 会话恢复 / mcpServers 注入
20. D26 文档收口（实施结果 + 偏差）+ AGENTS/CLAUDE/README/FEATURES/CHANGELOG 同步
21. **发版 v0.8.4**：Cargo 版本、CHANGELOG 定版、`cargo build --release` 部署 `e:\ai\new\`、tag 推送

## 3. 风险与对策

| 风险 | 对策 |
|------|------|
| 全局 Context 单例废除波及 TUI/网关既有路径 | 注册表迁移与 TUI 回归测试同批做；出错可临时双轨（ACP 用注册表、TUI 沿用单例） |
| request_permission 阻塞与取消竞态 | 应答等待挂入 tokio select，cancel 到达即按 reject 处理 |
| SDK 高频迭代 | Cargo.lock 锁定小版本；升级显式提交 |
| stdout 污染（日志/panic/子进程继承句柄） | LogMode::Acp + panic hook；terminal 代理走客户端进程，天然隔离 |
| 工作区内 cargo test 被沙箱拦截（本会话已知） | 测试二进制复制到工作区外运行；TCK 同法 |

## 4. 验收

1. `rhermes acp` 被 Zed 拉起完成一轮完整编码会话（流式 / diff 应用 / 权限 / 取消）；
2. 多 session 并发互不串扰（Context/权限记忆/MCP 按会话隔离）；
3. 官方 TCK 全绿；
4. 客户端无 fs 能力时回退内置工具，功能不劣化；
5. 全量 `cargo test`（工作区外）516+ 通过，release 部署铁律执行。

## 5. 明确不做（v0.8.4 范围）

HTTP/WebSocket 传输（spec 仅 RFD）、protocol v2（unstable）、Client 角色、OAuth authenticate、elicitation 向导集成（列可选）、Web/GUI 客户端。
