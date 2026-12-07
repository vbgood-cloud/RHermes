# RHermes ACP 使用教程

> 适用版本：v0.8.6 及以上（`rhermes --version` 可查）
> 协议实现：官方 `agent-client-protocol` SDK 5.6.1，协议版本 v1
> 本文覆盖：Zed / JetBrains 系 IDE / Neovim / Emacs / VS Code / codeg

---

## 1. 它是什么

ACP（Agent Client Protocol）是**编辑器 ↔ AI Agent** 之间的标准协议：编辑器负责 UI、缓冲区、终端和权限弹窗，Agent 负责推理和工具调用，两者通过 **stdio 上的 JSON-RPC** 通信。

RHermes 在这里扮演 **Agent 一侧**，入口是子命令 `rhermes acp`：

```
┌─────────────┐   stdio JSON-RPC   ┌──────────────┐   HTTPS   ┌──────────────┐
│  IDE 插件   │ ◄────────────────► │ rhermes acp  │ ◄───────► │ Provider API │
│ (客户端)    │   session/update   │  (Agent)     │           │ (DeepSeek等) │
└─────────────┘                    └──────────────┘           └──────────────┘
      │                                   │
      │ fs / terminal / 权限弹窗           │ 内置工具 / MCP / 记忆 / 技能 / Context 折叠
      ▼                                   ▼
   你的编辑器                           <exe目录>/home/
```

**关键点**：`rhermes acp` 不需要你手动启动，由 IDE 作为子进程拉起。你在终端里直接敲它只会看到一个等待 stdin 的进程（无输出、不退出），那是正常的——按 `Ctrl+C` 退出即可。

**它和 TUI 模式的关系**：同一个 `AgentSession` 引擎，同一套工具、记忆、技能、Context 折叠账本，只是把事件输出换成了 ACP 的 `session/update`，把文件读写/命令执行换成了编辑器代理（或内置回退）。

---

## 2. 能力速览

| 能力 | 状态 | 说明 |
|------|:---:|------|
| 流式回复 | ✅ | `agent_message_chunk` 逐块推送 |
| 工具调用可视化 | ✅ | `tool_call` / `tool_call_update` 三态（pending / in_progress / completed） |
| 编辑器写文件（diff） | ✅ | 客户端声明 `fs.writeTextFile` 时走代理，Zed 会弹 diff 待确认 |
| 编辑器读文件 | ✅ | 客户端声明 `fs.readTextFile` 时走代理，读类**不弹权限** |
| 编辑器终端执行 | ✅ | 客户端声明 `terminal` 时在 IDE 终端里跑；否则回退内置执行（同样过权限闸门） |
| 权限闸门 | ✅ | 写文件 / 执行命令必问；三选项：允许一次 / 本次会话始终允许 / 拒绝 |
| 会话历史恢复 | ✅ | `session/load`，SQLite 精确加载 + `home/session.json` 回退，历史回灌 Context |
| 模式切换（modes） | ✅ | provider 池列表，`session/set_mode` 切换，成功推 `current_mode_update` |
| 命令面板 | ✅ | 13 条 `/` 命令随 `session/new` 下发 |
| 用量上报 | ✅ | `usage_update`（used=本轮 prompt_tokens，size=`[context].window_tokens`） |
| 上下文折叠事件 | ⚠️ | 仅当客户端声明 `session.compaction` 才下发 |
| MCP Servers | ⚠️ | 仅 **stdio** 传输；`http`/`sse` 会告警并跳过 |
| ACP 层鉴权（authenticate） | ❌ | 未实现；凭据由 RHermes 启动时从 `.env` 读取 |

---

## 3. 前置准备

### 3.1 部署与自检

ACP 模式读的是**可执行文件同目录**的配置，和你在哪里启动无关（可移动模式，见 D22）。

```powershell
# 1) 确认二进制在部署目录
E:\ai\new\rhermes.exe --version

# 2) 确认配置完整（检查的是 exe 同目录的 config.toml + .env）
E:\ai\new\rhermes.exe config check
# 期望输出：✅ 配置检查通过

# 3) 首次使用可以走向导
E:\ai\new\rhermes.exe init
```

目录结构应是：

```
E:\ai\new\
├── rhermes.exe
├── config.toml          # 非敏感配置（模型、provider 池、context 窗口等）
├── .env                 # 敏感凭证：DEEPSEEK_API_KEY=sk-xxx 等
├── rhermes.log          # 运行日志（自动生成）
└── home\                # 数据目录：会话、记忆、技能、折叠账本
```

### 3.2 凭证必须提前配好

ACP 协议里有 `authenticate` 请求，但 **RHermes 没有实现它**——它把凭证当作启动前置条件，进程一起来就从 `.env` 读。所以顺序是：

1. 先手工确认 `rhermes config check` 通过；
2. 再让 IDE 拉起 `rhermes acp`。

反过来做的话，IDE 里会表现为「能连上但一发消息就报没 key」。

`.env` 的键名规则是 `{PROVIDER}_API_KEY`（大写），例如：

```dotenv
DEEPSEEK_API_KEY=sk-xxxxxxxx
# 有多个 provider 就都写上，模式切换（modes）才有候选
SILICONFLOW_API_KEY=sk-yyyy
```

### 3.3 路径写法：三种坑

**① JSON 里反斜杠要双写**（几乎所有 IDE 的配置都是 JSON）：

```jsonc
"command": "E:\\ai\\new\\rhermes.exe"   // ✅
"command": "E:\ai\new\rhermes.exe"      // ❌ 非法转义
"command": "E:/ai/new/rhermes.exe"      // ✅ 正斜杠也可以，最省心
```

**② 路径含空格**时不用手工加引号（JSON 字符串本身已界定边界），但 **Lua / TOML / Elisp 里要按各自语法处理**，详见各 IDE 小节。

**③ 不要只拷 exe**。`config.toml`、`.env`、`home/` 是运行时依赖，单独把 exe 放到别处会读不到 key、也读不到历史会话。

### 3.4 不装 IDE 也能先冒烟

想确认二进制本身没问题，用下面这段 PowerShell 直接把一次 `initialize` 请求喂进去（`stdin` 结束后进程会自动退出）：

```powershell
$exe  = "E:\ai\new\rhermes.exe"
$init = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":true,"writeTextFile":true},"terminal":true},"clientInfo":{"name":"smoke","version":"1.0"}}}'
$init | & $exe acp
```

期望看到一行 JSON 响应，其中包含：

```json
{"jsonrpc":"2.0","id":1,"result":{
  "protocolVersion":1,
  "agentCapabilities":{"loadSession":true},
  "agentInfo":{"name":"RHermes","title":"RHermes 终端 AI 编程 Agent","version":"0.8.6"}
}}
```

如果这一条能出结果，说明 ACP 服务器本身正常，接下来 99% 的问题都在 IDE 配置写法上。

---

## 4. 通用运行时行为

理解这几条，能省掉大半排查时间。

### 4.1 会话与工作区

- 每个 `session/new` 都带一个 `cwd`（编辑器下发的项目根目录），RHermes 把它作为**该会话的工作区**。
- 工作区是**会话级**的（`core/session_scope.rs` 的 task-local），**不改进程 cwd**——所以同一个 `rhermes acp` 进程里开多个项目会话，互不串扰。
- 相对路径默认按会话工作区解析；目前只使用 `cwd` 这一个目录，`additionalDirectories` 尚未纳入工具边界。

### 4.2 权限闸门（最重要）

| 操作 | 行为 |
|------|------|
| 读文件 / 列目录 / 搜索 | **静默放行**，不打扰 |
| 写文件 / 改文件 | 弹 `session/request_permission` |
| 执行命令 | 弹 `session/request_permission` |

三个选项（`name` 由 RHermes 下发，多数客户端会原样显示）：

- **允许一次**（`allow_once`）— 只放行这一次
- **本次会话始终允许**（`allow_always`）— 本会话内**该工具**不再问（记忆是会话级的，**不持久化**，重开会话会再问）
- **拒绝**（`reject_once`）— 模型会收到拒绝结果并改道（通常是换个做法或来问你）

客户端没有实现权限弹窗时，`request_permission` 请求会失败，错误原样回给模型——**不会静默执行**，这是符合协议的安全默认，不是 bug。

### 4.3 能力协商与回退

`initialize` 时客户端上报自己的 `clientCapabilities`，RHermes 据此决定走代理还是内置：

| 客户端能力 | 有 | 没有 |
|------|------|------|
| `fs.readTextFile` | 走编辑器读（能读到未保存的缓冲区） | 用内置 `read_file` |
| `fs.writeTextFile` | 走编辑器写（**能看到 diff**） | 用内置写盘（无 diff，只有权限弹窗） |
| `terminal` | 在 IDE 终端执行，输出可见可复现 | 内置执行，输出回到对话里 |
| `session.compaction` | 下发折叠事件 | 折叠照常做，只是客户端看不到 |

所以「Zed 里改文件能看到 diff、Neovim 里只弹权限框」这类差异，来自客户端能力声明，不是 RHermes 的差异。

### 4.4 命令面板：13 条

`session/new` 之后会推 `available_commands_update`，在 IDE 的输入框里敲 `/` 就能看到：

```
/version  /config  /compress  /note  /bcp  /skill  /recall
/archive  /plan    /model     /learn  /stop /summary
```

常用几条：

- `/compress` — 手动触发上下文压缩（长会话卡住时先试这个）
- `/bcp` — 查看 Context 折叠账本状态
- `/plan <任务>` — 先出结构化计划，确认后执行
- `/model` — 查看当前模型；`/model set <名称>` 切换
- `/recall <关键词>` — 跨会话记忆检索

### 4.5 模式（modes）与模型切换

`modes` 来自 provider 池配置。切换有两条路：

1. IDE 的 modes 下拉（Zed 在 Agent 面板顶部）→ 发 `session/set_mode`
2. 对话里 `/model set <名称>`

两条路都作用于**当前会话**。provider 池怎么配见 `config.toml` 的 `[providers.*]` 段。

### 4.6 历史恢复

`initialize` 声明了 `loadSession: true`。客户端据此可以列出历史会话并调 `session/load`：

- 历史从 SQLite `session_messages` 精确加载，找不到再回退 `<exe目录>/home/session.json`；
- 回放给 IDE 的 UI，**同时**通过 `seed_history` 回灌到 Context；
- 所以 load 之后继续提问，是接着原来那段对话说，而不是从空白开始。

访问不存在的会话返回 `-32002`。

### 4.7 日志

| 位置 | 内容 |
|------|------|
| **stdout** | 只有 JSON-RPC 协议帧，绝不混日志 |
| **stderr** | 运行日志（IDE 一般会转发到自己的日志面板） |
| `<exe目录>\rhermes.log` | 完整日志，含 `ACP 客户端能力: fs_read=… fs_write=… terminal=… compaction=…` 这一行 |

排查时第一件事就是看 `rhermes.log` 里那行能力协商结果——它直接告诉你该不该期待 diff。

### 4.8 MCP Servers

编辑器可以在 `session/new` 里带 `mcpServers`，RHermes 会话级接入（复用 `McpAdapter`，60s 接入超时不阻断建会话）：

- **stdio** 传输 ✅
- **http / sse** ⚠️ 告警后跳过

接入的工具名形如 `mcp__<server>__<tool>`，支持 `resources/list` 的 Server 还会多出 `mcp__<server>__list_resources` / `read_resource`。MCP 工具热刷新（`tools/list_changed`）在 ACP 会话里同样生效，无需重开会话。

注意：**IDE 自己的 MCP 配置不一定经 ACP 下发**。Zed 会把 MCP 经 ACP 转发给自定义 agent；其他客户端不一定，需要看各自的文档，或在 RHermes 的 `config.toml` 里直接配（进程级 MCP 对所有 ACP 会话生效）。

---

## 5. 各 IDE 接入

### 一页速查

| IDE | 配置文件 | 关键字段 | 入口 |
|------|------|------|------|
| Zed | `%APPDATA%\Zed\settings.json` | `agent_servers` | 命令面板 `agent: open settings` |
| JetBrains 系 | `%USERPROFILE%\.jetbrains\acp.json` | `agent_servers` | AI Chat → agent 下拉 → Add Custom Agent |
| Neovim (CodeCompanion) | `init.lua` | `adapters.acp.rhermes` | `:CodeCompanionChat adapter=rhermes` |
| Emacs (agent-shell) | `init.el` | `agent-shell-make-agent-config` | `M-x agent-shell--dwim` |
| VS Code (ACP Client) | `settings.json` | `acp.agents` | 活动栏 ACP 图标 → `+` → Connect |
| codeg | 应用内 Settings | 走 uvx 转发器 | Settings → Agents → Add custom agent |

### 5.1 Zed（原生 ACP，体验最好）

**配置文件**：`%APPDATA%\Zed\settings.json`（Windows）/ `~/.config/zed/settings.json`（Linux）/ `~/.zed/settings.json`（macOS 旧路径）

**配置**：

```jsonc
{
  "agent_servers": {
    "RHermes": {
      "type": "custom",
      "command": "E:\\ai\\new\\rhermes.exe",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

**入口操作**：

1. 命令面板（`Ctrl+Shift+P`）执行 `agent: open settings`
2. 定位到 **External Agents** → **Add Agent** → **Add Custom Agent**
3. 填名称 `RHermes`、命令、参数 `acp`（等价于上面的 JSON）
4. 打开 Agent 面板（`Ctrl+?` 或命令面板 `agent: new thread`），右上角选 RHermes

**验证 diff 是否生效**：让它改一个文件，应弹出 diff 视图，点 Accept 后落盘。如果只弹权限框不见 diff，说明 `fs.writeTextFile` 没协商上——看 `rhermes.log` 的 `ACP 客户端能力` 行。

**日志**：命令面板 `dev: open acp logs`；同时看 `E:\ai\new\rhermes.log`。

**实测版本**：Zed 1.29.3（接入 / 流式 / modes 已通过）。

---

### 5.2 JetBrains 系（IDEA / PyCharm / WebStorm / GoLand …）

通过 **AI Assistant 插件**接入自定义 ACP agent，无需 JetBrains AI 订阅。

**配置文件**：`%USERPROFILE%\.jetbrains\acp.json`（Windows）/ `~/.jetbrains/acp.json`（macOS、Linux）

```jsonc
{
  "default_mcp_settings": {
    "use_custom_mcp": true,
    "use_idea_mcp": false
  },
  "agent_servers": {
    "RHermes": {
      "command": "E:\\ai\\new\\rhermes.exe",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

**入口操作**：

1. 装好 **AI Assistant** 插件，打开 AI Chat 工具窗口
2. 右上角 agent 下拉 → **Add Custom Agent**（或先重启 IDE，配置里的 agent 会直接出现在列表）
3. 选中 RHermes，开始对话

**注意**：

- **WSL 项目不支持**，只能是本机路径（确实是本机 Windows 项目就没问题）
- 首次对话会弹权限框，语气和 IDE 自带 agent 一致
- 项目根目录会作为 `cwd` 下发，相对路径都在项目内

**日志**：AI Chat 右上角菜单 → **Get ACP Logs**；需要更详细时在 IDE Registry（`Ctrl+Shift+A` 搜 `Registry`）里打开 `llm.agent.extended.logging`。

---

### 5.3 Neovim —— CodeCompanion.nvim

CodeCompanion 内置 ACP 适配器类型，新增一个自定义适配器即可。

**配置**（`init.lua` 或 `lua/plugins/codecompanion.lua`）：

```lua
require("codecompanion").setup({
  adapters = {
    acp = {
      rhermes = {
        name = "rhermes",
        formatted_name = "RHermes",
        type = "acp",
        roles = { llm = "assistant", user = "user" },

        -- Windows 用正斜杠最省事；含空格时路径整体仍在字符串里，无需额外引号
        commands = { default = { "E:/ai/new/rhermes.exe", "acp" } },

        defaults = { mcpServers = {}, timeout = 20000 },

        parameters = {
          protocolVersion = 1,
          clientCapabilities = {
            fs = { readTextFile = true, writeTextFile = true },
            -- 想要内置终端执行就加 terminal = true
          },
          clientInfo = { name = "CodeCompanion.nvim", version = "1.0.0" },
        },

        handlers = {
          lifecycle = {
            setup = function() return true end,
          },
          request = {
            build_messages = function(self, messages, capabilities)
              return require("codecompanion.adapters.acp.helpers")
                .build_messages(messages, capabilities)
            end,
          },
        },
      },
    },
  },
})
```

**用法**：

```vim
:CodeCompanionChat adapter=rhermes
```

**要点**：

- 最稳的做法是**照抄你当前版本里的 `codecompanion/adapters/acp/goose.lua`**，把命令和名字换掉——`handlers` 的签名在各版本间调整过，抄现成的不会错。
- 只声明 `fs` 不声明 `terminal` 时，跑命令会回退到 RHermes 内置执行；输出出现在对话里。
- Neovim 侧还有 `agentic.nvim`、`avante.nvim` 等也支持 ACP，配置思路相同：**可执行文件 + 参数 `acp`**。

---

### 5.4 Emacs —— agent-shell.el

依赖 `acp.el`，两者都从 MELPA 安装。

**配置**（`init.el`）：

```elisp
(require 'agent-shell)

(defun my/rhermes-agent-config ()
  "构造 RHermes 的 ACP agent 配置。"
  (agent-shell-make-agent-config
   :identifier 'rhermes
   :mode-line-name "RHermes"
   :buffer-name "RHermes"
   :shell-prompt "RHermes> "
   :shell-prompt-regexp "RHermes> "
   :client-maker (lambda (buffer)
                   (agent-shell--make-acp-client
                    :command "E:/ai/new/rhermes.exe"
                    :command-params '("acp")
                    :environment-variables nil
                    :context-buffer buffer))
   :install-instructions "把 rhermes.exe 及其 config.toml / .env 放到固定目录。"))

;; 启动：M-x 后执行
;; (agent-shell--dwim :config (my/rhermes-agent-config))

;; 想让它出现在 agent 选择列表里：
(add-to-list 'agent-shell-agent-configs (my/rhermes-agent-config))
```

**用法**：`M-x agent-shell--dwim`（会提示选 agent），或直接按上面注释里的形式带 `:config` 调用。

**要点**：

- `agent-shell-hermes.el` 是同类 ACP agent 的现成范例，结构照抄最省事。
- Elisp 字符串里反斜杠要转义，**用正斜杠**最稳。
- 权限弹窗走 Emacs 的 `y-or-n-p` 风格确认（由 agent-shell 呈现）。

---

### 5.5 VS Code —— ACP Client 扩展

VS Code 本体不内置 ACP，用 **ACP Client** 扩展（`formulahendry.acp-client`）接入。需要本机有 **Node.js 18+**。

**配置**（`settings.json`，用户级或工作区级都行）：

```jsonc
{
  "acp.agents": {
    "RHermes": {
      "command": "E:\\ai\\new\\rhermes.exe",
      "args": ["acp"],
      "env": {}
    }
  },
  "acp.autoApprovePermissions": "ask",
  "acp.defaultWorkingDirectory": "${workspaceFolder}",
  "acp.logTraffic": false
}
```

**入口操作**：

1. 活动栏出现 **ACP** 图标 → 打开面板
2. 点 `+` 添加 agent（等价于上面 `acp.agents`），或直接用配置
3. 选中 RHermes → Connect → 开始对话

**要点**：

- `acp.autoApprovePermissions` 设为 `allowAll` 会**跳过所有权限弹窗**，只在完全可信的沙箱项目里用；默认保持 `ask`。
- `acp.logTraffic` 打开后会打印完整 JSON-RPC 帧，排查协议问题时很有用（注意别把含 key 的日志外传）。
- 配置键名以扩展 README 为准——扩展迭代较快，字段名可能微调。

---

### 5.6 codeg 与其他

- **codeg**：只支持 npx / uvx / binary 三种分发方式，无法直接填本地命令。仓库已提供 `integrations/codeg/` 的 uvx 转发器，步骤见 `integrations/codeg/README.md`。
- **Zed / JetBrains 之外的编辑器**：只要它按 ACP 规范拉起子进程，把命令指向 `rhermes.exe`、参数给 `acp` 即可，无需 RHermes 侧适配。

---

## 6. 验收清单

装好之后按这个顺序过一遍，出问题能立刻定位到是哪一层：

| # | 检查项 | 期望 | 失败时看 |
|:--:|------|------|------|
| 1 | Agent 出现在 IDE 列表 | 能选中并发起握手 | `rhermes.log` 是否有 `ACP 会话已创建` |
| 2 | 发一句话 | 回复**流式**上屏 | 日志有无 provider 报错 / key 缺失 |
| 3 | 工具调用可见 | 出现工具名与状态（进行中→完成） | 客户端是否支持 `tool_call` 渲染 |
| 4 | 读文件 | 直接返回内容，**不弹权限** | — |
| 5 | 改文件 | 弹权限 → 允许后**看到 diff** → Accept 落盘 | `ACP 客户端能力: fs_write=` 是否为 true |
| 6 | 跑命令 | 弹权限 → 允许后在 IDE 终端执行 | `terminal=` 是否为 true；否则看内置回退输出 |
| 7 | 拒绝一次权限 | 模型收到拒绝并改道，不报错 | — |
| 8 | 中断按钮 | 回合被取消，`stopReason=cancelled`，界面不报错 | 是否 v0.8.6+（v0.8.5 有 cancel 失效缺陷） |
| 9 | 重开 IDE 后 load 历史 | 历史回放且能接着聊 | SQLite / `home/session.json` 是否存在 |
| 10 | modes 下拉 | 出现 provider 列表，切换生效 | `config.toml` 的 `[providers.*]` 是否配了多个 |
| 11 | `/compress` | 长会话压缩成功，`/bcp` 能看账本 | `[context].window_tokens` 配置 |
| 12 | MCP 工具 | 工具名 `mcp__<server>__*` 出现在调用里 | Server 是否 stdio；http/sse 会被跳过 |

前 8 项是主干，全过就可以日常用了。

---

## 7. 故障排查

| 现象 | 多半是 | 处理 |
|------|------|------|
| IDE 里看不到 agent | 配置 JSON 语法错 / 文件位置不对 | 用 `jsonc` 校验；确认 Zed 是 `settings.json`、JetBrains 是 `~/.jetbrains/acp.json` |
| 连上但一发消息就报错 | 没配 key | `rhermes config check`；确认 `.env` 在 **exe 同目录** |
| 回复不流式、一次性刷出 | 客户端不支持 chunk 渲染或网络抖动后被缓冲 | 看 `rhermes.log` 有无重试记录 |
| 改文件只弹权限、无 diff | 客户端没声明 `fs.writeTextFile` | 看 `ACP 客户端能力` 行；Neovim 需在 `clientCapabilities` 里显式开 |
| 命令在对话里跑而不是 IDE 终端 | 客户端没声明 `terminal` | 同上，属预期回退 |
| 权限框一直不出现、最后超时 | 客户端未实现 permission 处理 | 换客户端或升级 IDE 版本 |
| 同一个工具每次都弹权限 | 上次选的是「允许一次」；记忆按工具名、仅限本会话 | 本会话内选「本次会话始终允许」；重开会话会重新问，属协议设计 |
| 中断没反应 / 报超时 | v0.8.5 的 dispatch 串行缺陷 | 升级到 **v0.8.6+** |
| 长会话变慢或报超窗 | Context 膨胀 | `/compress`；调 `[context].window_tokens` |
| 网络请求全失败（`error sending request`） | 代理配置指向失效端口 | v0.8.6 已支持代理失败自动直连；或把 `[proxy.rules] web_fetch` 设为 `false` |
| JetBrains 里选不到 | WSL 项目 / 插件版本旧 | 用本机路径项目；升级 AI Assistant |
| 中文路径下异常 | 部分客户端未按 UTF-8 处理路径 | 尽量把 exe 放在纯 ASCII 路径（如 `E:\ai\new\`） |

排查顺序建议：**`rhermes.log` 的客户端能力行 → IDE 自己的 ACP 日志 → 手动管道冒烟（§3.4）**。三层从内往外，能最快分清是 Agent、协议还是 IDE 的问题。

---

## 8. 已知限制

- **无 ACP 鉴权**：未实现 `authenticate`，凭证只在启动时从 `.env` 读，运行中无法通过 IDE 补 key。
- **MCP 仅 stdio**：`http` / `sse` 传输的 `mcpServers` 会被告警跳过，需要时在 `config.toml` 里配进程级 MCP。
- **折叠事件依赖客户端能力**：客户端不声明 `session.compaction` 时，折叠照常发生但界面上看不到提示。
- **只用一个工作目录**：`session/new` 的 `cwd` 是唯一工作区，`additionalDirectories` 尚未纳入工具边界。
- **权限记忆不持久**：`always allow` 只活在会话内存里，重启即失效。
- **多会话并发是隔离的，但共享进程**：同一进程内多个会话互不串扰（工作区与 Context 均为会话作用域），但共享 provider 池与熔断状态。
- **代理链路**：`run_command` 下的代理行为尚未做全链路实机验证，遇到子进程网络异常时优先怀疑代理配置。

---

## 附：相关文档

- 设计决策与 TCK 证据：[`decisions/D26-acp-agent.md`](decisions/D26-acp-agent.md) · [`evidence/D26-tck/`](evidence/D26-tck/)
- codeg 接入：[`../integrations/codeg/README.md`](../integrations/codeg/README.md)
- 可移动部署与路径锚定：[`decisions/D22-portable-exe-anchoring.md`](decisions/D22-portable-exe-anchoring.md)
- 网络代理：[`proxy.md`](proxy.md)
- 模块说明（MCP 热刷新 / resources）：[`modules/mcp.md`](modules/mcp.md)
