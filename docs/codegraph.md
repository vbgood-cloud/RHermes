# RHermes Codegraph

> 版本: v0.8.7 · 生成日期: 2026-12-12

> 自动生成：`python3 docs/codegraph_gen.py`（或让 Agent 重新生成）—— **请勿手工编辑本文件**

## 总览

| 指标 | 值 |
|------|-----|
| 源文件 | 96 |
| 总行数 | 55,222 |
| pub fn | 587 |
| 单元测试 | 653 |
| 核心 trait | Channel · EventSink · McpResourceSource · MemoryProvider · Plugin · SearchEngine · Tool · Transport · WeComStreamApi |

> 「单元测试」= `src/` 内 `#[test]` / `#[tokio::test]` 属性的**静态计数**，
> 不含由宏批量生成的用例、`#[ignore]` 用例与 `tests/` 下的集成测试；
> 因此会小于 `cargo test` 实际执行数（以 `cargo test` 输出为准）。

## 模块依赖图

```mermaid
graph TD
    acp["acp<br/>4f/1k行"]
    agent["agent<br/>11f/9k行"]
    api["api<br/>1f/1k行"]
    channel["channel<br/>11f/4k行"]
    core["core<br/>10f/6k行"]
    debug["debug<br/>1f/0k行"]
    gateway["gateway<br/>2f/0k行"]
    init["init<br/>1f/0k行"]
    judge["judge<br/>3f/0k行"]
    knowledge["knowledge<br/>5f/2k行"]
    lib["lib<br/>1f/0k行"]
    main["main<br/>1f/0k行"]
    mcp["mcp<br/>8f/2k行"]
    plugin["plugin<br/>4f/0k行"]
    provider["provider<br/>4f/1k行"]
    scheduler["scheduler<br/>1f/0k行"]
    tools["tools<br/>18f/10k行"]
    tui["tui<br/>10f/9k行"]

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
| `tools/` | 18 | 10,684 | 73 | 111 | Tool, SearchEngine | api, core, knowledge, mcp, tui |
| `agent/` | 11 | 9,196 | 111 | 114 | EventSink, MemoryProvider | api, channel, core, knowledge, provider, tools |
| `tui/` | 10 | 9,181 | 82 | 169 | — | agent, api, channel, core, knowledge, tools |
| `core/` | 10 | 6,428 | 85 | 98 | — | tui |
| `channel/` | 11 | 4,742 | 49 | 34 | Channel, WeComStreamApi | agent, api, core |
| `knowledge/` | 5 | 2,806 | 42 | 38 | — | — |
| `mcp/` | 8 | 2,737 | 59 | 22 | McpResourceSource | core, tools |
| `acp/` | 4 | 1,732 | 11 | 7 | — | agent, api, core, mcp, tools |
| `provider/` | 4 | 1,671 | 15 | 18 | Transport | api, core |
| `api/` | 1 | 1,188 | 11 | 11 | — | core, provider |
| `lib/` | 1 | 950 | 3 | 3 | — | channel, core, tui |
| `gateway/` | 2 | 918 | 2 | 0 | — | channel, core |
| `init/` | 1 | 883 | 1 | 0 | — | core |
| `plugin/` | 4 | 777 | 16 | 11 | Plugin | tools |
| `judge/` | 3 | 728 | 17 | 10 | — | core |
| `debug/` | 1 | 360 | 8 | 6 | — | — |
| `scheduler/` | 1 | 237 | 2 | 1 | — | agent, channel, core, provider, tools |
| `main/` | 1 | 4 | 0 | 0 | — | — |

## 核心 trait 索引

- **`Channel`** — `channel/mod.rs`
- **`EventSink`** — `agent/event_sink.rs`
- **`McpResourceSource`** — `mcp/adapter.rs`
- **`MemoryProvider`** — `agent/memory_manager.rs`
- **`Plugin`** — `plugin/mod.rs`
- **`SearchEngine`** — `tools/search/mod.rs`
- **`Tool`** — `tools/registry.rs`
- **`Transport`** — `provider/transport.rs`
- **`WeComStreamApi`** — `channel/wecom/stream.rs`

## 关键类型（跨模块 pub struct/enum，按模块）

- **tools/**: `BcpCompress`, `BcpDecompress`, `BcpSearchContext`, `BcpStatus`, `ReadFile`, `SearchContent`, `ReadPdf`, `Glob`, `WriteFile`, `RunCommand` (+48)
- **agent/**: `UmbrellaAction`, `SkillStatus`, `Curator`, `CuratorReport`, `TuiSink`, `ChannelSink`, `ValidationError`, `ValidationResult`, `ResponseValidator`, `NudgeBuilder` (+27)
- **tui/**: `TuiChannel`, `CommandSource`, `CommandEntry`, `LookupResult`, `Composer`, `AppCommand`, `Role`, `Message`, `Stats`, `App` (+12)
- **core/**: `Config`, `ProxyMode`, `ProxyConfig`, `JevConfig`, `ChannelsConfig`, `WeComConfig`, `WeComMode`, `WeChatConfig`, `TelegramConfig`, `QqConfig` (+35)
- **channel/**: `ChannelManager`, `ChannelStatus`, `ChannelState`, `QqApi`, `QqError`, `GroupMessage`, `GroupAuthor`, `C2cMessage`, `C2cAuthor`, `QqChannel` (+16)
- **knowledge/**: `NodeIn`, `EdgeIn`, `NodeRow`, `EdgeRow`, `GraphSnapshot`, `NextNode`, `KbStats`, `KbExport`, `TopicOut`, `GraphOut` (+7)
- **mcp/**: `McpLogLevel`, `McpToolInfo`, `McpResourceInfo`, `McpAdapter`, `McpAdapterManager`, `McpSseTransport`, `McpDirectTransport`, `McpTransportWrapper`, `McpRemoteTool`, `McpListResourcesTool` (+3)
- **acp/**: `SessionMcp`, `PermissionGate`, `FsReadProxy`, `FsWriteProxy`, `TermProxy`, `ClientCaps`, `AcpSink`
- **provider/**: `ProviderPool`, `DeepSeekTransport`
- **api/**: `ChatRequest`, `ToolDef`, `ToolFunction`, `ChatResponse`, `Choice`, `ResponseMessage`, `ResponseToolCall`, `ResponseToolFunction`, `Usage`, `StreamEvent` (+7)
- **lib/**: `LogMode`, `Cli`, `CommonCommands`, `ConfigCommand`, `McpCommand`, `GatewayCommand`, `GatewayChannelCommand`, `DebugCommand`
- **plugin/**: `ExtismPlugin`, `PluginRouter`, `SkillMdPlugin`, `PluginDescriptor`, `PluginSource`, `PluginOutput`, `PluginError`, `PluginEntry`, `RegistryToml`, `WasmSandboxConfig`
- **judge/**: `JudgeError`, `JudgeClient`, `Judge`, `Question`, `JudgeRequest`, `TypedAnswer`, `JudgeUsage`, `JudgeResponse`
- **debug/**: `DebugEntry`, `SessionDebug`, `DebugStats`, `DebugError`
- **scheduler/**: `SchedulerShared`, `Scheduler`

## 大文件 Top 15

| 文件 | 行数 | pub fn | 测试 |
|------|-----:|-------:|-----:|
| `tui/mod.rs` | 5,150 | 17 | 81 |
| `tools/builtin.rs` | 4,523 | 25 | 40 |
| `core/config.rs` | 2,614 | 9 | 21 |
| `agent/session.rs` | 2,410 | 16 | 23 |
| `core/context.rs` | 2,258 | 29 | 51 |
| `knowledge/store.rs` | 1,786 | 28 | 19 |
| `agent/router.rs` | 1,569 | 8 | 15 |
| `channel/wecom/stream.rs` | 1,373 | 9 | 14 |
| `agent/memory.rs` | 1,272 | 24 | 16 |
| `api/mod.rs` | 1,188 | 11 | 11 |
| `channel/wechat/mod.rs` | 1,099 | 3 | 8 |
| `agent/skill.rs` | 1,066 | 30 | 14 |
| `tui/theme.rs` | 1,045 | 12 | 21 |
| `lib.rs` | 950 | 3 | 3 |
| `init.rs` | 883 | 1 | 0 |
