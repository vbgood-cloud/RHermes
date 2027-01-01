# RHermes Codegraph

> 版本: v0.8.7 · 生成日期: 2027-01-01

> 自动生成：`python3 docs/codegraph_gen.py`（或让 Agent 重新生成）—— **请勿手工编辑本文件**

## 总览

| 指标 | 值 |
|------|-----|
| 源文件 | 123 |
| 总行数 | 68,958 |
| pub fn | 674 |
| 单元测试 | 891 |
| 核心 trait | Approver · Channel · EventSink · McpResourceSource · Plugin · SearchEngine · Tool · Transport · WeComStreamApi |

> 「单元测试」= `src/` 内 `#[test]` / `#[tokio::test]` 属性的**静态计数**，
> 不含由宏批量生成的用例、`#[ignore]` 用例与 `tests/` 下的集成测试；
> 因此会小于 `cargo test` 实际执行数（以 `cargo test` 输出为准）。

## 模块依赖图

```mermaid
graph TD
    acp["acp<br/>4f/1k行"]
    agent["agent<br/>10f/10k行"]
    api["api<br/>1f/1k行"]
    channel["channel<br/>12f/4k行"]
    core["core<br/>12f/7k行"]
    debug["debug<br/>1f/0k行"]
    gateway["gateway<br/>3f/1k行"]
    init["init<br/>1f/0k行"]
    install_ops["install_ops<br/>1f/0k行"]
    judge["judge<br/>3f/0k行"]
    knowledge["knowledge<br/>5f/2k行"]
    lib["lib<br/>1f/1k行"]
    main["main<br/>1f/0k行"]
    mcp["mcp<br/>9f/3k行"]
    plugin["plugin<br/>4f/0k行"]
    provider["provider<br/>4f/1k行"]
    scheduler["scheduler<br/>1f/0k行"]
    tools["tools<br/>34f/18k行"]
    tui["tui<br/>16f/9k行"]

    acp --> agent
    acp --> api
    acp --> core
    acp --> mcp
    acp --> tools
    agent --> api
    agent --> channel
    agent --> core
    agent --> knowledge
    agent --> provider
    agent --> tools
    api --> core
    api --> provider
    channel --> agent
    channel --> api
    channel --> core
    core --> tui
    gateway --> channel
    gateway --> core
    init --> core
    judge --> core
    lib --> channel
    lib --> core
    lib --> tui
    mcp --> core
    mcp --> tools
    plugin --> tools
    provider --> api
    provider --> core
    scheduler --> agent
    scheduler --> channel
    scheduler --> core
    scheduler --> provider
    scheduler --> tools
    tools --> api
    tools --> core
    tools --> knowledge
    tools --> mcp
    tools --> tui
    tui --> agent
    tui --> api
    tui --> channel
    tui --> core
    tui --> knowledge
    tui --> tools
```

## 模块清单

| 模块 | 文件 | 行数 | pub fn | 测试 | traits | 依赖 |
|------|-----:|-----:|-------:|-----:|--------|------|
| `tools/` | 34 | 18,591 | 108 | 250 | Approver, Tool, SearchEngine | api, core, knowledge, mcp, tui |
| `agent/` | 10 | 10,673 | 118 | 137 | EventSink | api, channel, core, knowledge, provider, tools |
| `tui/` | 16 | 9,918 | 82 | 180 | — | agent, api, channel, core, knowledge, tools |
| `core/` | 12 | 7,496 | 108 | 120 | — | tui |
| `channel/` | 12 | 4,862 | 51 | 37 | Channel, WeComStreamApi | agent, api, core |
| `mcp/` | 9 | 3,489 | 65 | 34 | McpResourceSource | core, tools |
| `knowledge/` | 5 | 2,806 | 42 | 38 | — | — |
| `provider/` | 4 | 1,800 | 15 | 22 | Transport | api, core |
| `acp/` | 4 | 1,795 | 11 | 8 | — | agent, api, core, mcp, tools |
| `gateway/` | 3 | 1,550 | 7 | 10 | — | channel, core |
| `api/` | 1 | 1,207 | 12 | 11 | — | core, provider |
| `lib/` | 1 | 1,182 | 3 | 5 | — | channel, core, tui |
| `init/` | 1 | 930 | 1 | 1 | — | core |
| `plugin/` | 4 | 766 | 16 | 11 | Plugin | tools |
| `judge/` | 3 | 724 | 17 | 10 | — | core |
| `install_ops/` | 1 | 575 | 8 | 10 | — | — |
| `debug/` | 1 | 351 | 8 | 6 | — | — |
| `scheduler/` | 1 | 239 | 2 | 1 | — | agent, channel, core, provider, tools |
| `main/` | 1 | 4 | 0 | 0 | — | — |

## 核心 trait 索引

- **`Approver`** — `tools/approval.rs`
- **`Channel`** — `channel/mod.rs`
- **`EventSink`** — `agent/event_sink.rs`
- **`McpResourceSource`** — `mcp/adapter.rs`
- **`Plugin`** — `plugin/mod.rs`
- **`SearchEngine`** — `tools/search/mod.rs`
- **`Tool`** — `tools/registry.rs`
- **`Transport`** — `provider/transport.rs`
- **`WeComStreamApi`** — `channel/wecom/stream.rs`

## 关键类型（跨模块 pub struct/enum，按模块）

- **tools/**: `RiskTier`, `Decision`, `ApprovalDecision`, `ApprovalRequest`, `TuiApprover`, `BcpCompress`, `BcpDecompress`, `BcpSearchContext`, `BcpStatus`, `DelegateTask` (+62)
- **agent/**: `UmbrellaAction`, `SkillStatus`, `Curator`, `CuratorReport`, `TuiSink`, `ChannelSink`, `ValidationError`, `ValidationResult`, `ResponseValidator`, `NudgeBuilder` (+25)
- **tui/**: `TuiChannel`, `CommandSource`, `CommandEntry`, `LookupResult`, `Composer`, `App`, `InputMode`, `SelectionKind`, `Fingerprint`, `RenderedMessage` (+12)
- **core/**: `Config`, `ProxyMode`, `ProxyConfig`, `JevConfig`, `ChannelsConfig`, `WeComConfig`, `WeComMode`, `WeChatConfig`, `TelegramConfig`, `QqConfig` (+38)
- **channel/**: `ChannelError`, `ChannelManager`, `ChannelStatus`, `ChannelState`, `QqApi`, `QqError`, `GroupMessage`, `GroupAuthor`, `C2cMessage`, `C2cAuthor` (+17)
- **mcp/**: `McpLogLevel`, `McpToolInfo`, `McpResourceInfo`, `McpAdapter`, `McpAdapterManager`, `McpServerState`, `McpSseTransport`, `McpDirectTransport`, `McpTransportWrapper`, `McpRemoteTool` (+4)
- **knowledge/**: `NodeIn`, `EdgeIn`, `NodeRow`, `EdgeRow`, `GraphSnapshot`, `NextNode`, `KbStats`, `KbExport`, `TopicOut`, `GraphOut` (+7)
- **provider/**: `ProviderPool`, `DeepSeekTransport`
- **acp/**: `SessionMcp`, `PermissionGate`, `FsReadProxy`, `FsWriteProxy`, `TermProxy`, `ClientCaps`, `AcpSink`
- **gateway/**: `DispatchOutcome`, `CancelToken`, `LaneHub`
- **api/**: `ChatRequest`, `ToolDef`, `ToolFunction`, `ChatResponse`, `Choice`, `ResponseMessage`, `ResponseToolCall`, `ResponseToolFunction`, `Usage`, `StreamEvent` (+7)
- **lib/**: `LogMode`, `Cli`, `CommonCommands`, `SecretCommand`, `ConfigCommand`, `McpCommand`, `GatewayCommand`, `GatewayChannelCommand`, `DebugCommand`
- **plugin/**: `ExtismPlugin`, `PluginRouter`, `SkillMdPlugin`, `PluginDescriptor`, `PluginSource`, `PluginOutput`, `PluginError`, `PluginEntry`, `RegistryToml`, `WasmSandboxConfig`
- **judge/**: `JudgeError`, `JudgeClient`, `Judge`, `Question`, `JudgeRequest`, `TypedAnswer`, `JudgeUsage`, `JudgeResponse`
- **install_ops/**: `InitAction`
- **debug/**: `DebugEntry`, `SessionDebug`, `DebugStats`, `DebugError`
- **scheduler/**: `SchedulerShared`, `Scheduler`

## 大文件 Top 15

| 文件 | 行数 | pub fn | 测试 |
|------|-----:|-------:|-----:|
| `core/config.rs` | 3,040 | 10 | 29 |
| `agent/session.rs` | 2,881 | 23 | 28 |
| `tools/builtin_tests.rs` | 2,668 | 0 | 91 |
| `core/context.rs` | 2,258 | 29 | 51 |
| `agent/router.rs` | 2,235 | 12 | 22 |
| `knowledge/store.rs` | 1,786 | 28 | 19 |
| `agent/memory.rs` | 1,765 | 29 | 29 |
| `tui/mod_tests.rs` | 1,748 | 0 | 90 |
| `channel/wecom/stream.rs` | 1,367 | 9 | 14 |
| `tui/commands.rs` | 1,266 | 0 | 0 |
| `api/mod.rs` | 1,207 | 12 | 11 |
| `lib.rs` | 1,182 | 3 | 5 |
| `agent/skill.rs` | 1,156 | 30 | 16 |
| `tools/exec.rs` | 1,129 | 4 | 4 |
| `channel/wechat/mod.rs` | 1,109 | 3 | 8 |
