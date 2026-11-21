# RHermes Codegraph

> 版本: v0.8.2 · 生成日期: 2026-11-21

> 自动生成：`python3 docs/codegraph_gen.py`（或让 Agent 重新生成）—— **请勿手工编辑本文件**

## 总览

| 指标 | 值 |
|------|-----|
| 源文件 | 83 |
| 总行数 | 38,732 |
| pub fn | 449 |
| 单元测试 | 323 |
| 核心 trait | Channel · EventSink · MemoryProvider · Plugin · SearchEngine · Tool · Transport · WeComStreamApi |

> 「单元测试」= `src/` 内 `#[test]` / `#[tokio::test]` 属性的**静态计数**，
> 不含由宏批量生成的用例、`#[ignore]` 用例与 `tests/` 下的集成测试；
> 因此会小于 `cargo test` 实际执行数（以 `cargo test` 输出为准）。

## 模块依赖图

```mermaid
graph TD
    agent["agent<br/>11f/6k行"]
    api["api<br/>1f/1k行"]
    channel["channel<br/>11f/4k行"]
    core["core<br/>7f/3k行"]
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
    tools["tools<br/>17f/7k行"]
    tui["tui<br/>5f/3k行"]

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
| `tools/` | 17 | 7,922 | 62 | 49 | Tool, SearchEngine | api, core, knowledge, mcp |
| `agent/` | 11 | 6,861 | 99 | 71 | EventSink, MemoryProvider | api, channel, core, knowledge, provider, tools |
| `channel/` | 11 | 4,745 | 49 | 34 | Channel, WeComStreamApi | agent, api, core |
| `tui/` | 5 | 3,790 | 23 | 33 | — | agent, api, channel, core, knowledge, tools |
| `core/` | 7 | 3,435 | 51 | 44 | — | tui |
| `knowledge/` | 5 | 2,809 | 42 | 38 | — | — |
| `mcp/` | 8 | 2,199 | 51 | 11 | — | core, tools |
| `provider/` | 4 | 1,197 | 12 | 7 | Transport | api, core |
| `api/` | 1 | 1,051 | 11 | 8 | — | core, provider |
| `gateway/` | 2 | 917 | 2 | 0 | — | channel, core |
| `init/` | 1 | 869 | 1 | 0 | — | core |
| `lib/` | 1 | 831 | 3 | 0 | — | channel, core, tui |
| `plugin/` | 4 | 777 | 16 | 11 | Plugin | tools |
| `judge/` | 3 | 728 | 17 | 10 | — | core |
| `debug/` | 1 | 360 | 8 | 6 | — | — |
| `scheduler/` | 1 | 237 | 2 | 1 | — | agent, channel, core, provider, tools |
| `main/` | 1 | 4 | 0 | 0 | — | — |

## 核心 trait 索引

- **`Channel`** — `channel/mod.rs`
- **`EventSink`** — `agent/event_sink.rs`
- **`MemoryProvider`** — `agent/memory_manager.rs`
- **`Plugin`** — `plugin/mod.rs`
- **`SearchEngine`** — `tools/search/mod.rs`
- **`Tool`** — `tools/registry.rs`
- **`Transport`** — `provider/transport.rs`
- **`WeComStreamApi`** — `channel/wecom/stream.rs`

## 关键类型（跨模块 pub struct/enum，按模块）

- **tools/**: `ReadFile`, `SearchContent`, `ReadPdf`, `Glob`, `WriteFile`, `RunCommand`, `GetCurrentTime`, `WebSearch`, `WebFetch`, `DelegateTask` (+43)
- **agent/**: `UmbrellaAction`, `SkillStatus`, `Curator`, `CuratorReport`, `TuiSink`, `ChannelSink`, `ValidationError`, `ValidationResult`, `ResponseValidator`, `NudgeBuilder` (+26)
- **channel/**: `ChannelManager`, `ChannelStatus`, `ChannelState`, `QqApi`, `QqError`, `GroupMessage`, `GroupAuthor`, `C2cMessage`, `C2cAuthor`, `QqChannel` (+17)
- **tui/**: `TuiChannel`, `AppCommand`, `Role`, `Message`, `Stats`, `App`, `Fingerprint`, `RenderedMessage`, `RenderCache`
- **core/**: `Config`, `ProxyMode`, `ProxyConfig`, `JevConfig`, `ChannelsConfig`, `WeComConfig`, `WeComMode`, `WeChatConfig`, `TelegramConfig`, `QqConfig` (+23)
- **knowledge/**: `NodeIn`, `EdgeIn`, `NodeRow`, `EdgeRow`, `GraphSnapshot`, `NextNode`, `KbStats`, `KbExport`, `TopicOut`, `GraphOut` (+7)
- **mcp/**: `McpLogLevel`, `McpToolInfo`, `McpResourceInfo`, `McpAdapter`, `McpAdapterManager`, `McpSseTransport`, `McpDirectTransport`, `McpTransportWrapper`, `McpRemoteTool`, `McpError` (+1)
- **provider/**: `ProviderPool`, `DeepSeekTransport`
- **api/**: `ChatRequest`, `ToolDef`, `ToolFunction`, `ChatResponse`, `Choice`, `ResponseMessage`, `ResponseToolCall`, `ResponseToolFunction`, `Usage`, `StreamEvent` (+7)
- **lib/**: `Cli`, `CommonCommands`
- **plugin/**: `ExtismPlugin`, `PluginRouter`, `SkillMdPlugin`, `PluginDescriptor`, `PluginSource`, `PluginOutput`, `PluginError`, `PluginEntry`, `RegistryToml`, `WasmSandboxConfig`
- **judge/**: `JudgeError`, `JudgeClient`, `Judge`, `Question`, `JudgeRequest`, `TypedAnswer`, `JudgeUsage`, `JudgeResponse`
- **debug/**: `DebugEntry`, `SessionDebug`, `DebugStats`, `DebugError`
- **scheduler/**: `SchedulerShared`, `Scheduler`

## 大文件 Top 15

| 文件 | 行数 | pub fn | 测试 |
|------|-----:|-------:|-----:|
| `tools/builtin.rs` | 3,607 | 22 | 21 |
| `tui/mod.rs` | 2,707 | 14 | 9 |
| `core/config.rs` | 2,139 | 8 | 12 |
| `knowledge/store.rs` | 1,787 | 28 | 19 |
| `channel/wecom/stream.rs` | 1,373 | 9 | 14 |
| `agent/memory.rs` | 1,199 | 23 | 15 |
| `agent/session.rs` | 1,108 | 8 | 6 |
| `channel/wechat/mod.rs` | 1,098 | 3 | 8 |
| `api/mod.rs` | 1,051 | 11 | 8 |
| `agent/router.rs` | 1,041 | 6 | 0 |
| `agent/skill.rs` | 983 | 29 | 11 |
| `init.rs` | 869 | 1 | 0 |
| `lib.rs` | 831 | 3 | 0 |
| `agent/repair.rs` | 787 | 7 | 17 |
| `core/context.rs` | 710 | 19 | 21 |
