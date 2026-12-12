# codeg 调用 RHermes（ACP）

codeg 的自定义 Agent 只支持 npx / uvx / binary 三种分发方式，不能直接填本地命令。
本目录是一个极小的 uvx 包 `rhermes-acp`：codeg 用 `uvx --from <本目录> rhermes-acp` 拉起它，
它再把 stdio 原样转发给部署目录里的 `rhermes.exe acp`（D26 ACP Agent 模式）。

## 文件

| 文件 | 作用 |
|------|------|
| `pyproject.toml` | 包定义；构建后端用 uv 自带的 `uv_build`（不联网、不在部署目录写 egg-info） |
| `src/rhermes_acp/__init__.py` | 转发器：`--version` → `rhermes.exe --version`，其余 → `rhermes.exe acp <args>` |

查找 `rhermes.exe` 的顺序：环境变量 `RHermes_BIN` → `E:\ai\new\rhermes.exe`（AGENTS.md 约定的部署目录）→ `PATH`。

## 部署

```bash
# 每次发版后同步（与 rhermes.exe 一起）
cp -r integrations/codeg/* /e/ai/new/acp-shim/

# 自检：应输出 rhermes 版本号
uvx --from E:/ai/new/acp-shim rhermes-acp --version
```

## 在 codeg 里注册（只需一次）

> 本机已于 2026-12-07 直接写入 codeg 数据库完成注册（`%APPDATA%\app.codeg\codeg.db` 的 `custom_agent` + `agent_setting` 各一行，
> `agent_type = custom:rhermes`，已启用；改前备份为同目录 `codeg.db.bak-20261207-2126`），**重启 codeg 后生效**。
> 以下界面步骤留作换机器或重装 codeg 时使用。

Settings → Agents → Add custom agent → Manual，填：

| 字段 | 值 |
|------|----|
| ID | `rhermes`（不能与内置 Agent 同名） |
| Name | `RHermes` |
| Version | `0.8.6` |
| MCP supported | 勾选（RHermes 支持 ACP 会话级 stdio `mcpServers`） |
| Spec | 点 `uvx` 模板后替换为下方 JSON |

```json
{
  "uvx": {
    "package": "E:/ai/new/acp-shim",
    "args": [],
    "cmd": "rhermes-acp"
  }
}
```

保存后打开启用开关，codeg 会执行版本探测（`uvx --from … rhermes-acp --version`），显示已安装即接入成功。
之后在对话里 `@RHermes …`，或由 Agent 调 `delegate_to_agent({ agent_type: "custom:rhermes", task, working_dir })`。

## 已知边界

- 依赖本机 `uv` 在 `PATH` 上（codeg 也有自带 uv 的兜底下载）。
- 路径写死在 spec 与 `DEFAULT_BIN` 里，换部署目录需同步改两处。
- `mcpServers` 仅支持 stdio 形态（http / sse 由 RHermes 侧跳过）。
