# RHermes 架构总览

> 多 Provider 终端 AI Agent · Rust 2024 edition · **123 个 `.rs` 文件 / 68,260 行** ·
> **39 个内置工具** + MCP 动态 + Wasm 插件 · 自进化技能系统 · Jev 判断层 · 知识库学习
>
> 本文对应当前代码：**v0.8.7**（`Cargo.toml`，工作区当前版本）。文中数字为 `wc -l` 口径（含空行），权威计数见 `codegraph.md`。

---

## 一、整体架构（分层）

```
┌─────────────────────────────────────────────────────────────────────┐
│  main.rs / lib.rs              clap CLI（rhermes）│
├─────────────────────────────────────────────────────────────────────┤
│  接入层                                                              │
│   tui/          ratatui 终端 UI（主入口）                             │
│   channel/      Channel trait + 5 渠道（微信/企微/TG/QQ/TUI）      │
│   gateway/      无 TUI 守护进程（多通道常驻 + 状态文件）                 │
│   scheduler/    cron 定时任务（gateway 模式）                          │
│   acp/          ACP Agent 模式（stdio JSON-RPC，被 Zed 等编辑器拉起，D26） │
├─────────────────────────────────────────────────────────────────────┤
│  路由与编排                                                          │
│   agent/router.rs   SessionRouter — 按 `channel:chat_id` 隔离会话，     │
│                     再按课程上下文分流；拦截 /learn /stop /summary 等   │
├─────────────────────────────────────────────────────────────────────┤
│  智能体核心                                                          │
│   agent/session.rs   AgentSession — 主循环（Context/工具/记忆/进化）    │
│   agent/memory*.rs   三层记忆 + 外部 Provider 编排                     │
│   agent/skill.rs     SkillEngine — Markdown playbook                 │
│   agent/curator.rs   技能生命周期（30/90 天三态）                      │
│   agent/repair.rs    Tool-Call 修复管线（4 工序）                      │
│   agent/guardrails.rs 校验 + 纠正消息                                  │
│   agent/task.rs      子 Agent / 自动提炼                              │
│   judge/             Jev 判断层（fan-out 结构化判断，纯增益）           │
├─────────────────────────────────────────────────────────────────────┤
│  Provider 层         api/ 事件模型 + provider/ 池·熔断·传输             │
├─────────────────────────────────────────────────────────────────────┤
│  工具系统            tools/ 39 内置 + MCP + Wasm/SKILL 插件           │
├─────────────────────────────────────────────────────────────────────┤
│  领域模块             knowledge/（知识库学习）    │
├─────────────────────────────────────────────────────────────────────┤
│  基础设施       core/（config·context·fold·path·http·cache·archive·scope·bootstrap）    │
│                      judge/（判断层）debug.rs（调试） init.rs（向导） │
└─────────────────────────────────────────────────────────────────────┘
```

---

## 二、模块地图

| 模块 | 文件 | 行数 | 职责 | 专项文档 |
|------|:---:|-----:|------|---------|
| `tools/` | 34 | 18,471 | 工具注册/调度/内置实现（11 域模块）/搜索/Office/审批分级/钩子 | 本文 §六 |
| `agent/` | 10 | 10,643 | 智能体核心 | `guardrails.md` |
| `channel/` | 12 | 4,842 | 五渠道接入 | `modules/channel.md` · `wechat-setup.md` |
| `tui/` | 16 | 9,918 | 终端界面（ratatui 0.30 + 渲染缓存，6 域模块） | 本文 §三 |
| `core/` | 12 | 7,387 | 配置/上下文/折叠账本/路径/HTTP/缓存/归档/会话作用域/工具预装/Secrets/锁恢复 | 本文 §十 |
| `knowledge/` | 5 | 2,806 | 知识库存储/图谱/Bento | `learn-*.md` 3 篇 |
| `mcp/` | 9 | 3,489 | MCP 客户端（三传输 + 工具热刷新 + resources 工具） | `modules/mcp.md` · 本文 §七 |
| `provider/` | 4 | 1,673 | Provider 池/熔断/粘性调度/加权轮询 | `modules/provider.md` · 本文 §五 |
| `acp/` | 4 | 1,795 | ACP Agent 协议（stdio JSON-RPC） | `decisions/D26-acp-agent.md` |
| 根级 | 5 | 2,984 | `lib.rs`(1124) `init.rs`(930) `install_ops.rs`(575) `debug.rs`(351) `main.rs`(4) | 本文 §十 |
| `api/` | 1 | 1,192 | OpenAI 兼容请求/响应/事件模型 | 本文 §五 |
| `gateway/` | 3 | 1,524 | 守护进程 + 配置向导 + 分车道 | `modules/gateway.md` · 本文 §三 |
| `plugin/` | 4 | 768 | 统一插件系统（Extism/SKILL.md） | `modules/plugin.md` · 本文 §七 |
| `judge/` | 3 | 724 | Jev 判断层 | `modules/judge.md` · 本文 §四.7 |
| `scheduler/` | 1 | 239 | cron 定时任务 | `modules/scheduler.md` · 本文 §三 |
| **合计** | **123** | **68,455** | | |

> 📂 **模块级文档**见 `docs/modules/`：`scheduler.md` · `plugin.md` · `mcp.md` · `provider.md` · `judge.md` · `gateway.md` · `channel.md`。

---

## 三、接入层

### 3.1 `channel/` — 统一通道抽象

`Channel` trait（`channel/mod.rs:120`）：

```rust
async fn start(self: Arc<Self>, inbound_tx, shutdown_rx) -> JoinHandle<()>;
async fn send_message(&self, chat_id: &str, text: &str) -> Result<()>;
fn  name(&self) -> &str;
async fn send_formatted(...)   // 默认回退纯文本
async fn login_qrcode(...)     // 默认 None
fn  status(&self) -> ChannelStatus;   // 默认「未连接」
async fn send_typing(...)      // 默认空实现
```

`ChannelManager`：`register` / `start_all` / `broadcast` / `get` / `shutdown` / `all_status` / `write_status_file`（产出 `home/channel_status.json`）。

**渠道成熟度（实测）**

| 渠道 | 状态 | 关键实现 | 备注 |
|------|:---:|---------|------|
| TUI | ✅ | `tui/channel.rs` + 全局 `TUI_OUTBOUND` 队列 | `start()` 是 `pending()` 占位，真渲染在 `App::run()` |
| 微信个号 | ✅ | iLink Bot：扫码 → `bot_token` → `get_updates` 长轮询（2s）；发送 4000 字节分片 | token 存 `home/wechat_token.txt`；二维码实际写 **BMP** 字节（函数名仍叫 `generate_qr_png`） |
| 企业微信 | ✅ | 智能机器人 **WebSocket 长连接**（API 模式，免回调）：`aibot_subscribe` 认证 → `aibot_msg_callback` 收 → `aibot_send_msg` 发 | ping 30s；断线指数退避重连 1s→30s；凭证缺失走 `Disabled`（不静默降级）；⚠️ TLS 必须 `native-tls`（rustls 指纹被网关拒）；⚠️ 打字机流式通路已备但 **Sink 未接线** |
| Telegram | ✅ | `getUpdates` 长轮询 + MarkdownV2 + `sendChatAction` typing | **仅 gateway 模式注册** |
| QQ | ⚠️ | app_id/secret → WSS Gateway + op10/11/0 协议；群 + C2C | 见下「已知缺口」 |

**QQ 已知缺口**：① `gateway setup` 向导不含 QQ（`gateway/setup.rs`（向导只有 wechat/wecom/telegram 三问））；`gateway channel list` / `channel enable|disable qq` 与配置模板 `[channels.qq]` 均已支持，凭证走 `.env`；② 仅 gateway 模式注册，TUI 下无法启用。早期版本 `state_connected()` 恒 `false`、心跳任务重复累积的问题已修复（现基于 ChannelState 如实反映，心跳 ticker 按世代退出）。


> **模式差异**：TUI 模式只注册 `tui` + `wechat` + `wecom`（`lib.rs` 的 TUI 通道注册处）；
> `telegram` / `qq` 只在 gateway 模式可用。

### 3.2 `gateway/` — 守护进程

- `rhermes gateway start` → 注册 wechat/wecom/telegram/qq（`gateway/mod.rs` 的网关通道注册处）→ 扫码 → `start_all` → 等 30s 打印中文状态表 → 起 `SessionRouter` + 调度器 + inbound 消费循环。
- 状态文件 `home/channel_status.json` 每 30s 写一次；PID 文件 `home/gateway.pid`；日志 `home/gateway.log`。
- `gateway stop` 走 `taskkill /F /PID`（Windows）。
- ✅ `channel_list`（`gateway/mod.rs:579`）与 `channel_enable_disable` 均含 qq；⚠️ 仅 `gateway setup` 向导未纳入 QQ（见 §3.1）。

### 3.3 `tui/` — 终端界面

`App`（`tui/mod.rs:61`）持有 `tui_router_mode` / `outbound_rx` / `channel_inbound_tx` / `thinking_buffer` / `show_thinking` 等。
- `tui/markdown.rs` — pulldown-cmark 事件流 + syntect 代码高亮（D21；流式输出期间走 `render_plain` 快路径）
- `tui/qrcode.rs` — `render_ascii_qr` 终端 ASCII 二维码
- D24：`command_registry.rs`（30 命令统一注册表：本地 22 + Router 8 + InputMode 状态机，含 Approval 审批弹窗模式）/ `composer.rs`（多行输入）/ `selection.rs`（选择弹窗）/ `transcript.rs`（Ctrl+T 完整记录）/ `render_cache.rs`（渲染缓存）
- 运行中提交排队 `queued_inputs`（Steer 排队：Done / Error / 取消收尾 / 命令回复到达后 `drain_queued_input` 发下一条；Ctrl+C 全停并清空）
- 审批弹窗：`pending_approval`（`ApiEvent::ApprovalRequest` → `y`/`a`/`n`，等待审批期间不报 stalled）；`render_approval_popup`
- ✅ `ApiEvent::Thinking`（`tui/events.rs:177`）累积进 `thinking_buffer`，Done 时一次性展示（生产者见 §5.2）；`ProviderMeta` 分支（`tui/events.rs:182`）记录 `routed_model` / `latency_ms` 供状态栏（transport 在流结束前发送，见 §5.2）

### 3.4 `scheduler/` — cron 定时任务

Gateway 模式下从 `config.scheduler.tasks` 读 cron 表达式，`cron::Schedule` 计算触发点；每个任务一个 `tokio::spawn` 循环；`Semaphore(max_concurrent_tasks)`（默认 5）限并发；触发时新建独立 `AgentSession` 执行 `prompt`，经 `CaptureSink` 收结果，按 `target = "channel:chat_id"` 推送到通道。启动时对齐到下一整分钟，每轮后 sleep 58s 防重复触发。

---

## 四、智能体核心（`agent/` + `judge/`）

### 4.1 `agent/session.rs`（2116 行）— 主循环

`AgentSession::handle_message()` 是唯一入口，TUI 与所有渠道共用。

**关键常量与行为**

| 项 | 值 |
|----|----|
| 上下文窗口 | `[context].window_tokens`（默认 128000，D23 移入配置）；`compress_ratio` 0.8 / 软 nudge `nudge_ratio` 0.6 / 硬兜底 `hard_ratio` 0.9 |
| 主模型 max_tokens | 4096（压缩摘要 1024） |
| 流式超时 | 120s |
| 轮次上限 | `max_rounds` 默认 50 |
| 全局工具调用上限 | `MAX_TOTAL_TOOL_CALLS = 200` |
| 空响应兜底 | 最多补问 2 次（v0.7.25） |
| 工具输出截断 | run_command 5000 / web_search 4000 / web_fetch 8000 / read_file·read_pdf 10000 / Office 8000 / 默认 5000（字符） |
| 动态工具筛选 | `select_tools_with(registry, msg)` 按关键词筛（`mcp__*` 始终纳入；`registry = None` 时用进程级 `all_tool_defs()`），命中 <5 回退全量 |
| 思考强度推断 | `infer_reasoning_effort()`：复杂词或 >500 字 → high；简单词 → low；≤2 字 → None |
| 进化建议 | 每 5 轮输出一次 |
| 记忆召回 | limit 5（`search_scoped`：scope = 会话 key；`recall_note` 只作为请求末尾临时 system 消息，不进 log；`/incognito` 跳过） |
| 记忆写入 | 每轮后台 `distill_memory()` 蒸馏 → `remember_scoped(…, ["auto","distilled"])`；`/incognito` 跳过 |
| 教学规则 | `KB_TUTOR_BLOCK` 内嵌块（`session.rs:1712`） |

### 4.2 `agent/router.rs`（2223 行）— 多会话路由

会话键 `format!("{}:{}", channel, chat_id)`（`router.rs:356` / `:578`，按入站 `channel` + `chat_id` 隔离）。
拦截并处理 `/learn` `/stop` `/summary` `/model` `/side`（旁路提问，不写主上下文）`/incognito`（隐身）`/memory forget`（清空本作用域）；承载知识库建库闭环；渠道（非 tui）会话消息落盘 `session_messages`。

**知识库相关常量**：`CHUNK_CHARS = 20000`、小文件全文注入阈值 **24000** 字符、`KB_BUILD_MAX_RETRIES = 3`、`KB_BUILD_MIN_NODES = 5`、`KB_BUILD_HEARTBEAT_SECS = 60`。

### 4.3 `agent/memory.rs` — 长期记忆（SQLite + FTS5）

三层记忆（Session / Working / LongTerm）落 SQLite + FTS5（WAL），**按作用域 `scope` 隔离**（= 会话 key `channel:chat_id`；TUI `tui:local`、ACP `acp`）。老库打开时自动 `ALTER TABLE` 补 `scope` 列并把历史条目回填到 `tui:local`。

API：`store`（同 scope + 同内容去重）/ `get` / `update`（同步 FTS：外部内容表须用 `'delete'` 指令 + 旧列值）/ `search`（全局）/ `search_scoped`（会话召回用）/ `list` / `delete` / `delete_by_scope`（`/memory forget`，删后 `rebuild` FTS）/ `recent` / `count` / `remember`·`remember_scoped` / 画像 `load_profile`·`save_profile` / 会话消息 `save_session_messages`·`load_session_messages`（TUI + 渠道）/ `prune_tagged_working`。

- 检索：simple 扩展可用时 `jieba_query`，否则裸 MATCH；**中文兜底**：FTS 零命中且查询含非 ASCII → `LIKE` 子串匹配（转义 `% _ \`）。
- 排序：`bm25(memories_fts)` → `rel = -bm25`，相对阈值 `RECALL_RELATIVE_FLOOR = 0.25` + `access_count` 加权（`rel + 0.05·ln(1+access_count)`）。
- 蒸馏入库：`agent/task.rs::distill_memory()`（单次 LLM 调用，输出一条 ≤80 字陈述句或 `NONE`）+ `parse_distilled()`。
- `memory_md_section()`：读 `memories/USER.md` + `MEMORY.md` 拼系统提示词记忆段（TUI 与 Gateway 共用）。
- 已删除：`agent/memory_manager.rs`（原 MemoryProvider / 外部 Provider 枚举，全库零引用）、`should_nudge` / `aggregate_profile` / `export_memory_md`。

### 4.4 `agent/skill.rs`（1066 行）+ `curator.rs`（626 行）

- 技能 = Markdown playbook + YAML frontmatter；`RunAs::{Inline, Subagent}`。
- 使用统计存 sidecar `.usage.json`（含从旧 `.md` 注释迁移的逻辑）。
- 健康度：成功率 **>0.5** 为健康、**<0.3** 需关注；使用 **>10** 次且成功率 **>0.95** 触发"进化建议"。
- `pinned` 技能受保护；技能名只允许字母数字与 `_` `-`。
- **Curator 三态**：`days ≥ 30` → Stale；`days ≥ 90` → Archived；否则 Active。运行触发间隔 **7 天**（标记文件 `.curator_last_run`），归档目录 `_archived/`。
- ⚠️ `UmbrellaAction`（Consolidated / Pruned）**只有枚举、无实现**。

### 4.5 `agent/repair.rs`（842 行）— Tool-Call 修复管线

四道工序：**Flatten**（参数压平/还原）、**Scavenge**（从 `<tool_call>` 标签 / ```json 块 / `<think>` 块 / Mistral `[TOOL_CALLS]` 四种来源捞取）、**Truncation**（补全截断 JSON）、**Storm**（抑制相同 (tool,args) 重复调用）。

> ✅ **Flatten 已接入生产路径（v0.8.1）**：`repair_with_api()` 在 Scavenge 之后对含 dot-key 的参数调用 `FlattenRepair::unflatten()` 还原嵌套结构并记录 `RestoredNested`（`repair.rs:560-566`）。
> ⚠️ `StormSuppression::default()` 是 `5s / 1 次`，而配置默认是 `60s / 3 次`。

### 4.6 `agent/guardrails.rs`（211 行）+ `event_sink.rs`（314 行）

- **校验仅两条规则**：工具名存在于 `ToolRegistry`、`required: true` 参数齐全。
- 失败时 `NudgeBuilder` 构建纠正消息（未知工具时列出**前 20 个**可用工具）。
- ⚠️ 全部拦截时只记 WARN，**不再 `continue` 重试**，直接落入最终回复。
- `event_sink.rs`：`EventSink` trait（10 个钩子，含 `on_status` / `on_compaction`）→ `TuiSink` / `ChannelSink`；`strip_thinking` 用双正则剥离思考块。

### 4.7 `judge/` — Jev 判断层（D18）

- `Judge::ask(state, HashMap<String, Question>)` —— **fan-out 一问多答**。
- 三种问法：`Noul`（是非，无置信度）/ `Choice`（多选一，criteria ≤255）/ `Score`（有序档位 2–10，**禁插值**）。
- 门控：`min_confidence`（默认 0.6）—— 不足返回 `None`，调用方回退启发式。
- `from_config` 需 `enabled=true` 且 api_key 非空；客户端重试 1 次、4xx 不重试、超时默认 5s。
- 全局单例：`set_global_judge` / `global_judge`。**所有失败路径吞成 `None`，无 panic**。
- **五处集成点**：记忆保存门控（0.7）· 技能巡检 `Curator::run_with_judge()` · 修复可信度（0.75）· 学习反思三档（0.25/0.6/0.95）· 搜索预筛（p<0.5 滤除，全滤则回退）。

---

## 五、Provider 层（`provider/` + `api/`）

### 5.1 池与熔断（`provider/pool.rs`）

- **调度策略：粘性优先 + 多 Provider 加权轮询（nginx 平滑 WRR）**——上次成功的节点仍健康则直接复用（不消耗 WRR 状态，保证 Agent Loop 工具轮不中途换模型，`pool.rs:263-288`），否则按 weight 平滑轮询、选中即成为新的粘性节点；`weight = 0` 的 provider 排除在轮询之外；全部熔断时返回 `None`。
- `ProviderEntry.weight` **已生效**：`factory.rs` 读 `[providers.<name>].weight`（主 provider 缺省/0 回落 10，fallback 缺省 1）。
- **熔断器**三态 Closed / HalfOpen / Open：连续失败 **3** 次断开，冷却 **30s** 后半开，成功复位。
- 重试：指数退避 `500 × 2^(n-1)` ms，最多 **3** 次（`max_retries()` 硬编码，未关联 `config.request.max_retries`）；`chat()` 与 `chat_stream()` 共用同一套重试语义（`pool.rs:369-373` / `:373-378`）；4xx 不重试（408/429 除外）。

### 5.2 传输（`provider/transport.rs` + `factory.rs`）

**所有 Provider 共用 `DeepSeekTransport`**，统一按 OpenAI 兼容 `/chat/completions` 发送。
支持的 base_url 映射（`factory.rs:13`）：`omniroute` / `openai`·`openrouter` / `deepseek` / `siliconflow` / `zhipu` / `moonshot`·`kimi` / `ollama` / `groq` / `newapi` / `lmstudio`，未知回落 OpenAI。

`chat_stream` 已实现：DSML tool_calls 解析、流式 tool_calls 累积、`x-omniroute-*` 注释元数据解析。
> ✅ `reasoning_content` 非空时分发 `ApiEvent::Thinking`（`transport.rs:256`），SessionRouter（`session.rs:717`）与 TUI（`tui/events.rs:177`）均有消费。
> ✅ `x-omniroute-*` 尾注解析进 `provider_meta`（`transport.rs:211-220`）后，流结束前、`Done` 之前只要任一字段存在就发送 `ApiEvent::ProviderMeta`（`transport.rs:349-357`）。
> ⚠️ `ProviderMeta` 仅 TUI 直连通道消费（`tui/events.rs:182` 更新状态栏）；SessionRouter 路径 `session.rs:748` 直接丢弃，`EventSink` 也无 `on_provider_meta`，渠道侧看不到路由元数据。

### 5.3 事件模型（`api/mod.rs`）

`ApiEvent`：`StreamChunk` / `ToolCalls` / `Usage` / `Done` / `Error` / `Thinking` / `ProviderMeta` / `Balance`。
`Usage` 含 `cached_tokens` / `reasoning_tokens`；`ChatRequest` 含 `reasoning_effort`。
> ⚠️ `api/mod.rs:516` 里的 `DeepSeekClient`（含 `impl Transport`）**生产代码无引用**（仅本文件单测使用），与 `provider::DeepSeekTransport` 重复。
> `default_tools()` 已标 `#[deprecated]`；`all_tool_defs()` 未初始化时改为从内置注册表动态生成，不再使用 17 项旧快照。

---

## 六、工具系统（`tools/`）

### 6.1 注册与调度

- `registry.rs`：`Tool` trait（`execute` / `parallel_safe` / `name` / `description` / `parameters` / `required_params`）+ `ToolRegistry`（内部 `RwLock<HashMap>`、**克隆共享同一工具表**，支持 `upsert` / `remove` 热更新与 `with_fallback(base)` 回退链——自身覆盖优先，ACP 会话级覆盖用）。
- `dispatcher.rs`：**连续**的 `parallel_safe` 调用聚为一个 `JoinSet` 批次并发；遇非并行工具先等批次完成再串行（屏障）。并发上限 `max_concurrency` 默认 **10**（Semaphore 限流）。
  - ⚠️ **并行结果按完成顺序返回，不保证等于调用顺序** → 必须按 `ToolResult.call_id` 对齐。
  - 子任务 panic 产出 `ToolResult::error("unknown","unknown",…)`。

### 6.2 39 个内置工具

| 类别 | 工具 |
|------|------|
| 文件 | `read_file` · `write_file` · `glob` · `search_content` · `read_pdf` |
| 系统 | `run_command` · `run_commands`（批量，上限 20 / 总超时 300s） · `get_current_time` |
| 网络 | `web_search`（5 引擎降级） · `web_fetch`（SSRF 防护 + `<untrusted>` 包裹） |
| Agent | `delegate_task` · `run_skill` |
| 技能 | `skill_list` · `skill_search` · `skill_create` · `skill_patch` · `skill_manage` |
| 记忆 | `memory` |
| 知识库 | `kb_create` · `kb_append` · `kb_graph` · `kb_learn` · `kb_quiz` · `kb_stats` · `kb_list` · `kb_reset` |
| Office | `read_excel` · `write_excel` · `read_docx` · `write_docx` · `read_pptx` · `write_pptx` |
| 文档解析 | `parse_document` · `screenshot_document` · `check_document_complexity` |
| 上下文折叠 | `compress` · `decompress` · `search_context` · `bcp_status` |

另有条件/动态注册：`run_plugin`（仅在真的加载到插件时）、`wasm_{name}`、`mcp__{server}__{tool}`（含 `list_resources` / `read_resource` 两个资源工具，见 §7.1）。

> ⚠️ 3 个 LiteParse 工具**无条件注册**，可用性取决于运行时 `init_liteparse()` 是否成功。
> ✅ system prompt 的工具清单已改为 `tools::tool_list_prompt()` 动态生成，与注册表同步。

### 6.3 安全边界

> `run_command` **以当前用户权限执行，不局限于工作目录**。下面的黑名单只是「误操作防护」，不是安全边界；
> 真正的访问控制手段是白名单加 `command_require_confirm`。

- **命令黑名单 75 条**：`DANGEROUS_PATTERNS` 48 条 + `DANGEROUS_CHAIN_PATTERNS` 27 条（先按 `&`/`&&`/`||`/`|`/`;`/换行切分成子命令，逐段去空白与引号后匹配）。
- 命令白名单 `agent.command_allowed_prefixes`（按首个词的命令名**精确匹配**，不再前缀匹配）+ `command_require_confirm`。
- 受保护文件（`config.toml` / `.env` / 密钥等）不可经 shell 读取：只拦**路径形式且确实存在**的引用（`cat ../.env`、`cat /abs/.env`），`echo .env`、`ls *.env`、变量拼接不误伤。
- 以上校验集中在 `tools::check_command_security()`，内置 `run_command` 与 ACP `TermProxy` 共用同一套逻辑。
- **工具审批分级（Approval Gate，`tools/approval.rs`）**：风险 4 档（只读 / 写入 / 执行 / 联网；未知工具按执行档）+ 按来源策略 `legacy`（默认）/ `ask` / `auto` / `deny`（`[approval.origins]` 可覆盖）；闸门在 `execute_tool_call`（审批→`pre_tool_use` hook→执行→`post_tool_use` hook）。`ask` 下 TUI 弹窗（y/a/n，超时按拒绝），无审批通道的来源默认拒绝；`allow_tools` 与 `command_allowed_prefixes` 命中不询问；硬性拦截（`check_command_hard`）不可被审批绕过。
- **生命周期 hooks（`tools/hooks.rs`，`[hooks]`）**：`pre_tool_use` 退出码非 0 → 拒绝本次调用；`post_tool_use` 只观测；env `RHERMES_TOOL` / `RHERMES_TOOL_ARGS` / `RHERMES_ORIGIN`（post 另有 `RHERMES_TOOL_OK` / `RHERMES_TOOL_OUTPUT`）。
- **Secrets（`core/secrets.rs`）**：`rhermes secret set|list|remove` 存 `.env`（受保护文件）；`run_command` 子进程把 `.env` 键值对注入为环境变量，值不进上下文。
- `read_file` 除工作目录外还放行 `data_root/home/`（知识库 sources / 图谱 / bento）。
- `web_fetch`：scheme 白名单 + SSRF 防护 + 扩展名预检 + Content-Type 检查 + 5MB 上限。代理请求失败时回退直连一次（`create_fetch_direct_client`，HTTP 客户端统一 `connect_timeout(10s)`；`[proxy.rules] web_fetch = false` 可关闭代理）。
  - SSRF 判定基于 `reqwest::Url` + `IpAddr`：主机黑名单（`localhost` / `*.localhost` / 云元数据域名）、IP 字面量（含 IPv6 与 WHATWG 规范化后的 `127.1`、`0x7f.0.0.1`、`2130706433`、`0177.0.0.1`）、域名经 `tokio::net::lookup_host` 解析后任一 IP 落入内网即拒绝（解析失败同样拒绝）。内网段含回环、私有、链路本地、CGNAT 100.64/10、组播、文档网段、`0/8`。
  - 客户端关闭自动重定向（`Policy::none()`），由 `fetch_following_redirects` 手动跟随最多 5 跳；**每一跳**都重新做 SSRF 与扩展名检查，重定向只允许 http/https。

### 6.4 搜索（`tools/search/`）

`SearchEngine` trait + `SearchCache`（TTL）+ `MultiEngineSearcher`（优先级降级）；5 个实现：Bing / DuckDuckGo / SearXNG / Serper / 百度。

---

## 七、MCP 与 Plugin

### 7.1 MCP 客户端（`mcp/`）

**三种传输，按配置自动降级**：
1. **stdio**（`transport.rs`）— `command` 存在时优先；子进程 stdin/stdout，Windows 隐藏窗口。
2. **SSE**（`sse_transport.rs`）— GET 探测 + 等 `endpoint` 事件拿 message_url。
3. **Direct POST** — SSE 探测失败时回退，直接 POST JSON-RPC。

握手：`initialize`（protocolVersion `2024-11-05`）→ `notifications/initialized` → `tools/list`。调用 `tools/call`。请求超时 120s。
工具命名 `mcp__{server}__{tool}`；`tool_parallel_safe` 可按工具名覆盖 Server 级并行标志。

> ✅ **工具列表热刷新（无需重启）**：Server 推送 `notifications/tools/list_changed` → adapter 重新 `tools/list` 更新快照并经 `watch` 广播 → `full_registry` 为每个 Server 派生的同步任务调用 `sync_server_tools()`（已消失的 `remove`、其余全部 `upsert`，描述/schema 变更同样刷新）。`ToolRegistry` 克隆共享同一工具表，`all_tool_defs()` / 会话 `select_tools_with()` 即时可见。
> ✅ **resources 包装为 Tool**：`resources/list` 探测成功（限时 10s）的 Server 自动注册 `mcp__{server}__list_resources`（无参）与 `mcp__{server}__read_resource`（必填 `uri`；多段内容按 `[uri (mime)]` 分段，blob 输出 base64 长度占位）；与 Server 自有同名工具冲突时跳过。进程级 MCP 与 ACP 会话级 MCP 均接入。
> ⚠️ `sampling_enabled` 配置项存在但无实现；热刷新只覆盖**工具列表**，`servers` 配置增删仍需重启（`mcp setup` / `import` 只写 `config.toml`）。

### 7.2 统一 Plugin 系统（`plugin/`）

```rust
trait Plugin {
    async fn descriptor(&self) -> PluginDescriptor;
    async fn execute(&self, input: &Value) -> Result<PluginOutput, PluginError>;
    async fn health(&self) -> Result<bool, PluginError>;
    async fn reload(&self) -> Result<(), PluginError>;  // 默认不支持
}
```

- `PluginRouter`：`register`（重名覆盖）/ `call` / `list_descriptors`（按名排序）/ `count` / `health_all`；全局 `OnceLock` 单例。
- 两个适配器：`ExtismPlugin`（Wasm 沙盒）与 `SkillMdPlugin`（返回技能全文作上下文注入，无副作用）。
- **加载优先级**：`plugins/registry.toml` 存在则只加载其中 `enabled=true` 的条目；不存在则扫描目录 `*.wasm` + `*.md`。`native` / `mcp` 类型被显式拒绝。
- **Wasm 权限网关**（`tools/wasm_host_functions.rs`）：`host_log` 永远注册；`host_http_get/post` 需 `allowed_hosts` 非空；`host_read_file/write_file` 需 `allowed_paths` 非空；`host_exec` 需 `allow_exec=true`（默认 false）。域名支持 `*` 与 `*.example.com`；路径用 `canonicalize` 双向解析防 `../` 逃逸；Manifest 二次加固。
- 权限来源：侧车文件 `plugins/<name>.host.toml` 或 `registry.toml` 条目；缺失即最小权限。
- 沙盒参数：`max_memory` 默认 32MB、`timeout_ms` 默认 30000。

> ⚠️ 存在两套命名路径并存：旧 `wasm_{name}`（Tool 直挂）与新 `run_plugin(name=…)`（PluginRouter）。

---

## 八、知识库学习（`knowledge/`）

| 文件 | 行数 | 职责 |
|------|-----:|------|
| `store.rs` | 1786 | SQLite 数据层 + 掌握度/遗忘曲线/SM-2 纯函数 + `next_node` 调度 + 导入导出 |
| `svg.rs` | 397 | 图谱 SVG 渲染（四档配色，按 `effective_mastery` 着色） |
| `bento.rs` | 288 | 战绩面板（终端 ANSI 版 + HTML 版） |
| `layout.rs` | 245 | Kahn 拓扑分层 + 层内水平居中 + 画布尺寸 |
| `mod.rs` | 90 | 路径工厂（`db_path` / `graphs_dir` / `bento_dir` / `sources_dir` / `exports_dir`） |

**常量**：`EXPORT_FORMAT = "rhermes-kb"`、`EXPORT_VERSION = 3`、`REVIEW_FLOOR_DEFAULT = 60`、`S_INIT = 1.0`、`S_MIN = 0.5`、`S_MAX = 180.0`、`EF_INIT = 2.5`、`EF_MIN = 1.3`、`EF_MAX = 2.8`。

**表（6 张 + 3 索引）**：`topics` / `nodes`（含 `stability` `next_review_at` `easiness`）/ `edges` / `quiz_log` / `sessions` / `question_bank`（预留空）。

**公式**
- 保留率 `retention = 0.5^(Δt/S)`；有效掌握度 `effective = round(mastery × retention)`，clamp [0,100]。
- 分档增长因子：≥90 → ×2.5；≥70 → ×2.0；≥50 → ×1.5；否则 ×0.7。
- SM-2：`q = round(score/20)`，`EF' = clamp(EF + 0.1 − (5−q)(0.08 + 0.02(5−q)), 1.3, 2.8)`；
  `next_stability = clamp(S × factor × clamp(EF/2.5, 0.5, 1.2), 0.5, 180)`（**用测验前旧 EF**）。
- 掌握度 EMA：首次 = 分数；其后 `(旧×40 + 新×60)/100`；同日同节点只取最高分（24h 防刷分）。
- 分档：0 未学 / 1–49 初识 / 50–79 掌握中 / ≥80 精通。

**`next_node` 调度优先级**（`store.rs:383`）
① `effective < review_floor` 最遗忘优先 → ② `mastery == 0`（layer 升序 → id 升序）→ ③ `review_floor ≤ effective < 80` 薄弱巩固 → ④ 全部 ≥80 返回 `None`。

数据库 schema 迁移用 `PRAGMA user_version`（当前到 **2**），与 `EXPORT_VERSION = 3` 是**两套独立编号**。

---

## 十、基础设施（`core/` + 根级模块）

### 10.1 `core/context.rs` — Context 折叠账本（D23）

`immutable_prefix: Arc<[u8]>`（冻结，命中前缀缓存）/ `entries: Vec<ContextEntry>`（唯一存储的对话历史，每条带 `seq` 锚点）/ `blocks: Vec<FoldBlock>`（可逆折叠区间，原文存 `originals`，`fold_store` 持久化到 `blocks.jsonl`）。
窗口与阈值来自 `[context]` 配置：`window_tokens`（默认 128000）/ `compress_ratio` 0.8 / `nudge_ratio` 0.6（软 nudge：注入折叠引导，模型可调 `compress`）/ `hard_ratio` 0.9（硬兜底：自动折叠最老可折叠范围）。
兼容路径 `compress()`：`TAIL_BUDGET_TOKENS = 16384`（×2 转 bytes）+ `recent_msgs.len() < 20` 双约束；`MIN_RECENT_KEEP = 2`；摘要 prompt 为六段式（Goal / Decisions & rationale / Files & code / Commands & outcomes / Errors & fixes / Pending & next step）。
token 估算 `body.len() / 2`（`INITIAL_BYTES_PER_TOKEN = 2.0`），并按 Usage 事件 EMA 校准（`USAGE_WINDOW = 20`、`RATIO_ALPHA = 0.3`，比值钳制 0.5–10.0）。

### 10.2 `core/config.rs` — 22 个配置段

`api` · `providers` · `request` · `jev` · `memory` · `debug` · `display` · `ui` · `pricing` · `agent` · `approval` · `hooks` · `context` · `provider_pool` · `channels` · `proxy` · `gateway` · `scheduler` · `wasm` · `mcp` · `search` · `liteparse`（模板产出 22 段；`knowledge` 在 Config 里但模板不产出）
（另 `api_key` 走 `.env`，`#[serde(skip)]`）

`.env` 约定：`{PROVIDER}_API_KEY` → `providers.{name}`；`TYPESAFE_API_KEY` → jev；另有 `SERPER_API_KEY` / `SEARCH_PROXY` / `TELEGRAM_BOT_TOKEN` / `QQ_BOT_APP_ID` / `QQ_BOT_APP_SECRET`。

> ⚠️ `generate_annotated_template()` 不产出 `[knowledge]` 段（`[channels.qq]` / `[context]` / `[liteparse]` 均已产出）。

### 10.3 其他

| 文件 | 职责 |
|------|------|
| `core/path.rs` | `detect()`：`exe_dir` → `data_root = exe_dir/home`；子目录 memory.db / skills / sessions / logs / cache / workspace / bin（D25 自装工具） |
| `core/prefix_cache.rs` | 三层 system prompt（Stable / Context / Volatile）冻结为 `Arc<[u8]>` |
| `core/http_client.rs` | 代理感知客户端工厂：三模式 all/off/auto + `no_proxy` |
| `core/archive.rs` | 压缩归档 `compressions/YYYY-MM-DD.jsonl`，摘要截断 500 字符 |
| `core/context_fold.rs` | D23 折叠账本持久化：`FoldStore`（`blocks.jsonl`，损坏行跳过、同 id 后写覆盖）+ 全局 Context 句柄 |
| `core/session_scope.rs` | D26 P2 会话作用域：`task_local!` 承载会话工作区 + Context，`GLOBAL_WORKSPACE` / `GLOBAL_CONTEXT` 降级为回退 |
| `core/tool_bootstrap.rs` | D25 启动预装：uv / node.exe / npm.cmd / npx.cmd 落到 `home/bin`（单个安装器超时 300s，失败不阻断启动） |
| `debug.rs` | 会话调试环形缓冲 500 条 + `debug export` JSON 报告 |
| `init.rs` | 交互式初始化向导（5 步 + 工作目录/代理/通道三段） |

---

## 十一、数据流（一次完整对话）

```
用户输入（TUI / 渠道 / ACP 客户端）
    ↓
tui App.handle_key() 或 Channel 入站 → mpsc；ACP：acp/ 收 session/prompt → 直接装配 AgentSession（fs/terminal 代理回编辑器）
    ↓
SessionRouter.dispatch(channel, chat_id, text)  → 定位 AgentSession
    ↓
AgentSession.handle_message()
    ├── 记忆召回（limit 5）→ 判断层门控 → 注入
    ├── select_tools_with(registry) 动态筛工具（mcp__* 始终下发）+ infer_reasoning_effort()
    ├── Context.build_request_body()（冻结 prefix + entries + 折叠摘要）
    ↓
ProviderPool.chat_stream()（加权轮询选健康 provider → 熔断降级 → 指数退避）
    ↓
SSE 流式解析 → EventSink（TUI / Channel）
    ├── StreamChunk → 逐字渲染
    └── ToolCalls → 修复管线（Scavenge/Flatten 还原/Truncation/Storm）→ 护栏校验 → 纠正重试
         ↓
     ToolDispatcher.dispatch()
       ├── 连续 parallel_safe → JoinSet 批次（Semaphore 限 10）
       └── 非并行 → 屏障后串行
         ↓
     结果按 call_id 对齐回写 messages
    ↓
循环直到模型不再发 tool_call（或达 max_rounds / MAX_TOTAL_TOOL_CALLS）
    ↓
反思与记忆落库 · 每 5 轮技能进化建议 · 会话归档
```

---

## 十二、技术栈

| 模块 | 选型 |
|------|------|
| 语言 / 异步 | Rust 2024 · tokio |
| HTTP | reqwest（socks 代理、SSE、连接复用） |
| TUI | ratatui 0.30 + crossterm + pulldown-cmark + syntect |
| 数据库 | rusqlite + FTS5（记忆与知识库各自独立库） |
| 搜索 | grep-regex + grep-searcher（ripgrep 库）+ scraper |
| Office | calamine / rust_xlsxwriter / docx-rs / zip + quick-xml |
| PDF | pdf-extract |
| MCP | JSON-RPC：stdio / SSE / Direct（工具列表热刷新 + resources 工具） |
| ACP | agent-client-protocol SDK（stdio JSON-RPC，D26） |
| WASM | extism（沙盒 + host functions 权限网关） |
| P2P | ~~iroh + iroh-gossip + iroh-blobs + postcard~~（v0.8.0 随教育版移除） |
| 二维码 | qrcodegen（输出 BMP） |
| CLI | clap（derive） |
| 配置 | TOML + serde + dotenvy |
| 日志 | tracing + tracing-subscriber |
| 测试 | **694 单元 + 2 集成 = 696**（另 3 个 jev 集成默认 `#[ignore]`） |

---

## 十三、目录约定（可移动模式）

所有数据都在**可执行文件旁**的 `home/` 下（`PathManager::detect()` 以 exe 目录为锚）：

```
<exe_dir>/
├── config.toml          # 配置（含注释模板由 config init 生成）
├── .env                 # API Key / Token（永不写入 config.toml）
└── home/
    ├── memories/memories.db    # 记忆库（lib.rs 实际使用此路径）
    ├── skills/                 # 技能（.md + .usage.json）
    ├── sessions/               # 会话归档
    ├── logs/
    ├── bin/                    # D25 预装 uv / node.exe / npm / npx（run_command PATH 前缀）
    ├── knowledge/
    │   ├── kb.db               # 知识库
    │   ├── graphs/<库>.html    # 知识图谱
    │   ├── bento/              # 战绩面板
    │   ├── sources/<库>/part_NNNN.md   # 大文件分段
    │   └── exports/<名>-<时间戳>.kb.json
```

> 提示：因为锚点是 exe 目录，**换目录 = 换整套数据**，这也是它 USB 可运行的原因。

---

## 十四、命令树
rhermes                       # TUI
  init | debug export | config init|check|save
  gateway setup|start|stop|status + channel list|enable|disable
  mcp setup|remove|list|import
  acp                            # ACP Agent 模式（stdio，被 Zed 等编辑器拉起）


---

## 十五、已知未完成项与死代码（诚实清单）

| 项 | 位置 | 状态 |
|----|------|------|
| ~~`cost.rs` 五机制~~ | ~~`src/cost.rs`~~ | ✅ **已于 v0.7.36（`47ba060`）整体删除**（560 行全项目零引用）；成本统计由 `api::Usage` 承担 |
| ~~Repair 的 Flatten 工序~~ | `agent/repair.rs` | ✅ **v0.8.1 已接生产**：repair_with_api 对含 dot-key 的参数自动 unflatten（RestoredNested），配 2 条单测 |
| `ApiEvent::Thinking` | `provider/transport.rs:256` | ✅ 已接通：非空 `reasoning_content` 分发，SessionRouter（`session.rs:717`）与 TUI（`tui/events.rs:177`）均消费 |
| `ApiEvent::ProviderMeta` | `provider/transport.rs:349` | ✅ transport 已在流结束前发送（原为空 `if` 块，已补齐）；⚠️ SessionRouter 路径 `session.rs:748` 直接丢弃、`EventSink` 无 `on_provider_meta`，仅 TUI 直连通道消费 |
| `DeepSeekClient` | `api/mod.rs:516` | ⚠️ 生产代码无引用（仅单测使用），与 `provider::DeepSeekTransport` 重复 |
| ~~`OutboundMessage`~~ | ~~`channel/types.rs`~~ | ✅ 已随编译告警清理批次删除（零引用） |
| ~~`ProviderEntry.weight`~~ | `provider/pool.rs` | ✅ 已生效：平滑加权轮询读取该权重（`[providers.<name>].weight` 可配，缺省主 10 / 备 1） |
| ~~Web 通道~~ | — | ✅ **v0.8.2 已整体删除**（半成品、无调用方；如需浏览器端可基于 gateway 重建） |
| QQ 通道状态 | `channel/qq/mod.rs:542` | ✅ 已修：`state_connected()` 基于 ChannelState 如实反映（配单测） |
| ~~MCP 工具热刷新~~ | `mcp/adapter.rs` | ✅ **已闭环**：`notifications/tools/list_changed` → `watch` 广播 → `ToolRegistry::upsert/remove`（内部可变、克隆共享）→ `all_tool_defs` / 会话 `select_tools` 即时可见，无需重启 |
| ~~MCP resources / sampling~~ | `mcp/` | ✅ **resources 已包装为工具**（`mcp__<server>__list_resources` / `read_resource`，blob 不再丢弃）；sampling 仍无实现 |
| `Curator` umbrella 合并 | `agent/curator.rs` | ⚠️ 仅 `UmbrellaAction` 枚举占位 |
| MCP sampling | `core/config.rs` | ⚠️ `sampling_enabled` / `sampling_max_tokens` 配置存在，无实现 |
| MCP Server 配置热加载 | `tools/builtin.rs::full_registry` | ⚠️ `servers` 只在启动时读取一次；热刷新仅覆盖已连接 Server 的工具列表，增删 Server 仍需重启 |
| ACP 可选能力 / 会话级 MCP 形态 | `acp/` | ⚠️ `session/list\|resume\|close` 未实现（TCK SKIPPED 项）；`mcpServers` 仅 stdio，http/sse 形态跳过 |
| 软 nudge → `compress` 工具 | `agent/session.rs` · `tools/bcp_tools.rs` | ⚠️ 模型主动 compress 路径未接 `EventSink::on_compaction`（硬兜底已覆盖） |

---

## 十六、一句话总结

**RHermes 是一个以"省 Token"为第一性原理的多渠道终端 AI Agent**：三段式 Context 最大化前缀缓存命中，
工具并行调度 + Tool-Call 修复管线保证鲁棒性，自进化技能与三层记忆让它越用越强，
Jev 判断层给高频决策降本，知识库学习把能力延伸到个人成长场景。
