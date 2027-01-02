# RHermes 功能清单

> RHermes = Reasonix x Hermes：Rust 版自进化终端 AI 编程 Agent
> 融合极致 Token 缓存优化与自进化学习闭环

---

## 1. 智能体核心 (agent/)

### 1.1 AgentSession — 主 Agent 循环
- **描述**：提取自理型 Agent Loop，管理三段式 Context、工具调度、LLM 通信的完整会话生命周期
- **源文件**：`src/agent/session.rs`
- **关键功能**：
  - `handle_message()` 单入口处理外部消息（TUI/微信/企微等共享同一逻辑）
  - 最大轮次控制（防死循环）：`max_rounds` 默认 50
  - 自适应压缩（达到 80% token 阈值自动压缩历史为六段式摘要）
  - 工具调用护栏重试（最大 3 次）；全局工具调用硬上限 `MAX_TOTAL_TOOL_CALLS = 200`
  - 空响应兜底：连续空回复最多补问 2 次（v0.7.25）
  - 动态工具筛选 `select_tools()`（命中不足 5 个时回退全量）与思考强度推断 `infer_reasoning_effort()`
  - 工具输出按工具分级截断（run_command 5000 / web_search 4000 / web_fetch 8000 / read_file 10000 / 默认 5000 字符）
  - 记忆召回：每回合一次 `search_scoped(scope, user_msg, 5)`（scope = 会话 key，多用户隔离）；结果存 `recall_note`，构造请求时临时附一条末尾 system 消息（不进 log、不占折叠 / 缓存前缀）
  - 记忆写入：本轮结束后后台 `distill_memory()`（LLM 单次调用提炼一条陈述句，`NONE` 不写）→ `remember_scoped(…, ["auto","distilled"])`；`/incognito` 隐身时跳过召回 / 蒸馏 / 自动提炼
  - 运行时开关：`with_memory_scope()` 覆盖作用域（ACP 用 `acp`）、`toggle_incognito()`、`attach_approver()`、`attach_cancel()`、`context_handle()`（侧读快照）

### 1.2 MemorySystem — 三层长期记忆系统
- **描述**：基于 SQLite + FTS5 全文索引的三层记忆架构，按会话作用域隔离
- **源文件**：`src/agent/memory.rs`
- **功能点**：
  - **Session Memory** — 当前会话上下文（自动管理）
  - **Working Memory** — 跨会话活跃知识（当前项目相关）
  - **Long-term Memory** — 持久化知识库（永久保存）
  - **作用域 `scope`** = 会话 key（`channel:chat_id`；TUI 为 `tui:local`，ACP 统一 `acp`）：`search_scoped` / `remember_scoped` 只在本作用域内读写（多用户不串记忆）；老库打开时自动 `ALTER TABLE` 补列并把历史条目回填到 `tui:local`
  - **检索**：FTS5（simple 扩展可用时走 `jieba_query`，否则回退裸 MATCH）；**中文兜底**：FTS 零命中且查询含非 ASCII → `LIKE` 子串匹配（转义 `% _ \`）；召回排序 `rel = -bm25` + **相对阈值**（`RECALL_RELATIVE_FLOOR = 0.25`，明显弱于最佳命中的丢弃）+ `access_count` 加权（`rel + 0.05·ln(1+access_count)`）
  - **写入**：`store()` 同 scope + 同内容去重（返回既有 id 并刷新访问计数）；`update(id, content)` 同步 FTS（外部内容表须用 `'delete'` 指令带旧列值 + 插新值）；`delete(id)`；`delete_by_scope(scope)`（`/memory forget`，删后 `rebuild` FTS）
  - **蒸馏入库**：`distill_memory()`（`agent/task.rs`）把一轮对话用 LLM 蒸馏成一条 ≤80 字陈述句（或 `NONE`），`parse_distilled()` 解析（去引号 / NONE / 过短过滤 / 截 200 字）
  - **召回临时注入**：`recall_note` 只在构造请求时作为末尾 system 消息附加（不写 log、不占历史）
  - 会话消息落库与回放（`save_session_messages` / `load_session_messages`）：TUI 与 gateway 渠道均落盘
  - `memory_md_section()`：读 `memories/USER.md` + `MEMORY.md` 拼成系统提示词记忆段（TUI 与 Gateway 共用）
  - 用户画像：`load_profile` / `save_profile`（`user_profile` 表 + USER.md）
  - 最近记忆查询（`recent()`）/ 按类型列举（`list()`）/ 计数（`count()`）

### 1.3 SkillEngine — 技能引擎
- **描述**：基于 Markdown playbook 的可复用技能引擎，兼容 agentskills.io 格式
- **源文件**：`src/agent/skill.rs`
- **功能点**：
  - Markdown 格式技能定义（含 YAML frontmatter）
  - inline / subagent 两种运行模式
  - 使用次数、成功率、平均耗时统计
  - 进化建议：基于使用数据自动优化
  - **技能资源目录**：与 .md 同级同名子目录存放脚本/数据；加载自动检测、执行注入路径、删除/归档同步跟随；`skill_create` 的 `scripts` 参数一键写入
  - UsageTelemetry sidecar（`.usage.json` 与 `.md` 同目录）
  - 技能创建、更新、搜索、列举
  - 技能补丁/维护功能（`create` / `create_with_category` / `update_skill` / `delete` / `record_patch`）
  - Pinned 保护（`is_pinned` / `set_pinned`）与浏览/补丁记账（`record_view` / `record_patch`）
  - 健康度判定：成功率 >0.5 为健康、<0.3 需关注；使用 >10 次且成功率 >0.95 触发进化建议
  - 技能名仅允许字母数字与 `_` `-`

### 1.4 Curator — 自治技能生命周期管理
- **描述**：自动管理技能状态生命周期
- **源文件**：`src/agent/curator.rs`
- **功能点**：
  - 三态状态机：`active → stale(30天) → archived(90天)`
  - 启动时自动检查和执行
  - ⚠️ LLM Review Pass（umbrella 合并）：仅存 `UmbrellaAction` 枚举占位，**未实现**
  - CuratorMarker 防止重复执行
  - 归档目录 (`_archived/`)
  - Pinned 技能保护（防止 curator 误触）

### 1.5 Repair Pipeline — Tool-Call 修复流水线
- **描述**：四道工序修复 DeepSeek 模型在 tool-call 上的常见问题
- **源文件**：`src/agent/repair.rs`
- **功能点**：
  - **Flatten** — 发送前参数压平为 dot-notation，收到后自动还原
  - **Scavenge** — 从 `reasoning_content` 捞取模型忘记发出的 tool-call
  - **Truncation** — 检测并补全截断的 JSON
  - **Storm** — 抑制相同 (tool, args) 的重复调用（时间窗口+重复计数）

### 1.6 Guardrails — 护栏系统
- **描述**：响应验证器 + 纠正消息构建器
- **源文件**：`src/agent/guardrails.rs`
- **功能点**：
  - `ResponseValidator` — 校验工具名是否存在
  - 必填参数完整性检查
  - 校验失败时构建纠正消息注入 Context
  - 支持多轮自纠正（重试机制）

### 1.7 SessionRouter — 多会话路由
- **描述**：按 `channel:chat_id` 分配和管理多个 AgentSession
- **源文件**：`src/agent/router.rs`
- **功能点**：
  - 多用户会话隔离（每个 `channel:chat_id` 独立会话）
  - 学生认证身份管理
  - 向导状态管理
  - 斜杠命令拦截：`/new` `/model` `/learn` `/stop` `/summary` `/side`（旁路提问）`/incognito`（隐身开关）`/memory forget`（清空本会话作用域记忆）
  - `make_approver()`：tui + `ask` 模式 → `TuiApprover`，其余来源不注入（闸门 `Ask` 无审批通道时按拒绝）
  - 渠道会话消息落盘 `session_messages`（非 tui 渠道在 `handle_message` 后写入，key 作 session_id）

### 1.8 SubAgent — 子 Agent 系统
- **描述**：主 Agent 将子任务委托给独立的子 Agent 执行
- **源文件**：`src/agent/task.rs`
- **功能点**：
  - 隔离的 tokio task 中运行（`run_sub_agent`，max_tokens 2048）
  - 并行执行（`run_parallel`）
  - 自动提炼（`auto_refine_skill` 最多 8 轮 / `auto_refine_memory`，max_tokens 2048）
  - 使用 `Arc<dyn Transport>`（**非** ProviderPool）；**无递归深度限制**

### 1.9 EventSink — 事件抽象层
- **描述**：Agent Loop 事件输出与消费端解耦
- **源文件**：`src/agent/event_sink.rs`
- **功能点**：
  - `TuiSink` — 通过 mpsc channel 推送给 TUI 渲染
  - `ChannelSink` — 通过 ChannelManager 发送到微信/企微等外部通道
  - 事件类型：chunk / tool_calls / tool_result / done / error / usage / balance / typing
  - `strip_thinking` — 双正则剥离思考块（`🤔 **思考过程**` 与 `<think>…</think>`）

### 1.10 Judge — Jev 判断层（D18，`judge/`）
- **描述**：把高频结构化判断外包给 System One 决策模型，纯增益、非硬依赖
- **源文件**：`src/judge/mod.rs`、`src/judge/client.rs`、`src/judge/types.rs`
- **功能点**：
  - `Judge::ask(state, HashMap<String, Question>)` — **fan-out 一问多答**，一次请求拿多个判断
  - 三种问法 `Question`：`Noul`（是非）/ `Choice`（多选一，criteria ≤255）/ `Score`（有序档位 2–10，**禁插值**）
  - 门控 `min_confidence()`（默认 0.6）：置信不足一律返回 `None` → 调用方回退启发式
  - `from_config` 在 `enabled=true` 且 api_key 非空时才启用；全局单例 `set_global_judge` / `global_judge`
  - 客户端重试 1 次、4xx 不重试、超时默认 5s；失败全部吞成 `None`，无 panic 路径
  - **五处集成点**：① 记忆保存门控（noul，阈值 0.7）② 技能巡检 `Curator::run_with_judge()` ③ 修复后 tool_calls 可信度（noul，阈值 0.75）④ 学习反思三档位（0.25/0.6/0.95）⑤ 搜索结果相关性预筛（p<0.5 滤除，过滤后为空则回退全量）

---

## 2. 上下文管理系统 (core/)

### 2.1 三段式 Context 架构
- **描述**：省 Token 核心设计，围绕 DeepSeek prefix cache 的 byte 级稳定性需求构建
- **源文件**：`src/core/context.rs`
- **功能点**：
  - **Immutable Prefix** — session 内固定不变（system + tool_specs + few_shots），命中前缀缓存
  - **Append-Only Log** — 对话历史单调递增，不重写已有条目
  - **Volatile Scratch** — 每轮重置（思考/计划/临时状态，不发送到上游）
  - 三条不变式：Prefix 一次计算 / Log 只追加 / Scratch 蒸馏后才能进入 Log
  - 压缩机制：达到 80% token 阈值时自动将中间历史压缩为结构化摘要（6 段式：Goal/Decisions/Files/Commands/Errors/Pending）
  - 热更新系统提示（如知识库学习模式切换时重建 prefix）
  - Context 窗口统计（prefix_len / log_len / scratch_count）
  - `build_request_body()` 构建 API 请求 JSON

### 2.2 PrefixCacheManager — 三层前缀缓存
- **描述**：构建三层 system prompt 前缀，用于 DeepSeek prefix cache 命中优化
- **源文件**：`src/core/prefix_cache.rs`
- **功能点**：
  - Layer 1 (Stable)：身份/规则/记忆指引 — session 内固定
  - Layer 2 (Context)：USER.md + MEMORY.md 内容 — 可跨 session 更新
  - Layer 3 (Volatile)：时间/画像摘要/AGENTS.md — session 内不变
  - 冻结为 `Arc<[u8]>` 确保 byte 级稳定性
  - `full_system_prompt()` 获取三层合并文本

### 2.3 Config — 配置分离加载
- **描述**：TOML + .env 双层配置系统
- **源文件**：`src/core/config.rs`
- **功能点**：
  - `config.toml` — 非敏感配置（模型/地址/超时/通道/MCP/搜索/代理等）
  - `.env` — 敏感配置（API Key / Bot Token / Secret）
  - 22 个配置段：`api` / `providers` / `request` / `jev` / `memory` / `debug` / `display` / `ui` / `pricing` / `agent` / `approval` / `hooks` / `context` / `provider_pool` / `channels`（企业微信/微信/Telegram/QQ）/ `proxy` / `gateway` / `scheduler` / `wasm` / `mcp` / `search` / `liteparse`
  - 生成带注释的配置模板
  - API Key 写入 `.env`，永不落入 `config.toml`
  - 自动检测配置文件不存在时返回默认值

### 2.4 PathManager — 可移动模式路径管理
- **描述**：所有文件系统操作的唯一路径来源
- **源文件**：`src/core/path.rs`
- **功能点**：
  - 自动检测可执行文件路径，取 `exe_dir/home/` 作为数据根目录
  - 子路径：config / memory.db / skills / sessions / logs / cache / workspace
  - `ensure_dirs()` 惰性创建标准目录结构
  - 支持 U盘/云同步/Docker volume/CI-CD 等可移动部署场景

### 2.5 HttpClientFactory — 代理感知 HTTP 客户端
- **描述**：根据代理配置统一创建 reqwest::Client
- **源文件**：`src/core/http_client.rs`
- **功能点**：
  - 三模式代理（all/off/auto）
  - `no_proxy` 域名排除列表
  - 按功能名（llm/web_search/web_fetch/wechat/wecom/telegram/command）控制是否走代理
  - 请求超时配置

### 2.6 压缩归档
- **描述**：Context 压缩前的完整消息序列保存到 .jsonl 文件
- **源文件**：`src/core/archive.rs`
- **功能点**：
  - 按日期分片归档到 `compressions/YYYY-MM-DD.jsonl`
  - 记录：时间戳、session ID、round、消息数、token 估算、摘要
  - 摘要截断 500 字符

### 2.7 Secrets 只写不读（`core/secrets.rs`）
- **描述**：密钥仓库（复用 `<exe_dir>/.env`），值不回显、不进对话上下文，只注入 `run_command` 子进程环境变量
- **源文件**：`src/core/secrets.rs`（解析 / upsert / remove / list / 名单）+ `src/lib.rs` 的 `rhermes secret` 子命令 + `src/tools/exec.rs`（`run_command` 注入）+ `src/tools/security.rs`（名单缺失时的空注入语义）
- **功能点**：
  - CLI：`rhermes secret set <NAME>`（隐藏输入，或 `--value`）/ `list`（只列名字）/ `remove <NAME>`
  - `.env` 在受保护文件名单（read_file / search_content 等读不到）；`list`/`set` 从不打印值
  - `run_command` 启动子进程时只注入**名单内**的 `.env` 键（名单 `<exe_dir>/secrets.keys`，一行一个；`secret set` 登记、`secret remove` 移出；名单文件不存在 = 不注入任何键）；provider API key 等其它 `.env` 键不进子进程环境
  - `secret list` 只列名单内（且确实存在于 `.env`）的键名，provider API key 不展示
  - 支持 `KEY=VALUE`、单/双引号包裹、`#` 注释；`upsert` 保留其它行原样（Unix 下尽量设 0600）

---

## 3. 工具系统 (tools/)

### 3.1 ToolRegistry — 工具注册表
- **描述**：统一的工具注册、查找和参数定义机制
- **源文件**：`src/tools/registry.rs`
- **功能点**：
  - `Tool` trait 定义（`execute` / `parallel_safe` / `name` / `description` / `parameters` / `required_params`）
  - 按名称注册/查找工具
  - 生成 OpenAI 兼容格式的工具定义
  - MCP 远程工具无缝融入 (`mcp__` 前缀)
  - 参数定义模型（`ParamDef` / `ParamType` 枚举：String/Integer/Float/Boolean/Array/Object）

### 3.2 ToolDispatcher — 并行调度器
- **描述**：并行/串行工具调度引擎
- **源文件**：`src/tools/dispatcher.rs`
- **功能点**：
  - **连续**的 `parallel_safe` 调用聚为一个 JoinSet 批次并发执行；遇到非并行工具先等批次完成再串行执行（屏障语义）
  - 未知工具名也走串行分支，最终由 `execute_tool_call` 返回「未知工具」错误
  - 并发上限 `max_concurrency` 默认 **10**（`with_max_concurrency` 可覆盖），每批次用 Semaphore 限流
  - ⚠️ **并行批次结果按完成顺序返回，不保证等于调用顺序** → 调用方必须按 `ToolResult.call_id` 对齐，不能按下标
  - 子任务 panic 会产出 `ToolResult::error("unknown","unknown", …)`（此时 call_id 丢失）
  - 全局工具定义获取（`all_tool_defs()`）

### 3.3 内置工具 — 39 个（+MCP 动态 +Wasm 插件）

| 工具名 | 描述 | 源文件 |
|--------|------|--------|
| `read_file` | 读取文件（支持 head/tail/range） | `src/tools/builtin.rs` |
| `write_file` | 写入文件（创建或覆盖，自动创建父目录） | `src/tools/builtin.rs` |
| `search_content` | 搜索文件内容（正则表达式，支持目录递归） | `src/tools/builtin.rs` |
| `glob` | 使用 glob 模式查找文件 | `src/tools/builtin.rs` |
| `run_command` | 执行 shell 命令（以当前用户权限运行，不局限于工作目录；危险命令黑名单 75 条属误操作防护，不是安全边界；真正的访问控制是白名单 + `command_require_confirm`） | `src/tools/builtin.rs` |
| `run_commands` | 批量执行命令（默认并行 4、可 `parallel: false` 串行；每条独立过安全检查，输出保留末尾 1800 字符；互不保证顺序与隔离） | `src/tools/exec.rs` |
| **AI 自装工具** | `home/bin` 统一目录；`run_command` 子进程 PATH 前缀；`agent.bootstrap_tools` 默认 **false**，在 `rhermes init` 向导里开启后才于启动时预装 `uv` / `node.exe` / `npm.cmd` / `npx.cmd`（失败留 24 小时冷却标记） | `src/core/path.rs` / `src/core/tool_bootstrap.rs` / `src/tools/builtin.rs` |
| `get_current_time` | 获取当前时间（可指定时区） | `src/tools/builtin.rs` |
| `web_search` | 搜索引擎搜索（多引擎：Bing/DuckDuckGo/SearXNG/Serper/百度） | `src/tools/builtin.rs` |
| `web_fetch` | 流式读取（chunked/无 CL 也硬限 5MB）；获取网页并返回**结构化摘要**（标题 / 总字数 / H1–H3 大纲 / 开头正文，预算 3800 字符）；`section=<n>` 取某节全文；解析结果按 URL 缓存（TTL 1h / LRU 32）；代理失败回退直连一次；输出仍包 `<untrusted>` | `src/tools/web.rs` + `web_digest.rs` |
| `delegate_task` | 子任务委托（调用子 Agent 系统） | `src/tools/builtin.rs` |
| `run_skill` | 执行已注册的技能（inline/subagent 模式） | `src/tools/builtin.rs` |
| `skill_list` | 列出所有可用技能（支持 tag 过滤） | `src/tools/builtin.rs` |
| `skill_search` | 搜索技能（按名称/描述） | `src/tools/builtin.rs` |
| `skill_create` | 创建新技能（从对话提炼或手动编写） | `src/tools/builtin.rs` |
| `skill_patch` | 修改/优化已有技能 | `src/tools/builtin.rs` |
| `skill_manage` | 管理技能（归档/还原/删除/移动/启用/禁用） | `src/tools/builtin.rs` |
| `memory` | 长期记忆系统（搜索/注入/写入/提取/备忘/列表） | `src/tools/builtin.rs` |
| `kb_create` | 创建知识库 | `src/tools/builtin.rs` |
| `kb_append` | 向知识库追加知识点（大文件分段建库） | `src/tools/builtin.rs` |
| `kb_graph` | 生成知识图谱 HTML | `src/tools/builtin.rs` |
| `kb_learn` | 取下一个学习/复习节点（按遗忘曲线调度） | `src/tools/builtin.rs` |
| `kb_quiz` | 记录测验并更新掌握度（EMA + SM-2） | `src/tools/builtin.rs` |
| `kb_stats` | 学习统计（Bento 战绩面板） | `src/tools/builtin.rs` |
| `kb_list` | 列出所有知识库 | `src/tools/builtin.rs` |
| `kb_reset` | 复位学习进度 | `src/tools/builtin.rs` |
| `read_pdf` | 读取 PDF 文字层（无 OCR；扫描件用 `parse_document`） | `src/tools/builtin.rs` |
| `read_excel` | 读取 Excel (.xlsx/.xls) 文件（calamine） | `src/tools/office/excel.rs` |
| `write_excel` | 写入 Excel (.xlsx) 文件，支持多工作表与公式（rust_xlsxwriter） | `src/tools/office/excel.rs` |
| `read_docx` | 读取 Word (.docx) 文件（docx-rs） | `src/tools/office/word.rs` |
| `write_docx` | 写入 Word (.docx) 文件，支持标题样式/列表/表格/目录（docx-rs） | `src/tools/office/word.rs` |
| `read_pptx` | 读取 PowerPoint (.pptx) 文件（zip+quick-xml） | `src/tools/office/pptx.rs` |
| `write_pptx` | 生成 PowerPoint (.pptx) 文件（标题 + 项目符号，手写 OOXML） | `src/tools/office/pptx.rs` |
| `parse_document` | LiteParse 文档解析（PDF/DOCX/XLSX/PPTX/图片；OCR 需配置远程服务） | `src/tools/liteparse.rs` |
| `screenshot_document` | 文档页面截图 | `src/tools/liteparse.rs` |
| `check_document_complexity` | 判断文档是否需要 OCR | `src/tools/liteparse.rs` |
| `compress` | 折叠旧历史区间为可逆摘要（D23 上下文折叠账本） | `src/tools/bcp_tools.rs` |
| `decompress` | 按 block id 恢复折叠的原文 | `src/tools/bcp_tools.rs` |
| `search_context` | 在折叠摘要中检索 | `src/tools/bcp_tools.rs` |
| `bcp_status` | 查看折叠账本状态与缓存计量 | `src/tools/bcp_tools.rs` |
| `run_plugin` | 调用已加载插件（`__list__` 列出；Wasm 沙盒/SKILL.md 技能）。⚠️ **仅在确实加载到插件时才注册** | `src/tools/builtin.rs` |

> 另有动态注册：MCP 工具前缀 `mcp__{server}__{tool}`（含 `list_resources` / `read_resource` 资源工具）、Wasm 插件工具前缀 `wasm_{name}`。
> 注：3 个 LiteParse 工具（`parse_document` / `screenshot_document` / `check_document_complexity`）**无条件注册**，是否可用取决于运行时 `init_liteparse()` 是否成功；这与 D35 文档描述的「enabled=false 则不注册」不同。

### 3.4 文档解析（LiteParse）
- **描述**：基于 liteparse Rust crate 的文档解析工具
- **源文件**：`src/tools/liteparse.rs`
- **功能点**：
  - `parse_document` — 解析文档提取文本/Markdown/JSON
  - `screenshot_document` — 生成文档页面截图
  - `check_document_complexity` — 判断文档是否需要 OCR
  - 支持格式：PDF / DOCX / XLSX / PPTX / 图片（PNG/JPEG）
  - 配置：OCR 语言、输出格式、最大页数、渲染 DPI
  - OCR 默认关闭；本构建不含 Tesseract，需配置 `[liteparse] ocr_enabled = true` 与 `ocr_server_url`（远程 OCR 服务）
  - 分工：文本型 PDF 要纯文本用 `read_pdf`；扫描件、需要版式/截图用 `parse_document` / `screenshot_document`

### 3.5 搜索引擎
- **描述**：统一的搜索抽象层 + 多引擎降级
- **源文件**：`src/tools/search/mod.rs`
- **功能点**：
  - `SearchEngine` trait — 统一搜索接口
  - `SearchCache` — 搜索缓存（TTL 过期）
  - `MultiEngineSearcher` — 多引擎优先级降级
  - 5 个搜索引擎实现：
    - Bing (`src/tools/search/bing.rs`)
    - DuckDuckGo (`src/tools/search/duckduckgo.rs`)
    - SearXNG (`src/tools/search/searxng.rs`)
    - Serper (`src/tools/search/serper.rs`)
    - 百度 (`src/tools/search/baidu.rs`)

### 3.6 WASM 插件系统 + 统一 Plugin 系统（P28，v0.7.0）
- **描述**：Extism Wasm 沙盒插件 + Host Functions 安全网关 + 统一 Plugin trait
- **源文件**：`src/tools/wasm_plugin.rs`、`src/tools/wasm_host_functions.rs`、`src/plugin/`
- **功能点**：
  - `WasmPluginTool` — 加载 WASM 插件作为工具（`info_name` / `info_description` / `info_parameters` / `execute` 约定）
  - **Host Functions 安全网关**（v0.7.0）：`host_log` / `host_http_get` / `host_http_post` / `host_read_file` / `host_write_file` / `host_exec`
  - **每插件权限声明**：`<name>.host.toml`（allowed_hosts / allowed_paths / allow_exec），无声明 = 最小权限纯计算
  - 域名白名单支持 `*` / `*.example.com`；路径白名单 canonicalize 防 `../` 逃逸
  - Manifest 强制内存上限 + 超时；execute 走 `spawn_blocking`
  - **Plugin trait**（P28）：`descriptor()` / `execute()` / `health()` / `reload()`
  - **PluginRouter**：注册/发现/路由，全局 OnceLock 单例
  - `ExtismPlugin` / `SkillMdPlugin` 两种适配器；`plugins/registry.toml` 显式声明（per-plugin 权限）优先，无配置时目录扫描
  - `run_plugin` 内置工具：Agent 直接调用（`__list__` 列出全部）

### 3.7 审批分级（Approval Gate）
- **描述**：把「工具调用是否放行」从硬拦截升级为按风险分级 + 按来源策略的闸门
- **源文件**：`src/tools/approval.rs`（风险档 / 决策 / Approver / TuiApprover）；闸门在 `src/tools/dispatcher.rs::execute_tool_call`；配置 `[approval]`；方案与实现记录见 `docs/approval-gate-plan.md`
- **功能点**：
  - 风险 4 档：`ReadOnly`（恒放行，不询问）/ `Write` / `Exec` / `Network`；内置工具显式分级表（`builtin_tier`），未知工具（`mcp__*`、Wasm 插件）按 `Exec` 兜底
  - 策略 `ApprovalMode`：`legacy`（默认，行为同改造前）/ `ask` / `auto` / `deny`；`[approval.origins]` 按来源（session key 前缀：tui / acp / telegram / wechat / wecom / qq）覆盖
  - `ask`：`TuiApprover` 发 `ApiEvent::ApprovalRequest` → TUI 弹窗（`y` 允许一次 / `a` 本次会话始终允许 / `n`·Esc 拒绝，`timeout_secs` 超时按拒绝，`ask_lock` 串行化）；无审批通道的来源（渠道）默认拒绝
  - `allow_tools` 列表、`command_allowed_prefixes` 命中不询问
  - 硬性拦截（危险命令模式 / shell 元字符 / 受保护文件，`check_command_hard`）先于闸门，不可被审批绕过
  - 来源与审批器挂在 `SessionScope`（`origin` / `approver` / `approval_gate_active`）；`gateway` 一个 dispatcher 服务所有渠道（按 scope 的 origin 选策略）

### 3.8 生命周期钩子（Hooks）
- **描述**：在工具调用前后执行用户配置的 shell 命令（`[hooks]`）
- **源文件**：`src/tools/hooks.rs`；闸门位置同 3.7（`execute_tool_call`：审批闸门之后、工具执行前）
- **功能点**：
  - `pre_tool_use`：退出码非 0 → 拒绝本次调用（stderr/stdout 摘要回给模型）；`post_tool_use`：只观测 / 记录，失败只告警
  - 环境变量：`RHERMES_TOOL` / `RHERMES_TOOL_ARGS`（参数 JSON）/ `RHERMES_ORIGIN`；post 另有 `RHERMES_TOOL_OK` / `RHERMES_TOOL_OUTPUT`（前 2000 字符）
  - Windows `cmd /C`，其它平台 `sh -c`；超时 `timeout_secs`（默认 10s，0 = 不超时）；空脚本 = 不启用

---

## 4. API 客户端 (api/)

### 4.1 DeepSeek API 客户端
- **描述**：DeepSeek Chat Completion API 客户端
- **源文件**：`src/api/mod.rs`
- **功能点**：
  - `ChatRequest` — 请求体构建（model/messages/stream/max_tokens/temperature/tools）
  - 同步请求 & SSE 流式响应
  - 自动重试（rate limit / 超时 / 网络错误，最多 3 次）
  - Token 用量追踪（`Usage` 结构：prompt/completion/cache 各维度）
  - `ApiEvent` 事件枚举（StreamChunk / ToolCalls / Done / Error / Usage / Balance）
  - Support for cached tokens tracking (cache_hit/miss tokens)

---

## 5. Provider 层 (provider/)

### 5.1 Provider Pool — 多 Provider 熔断与负载均衡
- **描述**：多 Provider 实例的加权轮询和熔断器健康检测
- **源文件**：`src/provider/pool.rs`
- **功能点**：
  - `ProviderPool` — 多 Provider 管理器
  - 调度策略：**多 Provider 加权轮询（nginx 平滑 WRR）+ 熔断降级**——weight 越大分到的请求越多；`weight = 0` 的 provider 排除在轮询之外；全部熔断时返回 `None`
  - `weight` 为**可配置生效字段**：`factory.rs` 读 `[providers.<name>].weight`（主 provider 缺省/0 回落 10，fallback 缺省 1）
  - **熔断器**三态（Closed / HalfOpen / Open）：连续失败 **3** 次断开、冷却 **30s** 后半开；成功即复位
  - 重试：可重试错误指数退避 `500×2^(n-1)` ms，最多 **3** 次（`max_retries()` 硬编码，未关联 `config.request.max_retries`）；4xx 不重试
  - 所有 Provider 共用 `DeepSeekTransport`，统一按 OpenAI 兼容 `/chat/completions` 发请求
  - OmniRoute 的 `x-omniroute-*` 注释元数据**已解析并发送**：`transport.rs` 在流结束前（`Done` 之前）任一尾注字段存在即 `tx.send(ApiEvent::ProviderMeta(...))`；TUI 直连通道消费（`tui/mod.rs` 更新状态栏）。已知缺口：SessionRouter 路径（`agent/session.rs`）直接丢弃、`EventSink` 无 `on_provider_meta`，渠道侧暂不可见

### 5.2 Transport trait — 协议抽象
- **描述**：将 API 调用抽象为 Transport trait
- **源文件**：`src/provider/transport.rs`
- **功能点**：
  - `Transport` trait：`send_request`/`send_request_streaming`
  - `DeepSeekTransport` 实现
  - 支持流式和同步请求

### 5.3 Transport 工厂
- **描述**：根据配置创建 Transport 实例
- **源文件**：`src/provider/factory.rs`
- **功能点**：
  - `create_main_transport` — 创建主 Transport
  - 自动配置 Provider 池

---

## 6. 多通道通信 (channel/)

### 6.1 Channel 抽象层
- **描述**：统一的 Channel trait 和消息收发接口
- **源文件**：`src/channel/mod.rs`
- **功能点**：
  - `Channel` trait：`start` / `send_message` / `name` / `send_formatted`（默认回退纯文本）/ `login_qrcode`（默认 None）/ `status` / `send_typing`
  - `ChannelManager` — 注册 / `start_all` / 广播 / 查状态 / 关闭；写 `home/channel_status.json`
  - `InboundMessage` — 统一入站消息格式（channel / chat_id / sender_id / content / timestamp_ms / metadata）
  - `ChannelStatus` — 通道运行时状态快照（connected / msg_count / last_error），由 `ChannelState` 原子量维护
  - ⚠️ `OutboundMessage` 类型定义后全仓零引用（死类型）

### 6.2 TUI 通道
- **描述**：ratatui 终端交互界面（v0.8.2 后 Codex CLI 化，D24）
- **源文件**：`src/tui/mod.rs`、`src/tui/channel.rs`、`src/tui/command_registry.rs`、`src/tui/composer.rs`、`src/tui/selection.rs`、`src/tui/markdown.rs`、`src/tui/render_cache.rs`
- **描述补充**：完整会话记录 `src/tui/transcript.rs`（P4）
- **决策文档**：`docs/decisions/D24-tui-codex-p123.md`
- **功能点**：
  - 聊天区 + 多行输入框（composer）+ 弹出式命令面板三层布局
  - **多行 composer**：字符级光标、中文双宽软折行、>8 行内部滚动、粘贴（bracketed paste，多行不误提交）、输入历史
  - **Shift+Enter / Ctrl+J 换行**，Enter 提交；↑↓ 三级分流（补全选择 → 行间移动 → 历史浏览）
  - **命令注册表**（30 命令统一管理：本地 22 + Router 8；`/skills` 为 `/skill` 别名，面板不重复显示），未知斜杠命令给相近建议不外发
  - **运行中提交排队（Steer 排队）**：`queued_inputs` FIFO——本轮 `Done` / `Error` / 取消收尾 / 命令回复到达后 `drain_queued_input()` 自动发送下一条；`Ctrl+C` 全停并清空排队（提示清空条数）
  - **审批弹窗（Approval 模式）**：`ApiEvent::ApprovalRequest` → `pending_approval`；`y`/Enter 允许一次，`a` 本次会话始终允许，`n`/Esc 拒绝，`Ctrl+C` 拒绝并取消本轮；等待审批期间不触发「请求停滞」误报
  - **Router 命令**：`/side <问题>` 旁路提问（读当前上下文快照，非流式、不带工具，不写入主对话）· `/incognito` 隐身（不召回 / 不写记忆）· `/memory forget` 清空本会话作用域记忆
  - **思考流**：`reasoning_content` 独立事件流；运行中显示最近 3 行预览，完成后折叠为思考块；`/thinking` 可开关
  - **Context 折叠查看**：`/bcp` 显示账本状态（估算 token / 折叠块 / 可折叠范围 / 缓存命中率）
  - **命令面板**：输入 `/` 弹出 Codex 风格列表（选中反显、数字直达、▲▼ 滚动指示）
  - **选择弹窗**：`/model use` 无参开提供商选择（★ 标当前），确认后走 router 链切换
  - **完整会话记录**：`Ctrl+T` 打开消息快照弹窗，↑↓ / PageUp/PageDown / Home/End 滚动，Esc 关闭
  - **底部 footer**：快捷键提示 + D23 折叠预算余量（活跃会话 Context 估算 / `[context].window_tokens`）；运行计时超一分钟显示 `Xm YYs`
  - **工具结果可诊断**：`Ctrl+T` 可查看完整工具输出；聊天区预览保留前 6 行 + 末 4 行，中间显示 `… +N lines`
  - Markdown 渲染（pulldown-cmark 事件驱动 + syntect/two-face 语法高亮，D21）
  - 渲染缓存（Fingerprint 指纹命中，流式增量廉价重算，D21）+ 宽度感知精确滚动条
  - thinking 过程展示（💭 折叠尾行）；流式输出实时渲染
  - TUI 模式日志只写文件（stderr 输出会盖画面）；panic 自动恢复终端状态
  - QR 码生成（`src/tui/qrcode.rs`）

### 6.3 微信个号通道
- **描述**：通过 iLink Bot API 接入微信个人号
- **源文件**：`src/channel/wechat/mod.rs`
- **功能点**：
  - 扫码登录
  - 消息接收轮询
  - 文本消息发送
  - Token 持久化

### 6.4 企业微信通道
- **描述**：企业微信智能机器人接入（API 模式长连接，免回调、免公网、免 AES 加解密）
- **源文件**：`src/channel/wecom/mod.rs`（模式门面）、`src/channel/wecom/stream.rs`（原生长连接客户端）
- **决策文档**：`docs/decisions/D19-wecom-stream.md`
- **功能点**：
  - `aibot_subscribe`（BotID + Secret）认证，`ping` 30s 心跳，断线指数退避重连（1s→30s）
  - 入站 `aibot_msg_callback` → 统一 inbound 管道；出站 `aibot_send_msg` 主动发送
  - 发送者白名单过滤（`allow_from`，按 userid）
  - 凭证缺失走 `Disabled` 变体（**不静默降级**），并如实上报连接状态
  - ⚠️ **未实现**：流式打字机（Sink 未接线）、6 分钟流窗口 / errcode `846608` 降级
  - ⚠️ 旧的 webhook + 自建应用轮询链路已于 **v0.7.34** 删除

### 6.5 Telegram Bot 通道
- **描述**：Telegram Bot API 接入
- **源文件**：`src/channel/telegram/mod.rs`、`src/channel/telegram/api.rs`、`src/channel/telegram/sink.rs`
- **功能点**：
  - Long Polling 消息接收
  - 文本/HTML Markdown 消息发送
  - 消息编辑（实时更新流式输出）
  - 打字状态指示（Typing indicator）
  - Chat ID 白名单过滤
  - ChannelEventSink 实现

### 6.6 QQ Bot 通道
- **描述**：QQ 官方 Bot API 接入（沙箱环境支持）
- **源文件**：`src/channel/qq/mod.rs`、`src/channel/qq/api.rs`
- **功能点**：
  - app_id/app_secret 换 access token（缓存，提前 60s 过期）→ WSS Gateway
  - op10 Hello → Identify（intents = 1 | (1<<25) | (1<<30)）→ op11 心跳 ACK → op0 Dispatch
  - 群聊（GROUP_AT_MESSAGE_CREATE）/ C2C 私聊（C2C_MESSAGE_CREATE）；发送先试群接口再试 C2C
  - **被动回复**：带 `msg_id`+`msg_seq` 引用回复，5 分钟窗口内最多 5 条，超窗自动回落主动消息（`REPLY_WINDOW_SECS=300` / `MAX_MSG_SEQ=5` / `REPLY_CACHE_CAP=128`）
  - 断线 **Resume/Identify 重连**（记录 `session_id`/`resume_gateway_url`，心跳 ticker 按世代退出，不残留不叠加）
  - `state_connected()` 基于 `ChannelState`，`status()` 如实反映连接状态
  - 沙箱环境开关（`sandbox.api.sgroup.qq.com` ↔ `api.sgroup.qq.com`）
- ⚠️ **已知缺口**：① `gateway setup` 向导不含 QQ（`gateway channel list` / `channel enable qq` 与配置模板 `[channels.qq]` 均已支持，凭证走 `.env`）；② 仅 gateway 模式注册（TUI 模式不加载）

### 6.7 Web 通道（❌ 已删除）
- **状态**：**v0.8.2 整体删除**。原为 axum HTTP 接口半成品（`send_message` 空实现、回复缓存只读不写、无任何调用方、`admin_token` 从不校验），`src/channel/web/` 已不存在。当前通道共五种：TUI / 微信 / 企微 / Telegram / QQ

---

## 7. MCP 客户端 (mcp/)

### 7.1 McpAdapter — MCP 协议适配器
- **描述**：MCP (Model Context Protocol) 客户端，将远程 MCP Server 工具包装为本地工具
- **源文件**：`src/mcp/adapter.rs`
- **功能点**：
  - 连接管理：connect / reconnect / shutdown
  - 工具列举与调用
  - `McpAdapterManager` — 多 Server 连接管理器
  - 健康检查
  - 请求取消
  - 日志级别设置

### 7.2 MCP 传输层
- **描述**：stdio / SSE / Direct 三种传输，按配置自动降级
- **源文件**：`src/mcp/transport.rs`（stdio）、`src/mcp/sse_transport.rs`（SSE / Direct）
- **功能点**：
  - `McpTransport`（stdio）— 启动子进程走 stdin/stdout，Windows 隐藏窗口；`command` 存在时优先
  - `McpSseTransport` — GET 探测 + 等 `endpoint` 事件拿 message_url，响应经 SSE 流按 id 路由
  - `McpDirectTransport` — SSE 探测失败时回退，直接 POST JSON-RPC（兼容非标准 Server）
  - 握手 `initialize`（protocolVersion 2024-11-05）→ `notifications/initialized` → `tools/list`；调用 `tools/call`
  - 请求超时 120s，超时发 `notifications/cancelled`
  - ✅ **工具列表热刷新**：`notifications/tools/list_changed` → adapter 重新 `tools/list` 并经 `watch` 广播 → 同步任务对 ToolRegistry `upsert`/`remove`（注册表内部可变、克隆共享），无需重启
  - ✅ **resources 工具化**：`resources/list` 探测成功的 Server 自动注册 `mcp__<server>__list_resources` / `mcp__<server>__read_resource`；同名冲突时跳过
  - ⚠️ Server 配置增删仍需重启（热刷新只覆盖已连接 Server 的工具列表）
  - 健康检查：首次等 30s，之后每 300s 一轮；调用失败自动重连一次再重试

### 7.3 McpToolWrapper — MCP 工具包装器
- **描述**：将 MCP 远程工具的调用包装为 Tool trait 实现
- **源文件**：`src/mcp/tool_wrapper.rs`
- **功能点**：
  - `mcp__` 前缀命名空间（自动避免工具名冲突）
  - 无缝融入 ToolRegistry + ToolDispatcher
  - resources 两工具（`McpListResourcesTool` / `McpReadResourceTool`）与 `sync_server_tools` 增删同步

### 7.4 MCP 配置与导入
- **描述**：MCP Server 配置管理
- **源文件**：`src/mcp/config.rs`、`src/mcp/import.rs`、`src/mcp/setup.rs`
- **功能点**：
  - 从 .mcp.json 文件导入 MCP Server 配置
  - 交互式添加 MCP Server 向导
  - 配置持久化

---

## 8. Gateway 守护进程 (gateway/)

- **描述**：无 TUI 的后台运行模式，通过 Channel 系统连接外部通道
- **源文件**：`src/gateway/mod.rs`、`src/gateway/setup.rs`
- **功能点**：
  - `rhermes gateway start` — 启动守护进程
  - `rhermes gateway stop` — 停止守护进程
  - `rhermes gateway status` — 查看运行状态
  - `rhermes gateway channel list` — 列出通道状态
  - `rhermes gateway channel enable <name>` — 启用通道
  - `rhermes gateway channel disable <name>` — 禁用通道
  - `rhermes gateway setup` — 交互式配置
  - PID 文件 + 信号优雅退出

---

## 9. 定时任务调度器 (scheduler/)

- **描述**：Gateway 模式下基于 cron 表达式定时执行 Agent 任务
- **源文件**：`src/scheduler/mod.rs`
- **功能点**：
  - cron 表达式解析（`cron::Schedule`）
  - 定期执行 Agent 任务并收集结果
  - 结果推送到指定 Channel（`channel:chat_id`）
  - 并发限制（Semaphore 控制同时执行数）
  - 任务的启用/禁用配置

---

## 10. 成本控制（已移除）

- ⚠️ **该模块已于 v0.7.36（`47ba060`）整体删除** —— `src/cost.rs`，560 行。
- 原设计的「五机制」（Flash-First 分级 / NEEDS_PRO 自动升级 / 辅助调用强制 Flash / 轮次自动压缩 / 成本仪表盘）**从未接入生产路径**，属全项目零引用的死代码。
- 当前的用量可见性由 `api::Usage`（`prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` / `cached_tokens` / `reasoning_tokens`）与 Provider 层统计承担。

---

## 11. 调试与日志 (debug/)

- **描述**：调试环缓冲区 + 会话追踪 + 报告导出
- **源文件**：`src/debug.rs`
- **功能点**：
  - `DebugEntry` — 事件循环记录（type/timestamp/round/content）
  - 环形缓冲区（最多 500 条）
  - `SessionDebug` — 会话级调试信息
  - 调试导出：`rhermes debug export <session-id>` 生成 JSON 报告
  - 多路日志输出（同时写控制台 + 文件）

---

## 12. CLI 入口 (main.rs)

- **描述**：clap derive 宏定义的 CLI 入口
- **源文件**：`src/main.rs`
- **子命令**：
  - `rhermes` — TUI 交互模式（`--resume` / `-r` 恢复上次会话）
  - `rhermes init [--dry-run] [--uninstall]` — 交互式初始化向导；`--dry-run` 只打印将写入/备份的文件，`--uninstall` 只删生成器文件（config.toml 需带头部标记；.env 只按行移除 config.toml 里 `[providers.*]` 对应的 `<NAME>_API_KEY`，用户自有键/注释保留；一切删除前都备份；数据目录保留）
  - `rhermes debug export <session-id>` — 导出调试报告
  - `rhermes gateway <start|stop|status|channel|setup>` — 守护进程管理
  - `rhermes mcp setup|remove|list|import` — MCP 客户端管理（**无 `add`**，添加走交互式 `setup`）
  - `rhermes mcp serve` — **作为 MCP server**（stdio JSON-RPC 2.0），向客户端暴露只读工具子集
  - `rhermes config init|check` — 配置管理

---

## 13. 初始化向导 (init.rs)
- **描述**：首次使用时的交互式配置引导
- **源文件**：`src/init.rs`
- **功能点**：
  - API Key 输入
  - 模型选择
  - 通道配置引导
  - 生成 config.toml + .env

---

## 14. CLI 命令总览

```bash
rhermes                         # TUI 交互模式
rhermes --resume                # 恢复上次会话
rhermes acp                     # ACP Agent 模式（stdio，被 Zed 等编辑器拉起，D26）
rhermes init                    # 初始化向导
rhermes debug export <id>       # 导出调试报告
rhermes gateway start           # 启动守护进程
rhermes gateway stop            # 停止守护进程
rhermes gateway status          # 查看状态
rhermes gateway channel list    # 列出通道
rhermes gateway channel enable  # 启用通道
rhermes gateway channel disable # 禁用通道
rhermes mcp setup               # 添加 MCP Server（向导）
rhermes mcp remove              # 移除 MCP Server
rhermes mcp list                # 列出 MCP Server
rhermes mcp import              # 从 .mcp.json 导入
rhermes config init             # 生成配置模板
rhermes config check            # 检查配置完整性
rhermes config save             # 保存带注释配置
rhermes secret set <NAME>       # 新增/更新密钥（隐藏输入；--value 直接给值）
rhermes secret list             # 列出密钥名（不显示值）
rhermes secret remove <NAME>    # 删除密钥
```

---

## 14b. RHermes 作为 MCP server (`mcp/server.rs`)

- **描述**：`rhermes mcp serve` 把 RHermes 变成 stdio MCP server（JSON-RPC 2.0，一行一条消息；支持批量数组；参数级错误回 -32602、未知方法 -32601、非法请求 -32600；工具执行放独立 task，单条结果上限 20,000 字符），供其它 Agent/编辑器调用
- **源文件**：`src/mcp/server.rs`；CLI 入口 `src/lib.rs`（`McpCommand::Serve`）
- **方法**：`initialize`（protocolVersion / `capabilities.tools` / serverInfo）/ `notifications/initialized`（忽略）/ `ping` / `tools/list` / `tools/call`；未知方法返回 `-32601`，坏 JSON 返回 `-32700`
- **暴露工具（只读白名单，定义在 `EXPOSED_TOOLS`）**：`read_file` / `search_content` / `glob` / `web_search` / `web_fetch` / `get_current_time` / `skill_list` / `kb_list`
  - 绝不暴露 `run_command` / `run_commands` / `write_file` / 插件 / memory 等写或执行类工具；工具自身校验照旧（read_file 仍受工作区边界与受保护文件检查约束）
  - `tools/list` 的 `inputSchema` 直接由现有 `ParamDef` 转 JSON Schema
- **客户端配置**：

```json
{
  "mcpServers": {
    "rhermes": { "command": "rhermes", "args": ["mcp", "serve"] }
  }
}
```

## 15. ACP Agent 模式 (acp/)
- **描述**：`rhermes acp` 子命令——stdio JSON-RPC 服务器（官方 `agent-client-protocol` SDK），被 Zed / JetBrains / Neovim 等 ACP 客户端拉起（D26）
- **源文件**：`src/acp/mod.rs`（协议骨架 / dispatch）、`src/acp/proxy.rs`（fs/terminal 工具代理 + 权限闸门 + 会话注册表）、`src/acp/sink.rs`（EventSink → `session/update`）、`src/acp/mcp_attach.rs`（会话级 MCP 接入）
- **功能点**：
  - `initialize` / `session/new` / `session/prompt` / `session/cancel` / `session/load` / `session/set_mode` 全链路；流式输出与工具调用三态映射
  - fs/terminal 工具代理给编辑器客户端（diff 呈现；客户端未声明能力时回退内置实现）
  - `request_permission` 标准分级闸门：写/命令必问、读类放行，`allow_always` 会话记忆
  - 客户端下发的 stdio `mcpServers` 会话级接入（工具 + resources 两工具注册进 `ToolRegistry::with_fallback(base)`）
  - ⚠️ 未实现：`session/list|resume|close` 等可选能力；mcpServers 的 http/sse 形态

---

## 统计概览

| 维度 | 数量 |
|------|------|
| 顶层模块 | 14 个目录 + debug.rs / lib.rs / main.rs |
| 代码规模 | 123 个 `.rs` / 68,996 行（2027-01-01，`wc -l` 口径，见 `docs/codegraph.md`） |
| 内置工具 | 39 个（另 `run_plugin` 条件注册、`wasm_*`、`mcp__*` 动态） |
| 搜索引擎 | 5 种（Bing/DuckDuckGo/SearXNG/Serper/百度） |
| 通信通道 | 5 种（TUI/微信/企微/Telegram/QQ）；QQ 官方 Bot 支持群聊 + C2C + 被动回复；Web 通道已随 v0.8.2 删除 |
| MCP 传输 | 3 种（stdio/SSE/Direct） |
| 测试 | `cargo test` 实测 889 个通过（887 lib 单测 + 2 kb_e2e 集成），另 3 个 jev 集成测试默认 `#[ignore]` |
| 危险命令黑名单 | 75 条（48 危险模式 + 27 链式绕过） |
| 学习模式 | 3 种（explore/scaffold/locked） |
| 代理模式 | 3 种（all/off/auto） |
| 成本等级 | ❌ 已移除（`cost.rs` 于 v0.7.36 整体删除） |
