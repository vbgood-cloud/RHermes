# D26 ACP TCK 与 Zed 实测记录（2026-12-05）

## 被测产物

- 二进制：`E:\ai\new\rhermes.exe`（`rhermes 0.8.5`，SHA256 `BE1A77985C6E151485C822DC0B8DE1A05456B73F8F0EAD8B00DC18C431384ED1`）
- TCK：`acp-tck 0.5.0`（协议 v1，uv 缓存离线运行，Python 3.14）
- 命令：

  ```
  python -m tck --agent-cwd E:\lab\RHermes --timeout 120 --test-timeout 300 \
    --report-json docs/evidence/D26-tck/report.json -- E:\ai\new\rhermes.exe acp
  ```

- 原始证据：`tck.log.txt`（控制台全量）、`report.json`（逐需求状态）

## TCK 结果

- 测试级：**64 passed / 25 failed / 61 skipped**，用时 32m24s（上一轮 56/35/59）。
- 需求级：59 PASS / 25 FAIL / 50 SKIPPED（共 134 项）。
- **25 个失败测试全部是 `AgentTimeout`，0 个断言失败、0 个协议错误。**
  本地 magpie 网关抖动（日志反复出现 `error decoding response body`，单次重试约 60s），
  超过 120s 回合预算后 TCK 记超时；取消类测试在首 token 迟到后只剩毫秒级余量，同样记超时。

失败清单（全部为超时）：

| 需求 | Tier | 场景 |
|---|---|---|
| ACP-CANCEL-001/002 | MANDATORY | 取消后 stopReason=cancelled / 响应后无迟到 update |
| ACP-CLIENTCAP-002 | MANDATORY | 未声明 terminal 能力时不得调用 terminal/* |
| ACP-CURSOR-001/002 | MANDATORY | cursor/anchor 稳定性 |
| ACP-CURSOR-004 | ADVISORY | cursor 跨 load 稳定 |
| ACP-PERM-001/002 | ADVISORY | reject_once 生效 / 未识别选项不算批准 |
| ACP-PROMPT-003 | MANDATORY | prompt 回合行为 |
| ACP-SUBAGENT-001..009/015 | CAPABILITY（inferred） | 子会话公告/内容约束 |
| ACP-SUBAGENT-011..014/018/020 | ADVISORY | 子会话消息/选项约束 |

结论：全量轮次的失败面与上一轮一致且全部归因为 LLM 网关时延；但随后的定向复跑
暴露了一个被超时掩盖的真实缺陷（见下节）。

## 定向复跑与根因修复（第 6 轮补测）

全量跑完后对 cancel / 权限类用例做了定向复跑（`--timeout 300 --test-timeout 420`），
`report-retry.json` 记录 5 failed / 3 passed：

- **ACP-CANCEL-001 真实断言失败**：`session/cancel` 后 `stopReason` 返回 `end_turn`
  而非 `cancelled`。
- ACP-CLIENTCAP-002、ACP-PERM-001、ACP-PERM-002、ACP-PROMPT-003：仍为 `AgentTimeout`。

**根因**：SDK 的 dispatch loop 逐条串行派发入站消息（`agent-client-protocol`
`concepts/ordering`：handler 完成前不处理下一条）。原 `session/prompt` 处理器在
dispatch 内 `await` 整轮 Agent Loop，导致：

1. `session/cancel` 通知要等回合结束才被处理 → 取消永远晚到，回 `end_turn`；
2. `PermissionGate::check` 的 `session/request_permission` 客户端应答同样无法入队 →
   写文件/执行命令探针自锁到 300s 超时。

**修复**（`src/acp/mod.rs`）：prompt 处理器只做会话查找与 worker 装配，回合等待
（worker / shutdown / incoming_closed 的 select）移入 `cx.spawn` 后台任务，响应由
该任务经 `Responder` 回出；`TurnEnd` 归一为 `Completed/Aborted/Shutdown`，
`prompt_stop_reason()` 统一判定（取消/关闭/worker 异常 → `cancelled`）。新增 4 项单测。

**修复后定向复测**（部署产物 SHA256 `94A6AB194DC270BB1870889D472843C344B8FE789A78ED633DCE09BADE21FA03`）：

| 用例 | 结果 |
|---|---|
| ACP-CANCEL-001 / ACP-CANCEL-002 | PASS |
| ACP-CLIENTCAP-001 / 002 / 003 | PASS |
| ACP-PERM-001 / ACP-PERM-002 | PASS |

证据：`report-fix-cancel.json` / `tck-fix-cancel.log.txt`、
`report-fix-perm.json` / `tck-fix-perm.log.txt`。

## 全量复测（修复后，第 6 轮终版）

同一部署产物（SHA256 `94A6AB194DC270BB1870889D472843C344B8FE789A78ED633DCE09BADE21FA03`）全量重跑：

- 测试级：**72 passed / 0 failed / 78 skipped**，用时 10m08s（修复前 64 passed / 25 failed / 61 skipped）。
- 需求级：**67 PASS / 0 FAIL / 67 SKIPPED**，`verdict: conformant`。
- 67 项 SKIPPED 全部为「未声明能力」的合法跳过（session close/list/resume/systemPrompt/options、
  auth.logout、subagent 相关等），无超时、无断言失败。

证据：`report-fix-full.json`、`tck-fix-full.log.txt`。

## Zed 实测（Zed 1.29.3）

接入方式：`settings.json` 的 `agent_servers` 增加自定义项（已备份原文件为 `settings.json.bak-20261205`）：

```jsonc
"agent_servers": {
  "RHermes": {
    "type": "custom",
    "command": "E:\\ai\\new\\rhermes.exe",
    "args": ["acp"],
    "env": {}
  }
}
```

结果：

| # | 清单项 | 结果 | 证据 |
|---|---|---|---|
| 1 | Agent 面板出现 RHermes，初始化无错 | 通过 | 日志 `ACP 客户端能力: fs_read=true fs_write=true terminal=true compaction=true`；客户端下发的 context7 MCP（stdio）接入 2 个工具 |
| 2 | 发消息流式上屏 | 通过 | `zed-02-streaming.jpg`：回复「我是RHermes，一个运行在终端里的 AI 编程助手。」 |
| 8 | modes 下拉出现 provider | 通过（单 provider） | `zed-01-thread-ready.jpg` 底部显示 `magpie` |
| 3 | 改文件弹 diff → Apply | 阻塞 | 模型已 `read_file` 并准备写入，网关连续 `error decoding response body` 重试，回合未完成 |
| 4 | 跑命令权限弹窗 | 未执行 | 同上，回合未推进到 `run_command` |
| 5 | 拒绝一次权限 | 未执行 | 同上 |
| 6 | 中断按钮 → cancelled | 未完成 | 点击停止时桌面会话断开（分辨率变为 1920x1080、截屏句柄无效），未观测到 `session/cancel` 日志 |
| 7 | 重启后 load 回放 | 未执行 | — |
| 9 | compaction_update 可见 | 未执行 | 需要长会话触发折叠 |

截图：`zed-01-thread-ready.jpg`、`zed-02-streaming.jpg`、`zed-03-toolcall.jpg`。

> 注：清单 3/4/5/6 除网关抖动外还受上述 dispatch 阻塞缺陷影响（写文件权限应答与
> `session/cancel` 通知无法及时入队）；该缺陷已在第 6 轮补测后修复并定向转绿，
> Zed 端仍需在正常桌面会话下复跑确认。

## 环境备注

- 本轮 GUI 自动化期间桌面会话中断，Zed 清单 3–7/9 未能闭环；建议在稳定网关 + 正常桌面会话下按
  `docs/decisions/D26-acp-agent.md` §7 重跑。
- `Zed 1.29.3` 的 `agent_servers` 自定义项已确认可用；`goose` 菜单项误触会触发扩展安装（未使用）。
