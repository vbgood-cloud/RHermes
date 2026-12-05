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

结论：本轮未发现协议实现违规；失败面与上一轮一致且全部归因为 LLM 网关时延。
稳定端点复测仍是发版后的待办。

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

## 环境备注

- 本轮 GUI 自动化期间桌面会话中断，Zed 清单 3–7/9 未能闭环；建议在稳定网关 + 正常桌面会话下按
  `docs/decisions/D26-acp-agent.md` §7 重跑。
- `Zed 1.29.3` 的 `agent_servers` 自定义项已确认可用；`goose` 菜单项误触会触发扩展安装（未使用）。
