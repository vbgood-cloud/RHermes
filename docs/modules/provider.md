# Provider 层（`src/provider/`）

> 4 个文件 · 1,652 行。把「调 AI」抽象为 `Transport` trait，再叠加**粘性调度 + 熔断 + 加权轮询**的 `ProviderPool`。
> 代码：`provider/mod.rs` · `provider/transport.rs`（`Transport` + `DeepSeekTransport`）·
> `provider/pool.rs`（`ProviderPool` + `CircuitBreaker`）· `provider/factory.rs`（`create_transport` / `create_main_transport`）
> 相关：`api/mod.rs`（请求/响应/事件类型）· 代理见 `docs/proxy.md`

## `Transport` trait

```rust
#[async_trait]
pub trait Transport: Send + Sync {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, ApiError>;
    async fn chat_stream(&self, request: ChatRequest, tx: UnboundedSender<ApiEvent>) -> Result<(), ApiError>;
    async fn get_balance(&self) -> Result<f64, ApiError>;
    fn model_name(&self) -> String;
    fn set_model(&self, _model: &str) {}   // 默认空实现（向后兼容）
}
```

**唯一实现是 `DeepSeekTransport`**——名字带 DeepSeek，实际是**通用 OpenAI 兼容 HTTP 客户端**（`[provider].api_type = "openai"`），
所以 OpenAI / GLM / SiliconFlow / Moonshot / Ollama / OMNIRoute 全走它，靠 `base_url` 区分。

`DeepSeekTransport` 内含 `model_override: RwLock<Option<String>>` —— `set_model()` 热切换，`None` 时回落到 `config.api.model`。
HTTP 客户端由 `create_proxied_client(&config.proxy, "llm", timeout)` 创建（即 `[proxy].rules.llm` 控制）。

## `ProviderPool`（`Transport` 的另一个实现）

持有 `Vec<ProviderEntry>`，每个条目 = `transport + CircuitBreaker + weight`。

### 选择策略：**粘性优先 + 加权轮询（smooth WRR）+ 熔断降级**

```
next_healthy():
  ① 粘性：上次成功的节点仍健康且 weight > 0 → 直接复用（不消耗 WRR 状态，保证 Agent Loop 工具轮不中途换模型）
  ② 否则用 nginx 平滑加权轮询算法在健康 provider 中选一个（weight 越大，分到的请求越多；选中即成为新的粘性节点）
  ③ weight = 0 的 provider 被排除在轮询之外
  ④ 全部不健康（熔断中）→ None
```

> `ProviderEntry.weight` 是**生效的配置**：`factory.rs` 从 `[providers.<name>].weight` 读取——
> 主 provider 缺省（或 0）回落 `10`，fallback 缺省 `1`，可在 `config.toml` 按 provider 显式配置。

### 熔断器（`CircuitBreaker`）

| 状态 | 语义 |
|------|------|
| `Closed` | 正常，请求直达 |
| `Open` | 快速失败；`now - last_failure ≥ cooldown_secs` 时**原子转** `HalfOpen` |
| `HalfOpen` | 允许试探（`allow_request()` 返回 true） |

- `record_failure()`：`failure_count += 1`；`≥ threshold` → `Open` 并返回 `true`
- `record_success()`：立刻回 `Closed` 且 `failure_count = 0`
- 阈值/冷却来自 `[provider_pool]`：`circuit_breaker_threshold`（默认 3）/ `circuit_breaker_cooldown_secs`（默认 30）

### 重试与退避（`chat()` 与 `chat_stream()` 同语义）

- `max_retries()` 当前**硬编码返回 3**（注释标注「可配置化」）
- 退避：第 `attempt` 次前 sleep `500ms × 2^(attempt-1)`（即 500ms / 1s / 2s）
- **非可重试错误（`!e.is_retryable()`，如 400/401/403）立即返回，不消耗重试**；408/429 可重试
- 每次失败都会 `entry.breaker.record_failure()` —— 重试会**换 provider**（因为 `next_healthy()` 每轮重算）

> ✅ `chat_stream()` 与 `execute_chat()` 共用同一套重试循环（`pool.rs:373-399`；此前流式路径单发单选，Agent Loop 工具轮中途换模型导致上下文断裂）。
> 流式路径会用选中 provider 的 `model_name()` **覆盖 `request.model`**（跨 provider 模型名不同）。

## 工厂（`create_transport`）

Provider 名解析优先级：

1. **显式 `explicit_provider`**（来自 `agent.default_provider`）
2. **model 前缀推断**（`infer_provider_from_model`：`gpt-*`→openai、`deepseek*`→deepseek、`glm*`→zhipu、`qwen*`→qwen、`kimi/moonshot`→kimi、`gemini-*`→gemini、`claude-*`→anthropic、`llama/mistral/qwen2/qwen3`→ollama）
3. **第一个有 API Key 的 provider**（`fallback_provider_name`，优先级 deepseek → openai → siliconflow → zhipu → moonshot → kimi → newapi → ollama → lmstudio；本地服务免 key）
4. 兜底 `"deepseek"`

**多 Provider 组装（P2a）**：主 provider + 遍历 `config.providers` 中**有显式 `base_url`** 的其他 provider
（跳过没写 `base_url` 的，视为 Default 占位）；只有 1 个 → `ProviderPool::single`，否则 `with_providers`。

`create_main_transport(config, ..)` = 用 `config.api.model` + `agent.default_provider` 调 `create_transport`。

### 默认 base_url 映射

| provider | base_url |
|----------|----------|
| omniroute | `http://localhost:20128/v1`（自建服务，实际以配置 `base_url` 为准） |
| openai / openrouter | `https://api.openai.com/v1` |
| deepseek | `https://api.deepseek.com` |
| siliconflow | `https://api.siliconflow.cn/v1` |
| zhipu | `https://open.bigmodel.cn/api/paas/v4` |
| moonshot / kimi | `https://api.moonshot.cn/v1` |
| ollama | `http://localhost:11434/v1` |
| groq | `https://api.groq.com/openai/v1` |
| newapi | `http://localhost:3000/v1` |
| lmstudio | `http://localhost:1234/v1` |
| 其他 | `https://api.openai.com/v1` |

## 事件模型（与 `api/mod.rs` 的契约）

`chat_stream` 通过 `UnboundedSender<ApiEvent>` 发：`Usage` / `StreamChunk` / `ToolCalls`；
DSML 检测：正文里一旦出现 `DSML` 标记，**停止发文本**并累积到 `dsml_buffer`，流末用 `parse_dsml_tool_calls` 解析成 `tool_calls`。

**事件分发现状**：`choice.delta.reasoning_content` 非空时分发 `ApiEvent::Thinking`（`transport.rs:248-256`，SessionRouter `session.rs:511` 与 TUI `tui/mod.rs:962` 均消费）；
`x-omniroute-*` 响应尾注解析进 `provider_meta`（`transport.rs:207-213`）后，流结束前、`Done` 之前只要任一字段存在就发送 `ApiEvent::ProviderMeta`（`transport.rs:330-339`）。
`Usage.cached_tokens` / `reasoning_tokens` 字段已解析；TUI 经 `stats.update_from_usage()` 消费 `Usage` 事件（`tui/mod.rs:960`）。

## 已知边界

- **`max_retries()` 硬编码 3**，不受配置影响。
- **`ProviderMeta` 仅 TUI 直连通道消费**：TUI 有渲染分支（`tui/mod.rs:967`）；SessionRouter 路径 `agent/session.rs:542` 直接丢弃，`EventSink` 也无 `on_provider_meta`，渠道侧看不到路由元数据。
- **`api/mod.rs::DeepSeekClient` 是另一套旧客户端**（未被 `provider/` 使用），属历史遗留。
