# RHermes

> **RHermes** = **R**easonix + **Hermes**，也是 Rust 版 Hermes。

> **Rust 写的 AI Agent，越用越聪明。** 🦀

[![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-0.8.7-brightgreen.svg)](https://github.com/vbgood-cloud/RHermes)

不满足于"又一个 AI 助手"。DeepSeek 前缀缓存压到极限、工具并行调度榨干 IO、自进化技能让 Agent 越长越强、Jev 判断层给高频决策降本增效——用 Rust 写的，就该零妥协。

---

## 能干什么

| 能力 | 怎么做到的 |
|------|-----------|
| 🧠 **越用越聪明** | 自动从对话中提炼技能（Markdown Playbook），带使用统计和成功率，Curator 三态状态机自动淘汰/归档过期技能（30 天 → stale、90 天 → archived） |
| ⚡ **Token 省到极致** | 三段式 Context（Immutable Prefix + Append Log + Scratch），专为 DeepSeek 前缀缓存设计；压缩阈值 0.8、工具结果按工具分级截断 |
| ⚖️ **Jev 判断层（D18）** | 高频结构化判断（记忆保存 / 技能巡检 / 修复可信度 / 学习反思 / 搜索预筛）接入 System One 决策模型——单次前向出校准概率，300ms 级；纯增益非硬依赖，失败自动回退启发式 |
| 📚 **知识库学习模式** | `/learn` 一键进出：文档→知识图谱→引导式学习，带遗忘曲线复习（SM-2）、Bento 战绩面板、知识库导入导出，全通道可用 |
| 🔧 **39 个内置工具** | 文件读写 / ripgrep 搜索 / PDF 解析 / Office 文档(Excel/Word/PPT) / 命令执行 / 子 Agent 委派 / 知识库 kb_* / Wasm 插件 / 上下文折叠四工具 / MCP 远程工具（热刷新 + resources 工具） |
| 🔌 **统一 Plugin 系统** | Plugin trait + PluginRouter：Extism Wasm 沙盒插件（host functions 权限网关）与 SKILL.md 技能插件同一入口 |
| 🌐 **多渠道接入** | TUI 终端 / 微信个号 / 企业微信 / Telegram 稳定可用；QQ 已收尾（仅 gateway 模式，详见「渠道成熟度」） |
| 🦾 **Provider 高可用** | 10 类 Provider + 熔断器（连续 3 次失败 / 30s 冷却）+ 主备自动切换，全走 OpenAI 兼容协议 |
| 🔒 **安全分层** | 命令黑名单 75 条（48 危险模式 + 27 链式绕过，属**误操作防护**而非安全边界）/ 白名单 / 工作目录边界 / 配置写保护 / 内网 SSRF 防护 / Wasm 插件权限声明；**工具审批分级（Approval Gate）**：只读 / 写入 / 执行 / 联网四档 × 按来源策略（`mode` 默认 `legacy` 不启用闸门；配成 `ask` 时 TUI 弹窗询问，无审批通道的渠道按拒绝处理）；**生命周期 hooks**（pre/post_tool_use）；**Secrets 只写不读**（`rhermes secret`，只注入 run_command 环境变量） |
| 🧠 **记忆隔离** | SQLite + FTS5 三层记忆按**会话作用域**（`channel:chat_id`）隔离，多用户不串记忆；召回走 bm25 相对阈值 + 访问频次加权、临时注入不进历史；每轮对话经 LLM **蒸馏**后才入库（不再原样存问答）；`/incognito` 隐身、`/memory forget` 一键清空本会话记忆 |

---

## 3 秒上手

```bash
# 安装构建
git clone https://github.com/vbgood-cloud/RHermes
cd RHermes
cargo build --release

# 初始化 — 只需要配个 API Key
./rhermes init
./rhermes init --dry-run        # 只打印将写入/备份哪些文件，不落盘
./rhermes init --uninstall      # 卸载 init 生成的 config.toml/.env（保留数据目录与用户自有键）

# 开打
./rhermes
```

---

## 怎么用

```bash
# TUI 终端模式
rhermes                         # 进入交互式编程
rhermes --resume                # 恢复上次会话

# Gateway 后台模式 — 挂微信/Telegram 上
rhermes gateway start           # 启动守护进程
rhermes gateway setup           # 配置频道向导
rhermes gateway status          # 看状态
rhermes gateway stop            # 停了

# ACP Agent 模式（D26）— 被 Zed / JetBrains / Neovim 等 ACP 客户端经 stdio 拉起，无需手动运行
rhermes acp
                                 # 各 IDE 配置见 docs/acp-guide.md
                                 # 被 codeg 调用：见 integrations/codeg/README.md（uvx 转发器）

# 知识库学习模式
rhermes                         # TUI 里 /learn <文档或目录> 建库学习
                                # /learn <文档或目录> 进入；/stop 退出；/summary 阶段总结
                                # 复习面板自动按遗忘曲线出题

# MCP 远程工具（作为客户端）
rhermes mcp setup               # 添加 MCP Server（向导）
rhermes mcp list                # 看看连了哪些
rhermes mcp import servers.json # 批量导入

# 作为 MCP server（把自己暴露给其它 Agent/编辑器）
rhermes mcp serve               # stdio JSON-RPC，仅暴露只读工具子集

# Secrets — 只写不读的密钥（存 .env，注入 run_command 子进程环境变量，永不回显）
rhermes secret set GITHUB_TOKEN # 隐藏输入值
rhermes secret list             # 只列名字
rhermes secret remove GITHUB_TOKEN

# 配置
rhermes config init             # 生成带注释的配置模板
rhermes config check            # 检查配置有没有写对
```

TUI 里常用的新增命令：`/side <问题>` 旁路提问（带当前上下文，不写入主对话）· `/incognito` 隐身（本会话不召回、不写记忆）· `/memory forget` 清空本会话记忆。

---

## 架构（说人话版）

```
你发的消息
    ↓
[Channel] ← TUI / 微信 / 企业微信 / Telegram / QQ（channel/ 统一 trait）
    ↓
[SessionRouter] ← 按 channel:chat_id 分会话，互不串台；再按课程上下文分流
    ↓
[AgentSession] ← 核心大脑：Context管理 → 记忆召回 → Jev判断 → 调 AI → 跑工具 → 学技能
    ↓
[ProviderPool] ← DeepSeek→OpenAI→Ollama… 主 provider 优先，熔断了在备选间轮转
    ↓  ↓  ↓
[ToolDispatcher]      [MemorySystem]       [SkillEngine]
  39 个内置工具            SQLite+FTS5          Markdown Playbook
  · 文件 read/write/glob   三层记忆              自动进化
  · search_content         跨会话检索            成功率统计
  · run_command            用户画像              Curator 淘汰归档
  · web_search ──→ 多引擎降级（Bing/DDG/SearXNG/Serper/百度）
  · web_fetch  ──→ SSRF 防护 + <untrusted> 包裹 + 代理失效回退直连
  · delegate_task ──→ 子 Agent 独立跑
  · office: read/write_excel·docx·pptx
  · liteparse: parse_document / screenshot_document / check_document_complexity
  · kb_*: 知识库 8 件套（建库/追加/图谱/学习/测验/统计/列表/复位）
  · run_plugin ──→ Wasm 插件 / SKILL.md 技能插件（Extism 沙盒 + 权限网关）
  · mcp__*     ──→ 远程 MCP Server 工具（stdio/SSE/Direct 三传输；tools/list_changed 热刷新）
  · mcp__<server>__list_resources / read_resource ──→ MCP resources 也包装为工具
    ↓
[Judge] (D18) ← Jev 判断层：高频决策走结构化判断端点，非硬依赖、失败即回退
```

**工具下发规则**：11 个常驻工具（文件读写 / 命令 / 搜索 / 记忆 / 上下文折叠四工具等）每轮都发给模型；
其余工具按消息关键词分组启用，例如「表格 / 成表 / excel」→ Excel 组，「文档 / 报告 / docx」→ Word 组。
每轮界面会显示一行「本轮工具 12/39（已启用：Excel）」（11 个常驻 + 命中分组的工具，分母为 39 个内置工具），`/tools` 可查看常驻清单与全部关键词。

---

## 渠道成熟度（如实标注）

| 渠道 | 状态 | 说明 |
|------|------|------|
| **TUI** | ✅ 稳定 | 主入口；Codex CLI 化（D24）：多行 composer、命令面板、提供商选择弹窗；含 Markdown 渲染 + 语法高亮、流式输出、精确滚动 |
| **微信个号** | ✅ 稳定 | iLink Bot 扫码登录，收发/typing 全套 |
| **企业微信** | ✅ 文本可用 | 智能机器人 **WebSocket 长连接**（API 模式，免回调）；⚠️ 打字机流式未接线，当前为一问一答 |
| **Telegram** | ✅ 稳定 | Long Polling + MarkdownV2 + typing；**仅 gateway 模式注册** |
| **QQ** | ✅ 已收尾 | 官方 Bot API：WSS 收 + REST 发、断线 Resume 恢复、状态上报；已进 `gateway channel list|enable|disable` 与配置模板（`[channels.qq]`；`gateway setup` 向导暂未纳入）；仅 gateway 模式可用 |

> TUI 模式与 gateway 模式注册的通道集合不同：TUI 只挂 TUI + 微信 + 企微；Telegram / QQ 需走 gateway。

---

## 技术栈（激进版）

| 组件 | 选择 | 为什么 |
|------|------|--------|
| 语言 | Rust 2024 | 零成本抽象，不写 unsafe |
| 异步 | tokio | 工具并发调度，JoinSet 一把梭 |
| TUI | ratatui 0.30 + crossterm + pulldown-cmark + syntect | 终端下的 UI，不是凑合 |
| 搜索 | grep-regex + grep-searcher | Andrew Gallant 的 ripgrep 库，不多解释 |
| 搜索引擎 | scraper | 手撕 Bing/DDG HTML，不用 API Key |
| MCP 传输 | JSON-RPC stdio / SSE / Direct | 三种传输自动降级 |
| 数据库 | rusqlite + FTS5 | 全文检索记忆，嵌在进程里 |
| HTTP | reqwest | socks 代理、SSE 流、连接复用 |
| 插件沙盒 | extism | Wasm 插件 + host functions 权限网关 |
| 二维码 | qrcodegen | 微信扫码登录，BMP 手撸 |
| 判断层 | System One 兼容 API | 结构化判断（noul/choice/score），自托管兼容端点亦可 |
| ACP | agent-client-protocol SDK | stdio JSON-RPC，被 Zed 等编辑器拉起（D26） |

---

## 配置（极简版 config.toml）

```toml
[providers.deepseek]
base_url = "https://api.deepseek.com"
models = ["deepseek-v4-flash"]

[agent]
workspace = "/your/projects"     # 文件操作只允许在这个目录下
command_allowed_prefixes = ["git", "ls", "cat", "cargo", "python"]
bootstrap_tools = false          # 默认 false；设为 true 才在启动时预装 uv/Node.js/npm/npx 到 home/bin（并作为 run_command PATH 前缀）
# 白名单按命令名精确匹配，是真正的访问控制；不配白名单 = 所有命令都能跑（黑名单只是误操作防护，不是安全边界）
# run_command 以当前用户权限执行，不局限于工作目录

[jev]                            # D18 判断层（可选，纯增益）
enabled = true
base_url = "https://api.typesafe.ai"   # 或自托管兼容端点
model = "jev-latest"                   # 默认值；可覆盖为具体模型名
min_confidence = 0.6                   # 低于此置信度走回退

[approval]                       # 工具审批分级（默认 legacy = 不启用，行为同改造前）
mode = "legacy"                  # legacy | ask | auto | deny（可按 [approval.origins] 分来源覆盖）

[hooks]                          # 生命周期钩子（默认空 = 不启用）
# pre_tool_use = ""              # 退出码非 0 → 拒绝本次工具调用
# post_tool_use = ""             # 只观测/记录
```

API Key 放 `.env`：
```
DEEPSEEK_API_KEY=sk-your-key
TYPESAFE_API_KEY=your-key        # 启用判断层才需要
```

`config.toml` 实际有 23 个配置段；完整带注释模板：`rhermes config init` 一把生成。

---

## 项目状态

| 指标 | 值 |
|------|:---|
| 版本 | **v0.8.7**（2026-12-12 发布；v0.8.4–v0.8.7 tag 均已推送远端） |
| 代码规模 | 123 个 `.rs` 文件（68,958 行，`src/` 目录 wc -l 口径；2027-01-01 统计） |
| 内置工具 | 39 个（+ 条件注册 `run_plugin`、`wasm_*`、`mcp__*`） |
| 测试 | 实测 889 个通过（887 lib 单测 + 2 kb_e2e 集成；另有 3 个 jev 集成测试默认 `#[ignore]`，需真实凭证） |
| 顶层模块 | 14 个目录 + `debug.rs` / `lib.rs` / `main.rs` |
| 支持渠道 | TUI / 微信 / 企业微信 / Telegram / QQ（QQ 仅 gateway 模式） |
| 可执行程序 | rhermes |
| AI Provider | omniRoute / OpenAI / DeepSeek / SiliconFlow / Zhipu / Moonshot / Ollama / Groq / New API / LM Studio |
| 搜索引擎 | 5 种（Bing / DuckDuckGo / SearXNG / Serper / 百度） |

### 近期亮点（v0.7.9 → v0.8.7）

- **未发布（2026-12-27/28）**
  - **工程重构专项（2026-12-27）**——纯机械、零行为变化的代码质量五连：`tools/builtin.rs` 5461 行拆为 11 个域模块 + 35 行 re-export shim，`tui/mod.rs` 5150 行拆为 6 个域模块 + 主文件（方法体逐行保真校验，对外 API 不变）；毒锁恢复（新增 `core/lock.rs`，非测试 `.lock().unwrap()` 清零，Gateway/渠道长驻进程不再因持锁 panic 连锁崩溃）；错误类型化（12 个手写错误枚举迁 thiserror，文案逐字节一致；新增 `channel/error.rs` `ChannelError`）；依赖收敛（删除零调用的 argon2，移除 walkdir 直接依赖）
  - **工具审批分级（Approval Gate）**：`src/tools/approval.rs`——风险 4 档（只读 / 写入 / 执行 / 联网，未知工具按执行档）+ 按来源策略（`legacy` 默认 / `ask` / `auto` / `deny`，`[approval.origins]` 可分渠道覆盖）；闸门在 `ToolDispatcher::execute_tool_call`，TUI 弹窗（y 允许一次 / a 全允许 / n 拒绝，超时按拒绝）；默认 `mode = "legacy"`（不启用闸门），配成 `ask` 时无审批通道的渠道按拒绝处理；硬性拦截（危险命令模式 / shell 元字符 / 受保护文件）不可被审批绕过。方案见 [docs/approval-gate-plan.md](docs/approval-gate-plan.md)
  - **生命周期 Hooks**：`src/tools/hooks.rs` + `[hooks]`——`pre_tool_use`（退出码非 0 → 拒绝本次调用）/ `post_tool_use`（只观测），环境变量 `RHERMES_TOOL` / `RHERMES_TOOL_ARGS` / `RHERMES_ORIGIN`（post 另有 `RHERMES_TOOL_OK` / `RHERMES_TOOL_OUTPUT`）
  - **Secrets 只写不读**：`rhermes secret set|list|remove`，存 `.env`（在受保护文件名单），`run_command` 子进程注入为环境变量、值不进上下文
  - **记忆系统 P0/P1/P2**：`memories` 表加 `scope`（= 会话 key `channel:chat_id`）隔离多用户记忆；召回改为临时 system 注入（不进 append-only log）；bm25 相对阈值 + `access_count` 加权排序；每轮对话经 LLM `distill_memory` 蒸馏后才入库（不再原样存问答）；`update()` + FTS 同步、`store()` 去重、中文 LIKE 兜底、Gateway 注入 `USER.md`/`MEMORY.md`、`/incognito`、`/memory forget`、渠道会话 `session_messages` 落盘；清理死代码 `memory_manager.rs` 等
  - **TUI 交互**：运行中提交改为**排队**（本轮 `Done` 后自动发送；`Ctrl+C` 全停并清空排队）· `/side <问题>` 旁路提问（带上下文、不写入主对话）· `/incognito` · `/memory forget`
  - **构建**：dev profile `debug = "line-tables-only"` + 依赖 `debug = false`（Windows PDB 体积 2.7 G → 0.3 G）
- **v0.8.7（2026-12-12）**
  - **TUI 主题系统（D27）**：26 个语义颜色 token + 4 套内置预设（`default` / `light` / `nord` / `gruvbox-dark`），支持 `home/themes/*.toml` 自定义主题与 `/theme` 命令，切换即时重绘
  - **发布前全量修复（21 项）**：路径/命令安全边界与 SSRF 逐跳校验、Ctrl+C 取消本轮、`/new` 会话重置、工具关键词下发、`--resume` 上下文回填、费用单价可配置、截图落盘、`parse_document` OCR 配置继承、`read_excel` 旧版 `.xls` 提示等
  - **MCP 工具热刷新 + resources 工具化**：`notifications/tools/list_changed` → `ToolRegistry::upsert/remove`（注册表内部可变、克隆共享），新增/删除/变更的工具无需重启即时进入 LLM tools；每个支持 `resources/list` 的 Server 自动获得 `mcp__<server>__list_resources` / `read_resource`；ACP 会话注册表改 `with_fallback(base)`，会话级 MCP 与热刷新新增工具实时可见
  - 编译告警清零（26 → 0）
- **v0.8.6（2026-12-06）**
  - ACP 回合等待移出 SDK dispatch loop，修复 cancel 失效与权限自锁；全量 TCK 72 passed / 0 failed / 78 skipped（verdict conformant）
- **v0.8.5（2026-12-05）**
  - **D26 ACP Agent 模式**：`rhermes acp` 子命令——官方 agent-client-protocol SDK，stdio JSON-RPC 服务器，可被 Zed / JetBrains / Neovim 等 ACP 客户端拉起：流式输出、工具调用可视化、fs/terminal 代理（编辑器 diff 呈现）、request_permission 分级权限闸门、mcpServers 接入、session/load 历史回放、modes=provider 切换（详见 [docs/decisions/D26-acp-agent.md](docs/decisions/D26-acp-agent.md)）
  - 全局单例改会话作用域（`core/session_scope.rs`，ACP 多会话 cwd 隔离）；搜索/列表工具路径边界加固；自动记忆提炼真正执行 tool_calls；`all_tool_defs()` 与 system prompt 工具清单对齐注册表
- **v0.8.4（2026-12-03）**
  - 修复 Linux/macOS CI 长期红灯（Windows 专属路径断言补平台门控）；内部命名 ACP → BCP（上下文折叠四工具 `acp_status` → `bcp_status`，`/acp` → `/bcp`）
- **v0.8.3（2026-12-03 发布）**
  - **D24 TUI Codex CLI 化 P1-P3**：23 命令统一注册表（`/skills` 为 `/skill` 别名）+ 未知命令建议、多行 composer（Shift+Enter 换行 / 粘贴 / 历史浏览 / 中文双宽软折行）、Codex 式命令面板、`/model use` 提供商选择弹窗、TUI 模式日志只写文件（修复盖屏）+ panic 自动恢复终端
  - **D23 Context 折叠账本**：billion-context 式可逆压缩（FoldBlock + compress/decompress/search_context/bcp_status 四工具 + 混合触发 + 缓存计量）
  - **`/model` 三合一**：`list`（★ 标当前）/ `use`（切换+熔断重置+粘性+持久化）/ `set`（换模型）；Provider 池**粘性调度**与流式重试、主备权重缺省修复（401 轮换故障根因）
  - D21 TUI 渲染层升级（ratatui 0.30 + pulldown-cmark + syntect 高亮 + 渲染缓存）；D22 Portable 可移动性收口（运行时路径全部锚定 exe 目录）；P0/P1/P2 三轮修复：单测非确定性与 panic 修复、**QQ 通道收尾**（配置模板 + 状态上报 + `gateway channel list|enable`；`gateway setup` 向导未纳入）、**Provider 池加权轮询**接线、死代码/死依赖/编码残留清理
- **v0.8.1–v0.8.2** 移除 GUI（v0.8.1）与 Web 通道（v0.8.2，不可用半成品、全仓库无调用方）
- **v0.8.0** 移除教育版（edu P2P 教学班）：删除 `src/edu/`、rhermes-stu / rhermes-teacher 两个 bin 与 iroh 依赖族；`/learn` 知识库学习模式完整保留
- **v0.7.28–40** 企业微信**智能机器人长连接**（D19 · API 模式）：主动 wss 连出、免公网回调、免 AES 加解密；`aibot_subscribe` 认证 + ping 30s 心跳 + 指数退避重连；旧 webhook/轮询链路整体删除；⚠️ 确诊网关按 **TLS 指纹**区别对待 → 必须 `native-tls`
- **v0.7.36** 删除死代码 `cost.rs`（560 行，全项目零引用）
- **v0.7.23–27** learn 体验打磨：库名/图谱中文名不再被改写，答题后无响应修复，用户指南完善
- **v0.7.28** 文档-代码一致性全量审计：修正 24 篇 + 新增 `docs/modules/` 8 篇
- **v0.7.20–22** D18 判断层 P1–P3：记忆保存、技能巡检、修复可信度、学习反思、搜索预筛五处接入
- **v0.7.1–8** `/learn` 知识库学习系统全链路：建库闭环 / 遗忘曲线 SM-2 / 图谱点亮 / 导入导出

详细功能清单见 [FEATURES.md](FEATURES.md)。

### 文档导航

| 想了解 | 看这个 |
|--------|--------|
| 全局架构、分层、数据流、命令树 | [docs/architecture.md](docs/architecture.md) |
| 单模块纵深（调度器/插件/MCP/Provider/判断层/Gateway/通道） | [docs/modules/](docs/modules/README.md) |
| **ACP 使用教程（Zed / JetBrains / Neovim / Emacs / VS Code）** | [docs/acp-guide.md](docs/acp-guide.md) |
| **TUI 主题（内置预设 / 自定义主题 / 26 个颜色 token）** | [docs/tui-themes.md](docs/tui-themes.md) |
| **工具审批分级（Approval Gate）方案与实现记录** | [docs/approval-gate-plan.md](docs/approval-gate-plan.md) |
| 功能清单 | [FEATURES.md](FEATURES.md) |
| 护栏与修复管线 | [docs/guardrails.md](docs/guardrails.md) |
| `/learn` 知识库学习 | [docs/learn-user-guide.md](docs/learn-user-guide.md) |
| 微信 / 企微接入 | [docs/wechat-setup.md](docs/wechat-setup.md) |
| 网络代理 | [docs/proxy.md](docs/proxy.md) |
| 版本历史 | [docs/CHANGELOG.md](docs/CHANGELOG.md) |
| 代码图谱（自动生成） | [docs/codegraph.md](docs/codegraph.md) |
| **文档-代码一致性审计** | [docs/doc-code-audit-report.md](docs/doc-code-audit-report.md) |

---

## License

MIT — 随便用，改了记得说一声。
