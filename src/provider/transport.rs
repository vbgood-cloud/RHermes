//! Transport trait —— 协议适配层抽象
//!
//! 定义 AI API 调用的通用接口，当前实现为 DeepSeek HTTP Transport。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use tokio::sync::mpsc::UnboundedSender;

use crate::api::{
    ApiError, ApiEvent, BalanceResponse, ChatRequest, ChatResponse, StreamChunk, ToolCallData,
};
use crate::core::Config;

// ---------------------------------------------------------------------------
// Transport trait
// ---------------------------------------------------------------------------

/// 协议适配层：将不同 AI API 的底层 HTTP 调用抽象为统一接口
#[async_trait]
pub trait Transport: Send + Sync {
    /// 聊天完成（非流式）
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, ApiError>;

    /// 聊天完成（SSE 流式），通过 tx 发送事件
    async fn chat_stream(
        &self,
        request: ChatRequest,
        tx: UnboundedSender<ApiEvent>,
    ) -> Result<(), ApiError>;

    /// 查询账户余额
    async fn get_balance(&self) -> Result<f64, ApiError>;

    /// 获取当前使用的模型名称
    fn model_name(&self) -> String;

    /// 热切换模型（默认空实现，向后兼容）
    fn set_model(&self, _model: &str) {}

    /// 按名切换 provider（多 provider 池实现；单 transport 返回 false）
    fn set_provider(&self, _name: &str) -> bool {
        false
    }

    /// 可选 provider 名单（多 provider 池实现）
    fn provider_names(&self) -> Vec<String> {
        Vec::new()
    }

    /// 当前生效的 provider 名（池实现粘性语义；单 transport 返回 None）
    fn current_provider(&self) -> Option<String> {
        None
    }
}

// ---------------------------------------------------------------------------
// DeepSeek Transport
// ---------------------------------------------------------------------------

/// DeepSeek API 的 HTTP Transport 实现
pub struct DeepSeekTransport {
    http: reqwest::Client,
    config: Arc<Config>,
    /// 模型热切换 override；为 None 时 fallback 到 config.api.model
    model_override: Arc<std::sync::RwLock<Option<String>>>,
}

impl DeepSeekTransport {
    /// 从配置创建 Transport
    pub fn new(config: &Config) -> Self {
        let timeout = Duration::from_secs(config.request.timeout_secs);
        let http = crate::core::http_client::create_proxied_client(&config.proxy, "llm", timeout);
        Self {
            http,
            config: Arc::new(config.clone()),
            model_override: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// 构建请求头；API Key 含 trim 后仍非法的字符时返回错误而非 panic
    fn build_headers(&self) -> Result<HeaderMap, ApiError> {
        let mut headers = HeaderMap::new();
        // 先 trim：容忍 .env 带入的尾随换行/空白等常见脏数据
        let key = self.config.api_key.trim();
        let auth = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
            ApiError::InvalidApiKey(
                "无法构造 Authorization 请求头，请检查 .env / config（可能混入换行或引号）"
                    .to_string(),
            )
        })?;
        headers.insert(AUTHORIZATION, auth);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(headers)
    }

    fn base_url(&self) -> &str {
        let url = self.config.api.base_url.trim_end_matches('/');
        // 凭证预览按字符截取：API Key 可能混入多字节字符，按字节切片会在非边界处 panic
        let key_preview = {
            let chars: Vec<char> = self.config.api_key.chars().collect();
            if chars.len() > 8 {
                let head: String = chars[..4].iter().collect();
                let tail: String = chars[chars.len() - 4..].iter().collect();
                format!("{head}...{tail}")
            } else {
                "(empty)".to_string()
            }
        };
        tracing::debug!(
            "[transport] base_url={url}, model={}, api_key={}",
            self.config.api.model,
            key_preview
        );
        url
    }
}

#[async_trait]
impl Transport for DeepSeekTransport {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, ApiError> {
        let url = format!("{}/chat/completions", self.base_url());

        let mut req = request;
        req.stream = false;

        let response = self
            .http
            .post(&url)
            .headers(self.build_headers()?)
            .json(&req)
            .send()
            .await
            .map_err(ApiError::Request)?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            let _preview: String = body.chars().take(500).collect();
            return Err(ApiError::HttpStatus(status, _preview));
        }

        response.json().await.map_err(ApiError::Parse)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
        tx: UnboundedSender<ApiEvent>,
    ) -> Result<(), ApiError> {
        let url = format!("{}/chat/completions", self.base_url());

        let mut req = request;
        req.stream = true;

        let response = self
            .http
            .post(&url)
            .headers(self.build_headers()?)
            .json(&req)
            .send()
            .await
            .map_err(ApiError::Request)?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            let _preview: String = body.chars().take(500).collect();
            let _ = tx.send(ApiEvent::Error(format!("HTTP {status}: {_preview}")));
            return Err(ApiError::HttpStatus(status, _preview));
        }

        // 解析 SSE 流
        // 解析 OMNIRoute 在 SSE 流末尾返回的注释行元数据
        // 例如 ": x-omniroute-model=glm-4.7-flash" ": x-omniroute-latency-ms=70"
        let mut provider_meta = crate::api::ProviderMeta::default();

        let mut decoder = SseDecoder::default();
        // DSML 格式检测: 底层模型可能用 DSML 标记返回 tool_calls
        let mut in_dsml = false;
        let mut dsml_buffer = String::new();
        // P0 fix: 累积流式 tool_calls（SSE 中 name 和 arguments 分多块返回）
        let mut acc_tool_calls: std::collections::BTreeMap<i32, (String, String, String)> =
            std::collections::BTreeMap::new();
        let mut stream = response.bytes_stream();
        // 有效数据事件计数与结束标记：用于识别「只发 keepalive 不给数据」的死流
        let mut data_events: usize = 0;
        let mut saw_done = false;
        // SSE chunk 解析失败计数：配合 sse_parse_failure_should_warn 限流，防止日志洪水
        let mut sse_parse_failures: u32 = 0;

        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(|e| ApiError::StreamAborted {
                events: data_events,
                detail: format!("{}；model={}", e, self.model_name()),
            })?;
            decoder.push_bytes(&chunk);

            while let Some(event) = decoder.next_event() {
                for line in event.lines() {
                    // OMNIRoute 注释行（": x-omniroute-xxx=yyy"）— 累积元数据
                    if let Some(rest) = line.strip_prefix(": x-omniroute-") {
                        if let Some((k, v)) = rest.split_once('=') {
                            let v = v.trim();
                            match k {
                                "model" => provider_meta.routed_model = Some(v.to_string()),
                                "provider" => provider_meta.provider = Some(v.to_string()),
                                "latency-ms" => provider_meta.latency_ms = v.parse().ok(),
                                "response-cost" => provider_meta.cost = v.parse().ok(),
                                "cache-hit" => provider_meta.cache_hit = Some(v == "true"),
                                "tokens-in" => provider_meta.tokens_in = v.parse().ok(),
                                "tokens-out" => provider_meta.tokens_out = v.parse().ok(),
                                _ => {}
                            }
                        }
                        continue;
                    }
                    if let Some(data) = line.strip_prefix("data: ") {
                        let data = data.trim();
                        if data == "[DONE]" {
                            saw_done = true;
                            continue;
                        }

                        match serde_json::from_str::<StreamChunk>(data) {
                            Ok(chunk_data) => {
                                data_events += 1;
                                if let Some(ref usage) = chunk_data.usage {
                                    let _ = tx.send(ApiEvent::Usage(usage.clone()));
                                }
                                if let Some(choice) = chunk_data.choices.first() {
                                    let content = choice.delta.content.as_deref().unwrap_or("");
                                    if !content.is_empty() {
                                        // DSML 检测: 底层模型可能以 DSML 格式返回 tool_calls
                                        // 一旦检测到 DSML 标记，停止发送文本，累积到 dsml_buffer
                                        if content.contains("DSML") || in_dsml {
                                            in_dsml = true;
                                            dsml_buffer.push_str(content);
                                            continue;
                                        }
                                        if tx
                                            .send(ApiEvent::StreamChunk(content.to_string()))
                                            .is_err()
                                        {
                                            return Ok(());
                                        }
                                    }
                                    // OMNIRoute / GLM / DeepSeek-R1 的思考流，独立分发
                                    if let Some(ref reasoning) = choice.delta.reasoning_content {
                                        if !reasoning.is_empty()
                                            && tx
                                                .send(ApiEvent::Thinking(reasoning.clone()))
                                                .is_err()
                                        {
                                            return Ok(());
                                        }
                                    }
                                    // P0 fix: 累积 tool_calls delta（不直接发送）
                                    if let Some(ref calls) = choice.delta.tool_calls {
                                        for tc in calls {
                                            let idx = tc.index;
                                            let entry =
                                                acc_tool_calls.entry(idx).or_insert_with(|| {
                                                    (String::new(), String::new(), String::new())
                                                });
                                            if let Some(ref id) = tc.id {
                                                entry.0 = id.clone();
                                            }
                                            if let Some(ref f) = tc.function {
                                                if let Some(ref name) = f.name {
                                                    entry.1 = name.clone();
                                                }
                                                if let Some(ref args) = f.arguments {
                                                    entry.2.push_str(args);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                // 解析失败只记录不中断流，按限流策略 warn 避免
                                // 流式高频场景下日志洪水
                                sse_parse_failures += 1;
                                if sse_parse_failure_should_warn(sse_parse_failures) {
                                    // 截断原始 chunk 内容（≤120 字符）便于排查
                                    let preview: String = data.chars().take(120).collect();
                                    tracing::warn!(
                                        "[SSE] 第 {sse_parse_failures} 条 chunk 解析失败: {e}，原始内容: {preview}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 连接结束但一个数据事件都没有：不再静默 Done，明确报错让用户换模型
        if data_events == 0 && !saw_done {
            return Err(ApiError::StreamAborted {
                events: 0,
                detail: format!(
                    "SSE 连接已结束且未收到任何数据；model={}",
                    self.model_name()
                ),
            });
        }

        // DSML 解析: 如果检测到 DSML 格式的 tool_calls，解析并追加到 acc_tool_calls
        if in_dsml && !dsml_buffer.is_empty() {
            tracing::debug!(
                "[DSML] 检测到底层模型 DSML 格式 tool_calls ({} 字符)",
                dsml_buffer.len()
            );
            if let Some(calls) = parse_dsml_tool_calls(&dsml_buffer) {
                tracing::debug!("[DSML] 解析出 {} 个 tool_calls", calls.len());
                for (i, (name, args)) in calls.into_iter().enumerate() {
                    let idx = 1000 + i as i32; // 避免和已有索引冲突
                    acc_tool_calls.insert(idx, (format!("dsml_{i}"), name, args));
                }
            } else {
                tracing::warn!("[DSML] 解析失败，原样输出");
                let _ = tx.send(ApiEvent::StreamChunk(dsml_buffer));
            }
        }

        // P0 fix: 流结束前发送累积的 tool_calls
        if !acc_tool_calls.is_empty() {
            let tool_data: Vec<ToolCallData> = acc_tool_calls
                .values()
                .map(|(id, name, args)| ToolCallData {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: args.clone(),
                })
                .collect();
            tracing::debug!("流式累积 {} 个 tool_calls", tool_data.len());
            let _ = tx.send(ApiEvent::ToolCalls(tool_data));
        }

        // 流结束前发送 ProviderMeta（如果收集到了任意字段）
        if provider_meta.routed_model.is_some()
            || provider_meta.provider.is_some()
            || provider_meta.latency_ms.is_some()
            || provider_meta.cost.is_some()
            || provider_meta.cache_hit.is_some()
        {
            // 任一尾注字段存在才发送；须在 Done 之前，消费者按事件顺序更新状态栏
            let _ = tx.send(ApiEvent::ProviderMeta(provider_meta));
        }
        let _ = tx.send(ApiEvent::Done);
        Ok(())
    }

    async fn get_balance(&self) -> Result<f64, ApiError> {
        let url = format!("{}/user/balance", self.base_url());
        let resp = self
            .http
            .get(&url)
            .headers(self.build_headers()?)
            .send()
            .await
            .map_err(ApiError::Request)?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            let _preview: String = body.chars().take(500).collect();
            return Err(ApiError::HttpStatus(status, _preview));
        }
        let balance_resp: BalanceResponse = resp.json().await.map_err(ApiError::Parse)?;
        for info in &balance_resp.balance_infos {
            if info.currency == "CNY" {
                if let Ok(b) = info.total_balance.parse::<f64>() {
                    return Ok(b);
                }
            }
        }
        Ok(0.0)
    }

    fn model_name(&self) -> String {
        if let Ok(g) = self.model_override.read() {
            if let Some(m) = g.as_ref() {
                return m.clone();
            }
        }
        self.config.api.model.clone()
    }

    fn set_model(&self, model: &str) {
        if let Ok(mut g) = self.model_override.write() {
            *g = Some(model.to_string());
            tracing::info!("[Transport] 模型热切换: {model}");
        }
    }
}

/// 解析 DSML 格式的 tool_calls
///
/// 底层模型（DeepSeek 系列）可能用 DSML 标记返回工具调用:
/// <｜DSML｜tool_calls>
/// <｜DSML｜invoke name="function_name">
/// <｜DSML｜parameter name="param_name">value</｜DSML｜parameter>
/// </｜DSML｜invoke>
/// </｜DSML｜tool_calls>
///
/// 返回 Vec<(function_name, arguments_json)>
fn parse_dsml_tool_calls(text: &str) -> Option<Vec<(String, String)>> {
    let mut calls = Vec::new();

    // 按 invoke 分割
    let segments: Vec<&str> = text.split("<｜DSML｜invoke").collect();

    for segment in segments.iter().skip(1) {
        // 提取函数名: name="xxx"
        let name_match = segment.find("name=\"").and_then(|pos| {
            let rest = &segment[pos + 6..];
            rest.find("\"").map(|end| rest[..end].to_string())
        });

        let Some(name) = name_match else { continue };

        if name.is_empty() {
            continue;
        }

        // 提取参数
        let mut params = serde_json::Map::new();
        let param_parts: Vec<&str> = segment.split("<｜DSML｜parameter").collect();

        for param_seg in param_parts.iter().skip(1) {
            // 提取参数名
            let param_name = param_seg.find("name=\"").and_then(|pos| {
                let rest = &param_seg[pos + 6..];
                rest.find("\"").map(|end| rest[..end].to_string())
            });

            let Some(param_name) = param_name else {
                continue;
            };

            // 提取参数值（> 和 </｜DSML｜parameter> 之间）
            let value = if let Some(gt) = param_seg.find('>') {
                let after = &param_seg[gt + 1..];
                if let Some(end) = after.find("</｜DSML｜parameter>") {
                    after[..end].to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            // 尝试解析为 JSON 值，否则作为字符串
            let json_value: serde_json::Value =
                serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value));

            params.insert(param_name, json_value);
        }

        let args = serde_json::Value::Object(params).to_string();
        calls.push((name, args));
    }

    if calls.is_empty() { None } else { Some(calls) }
}

/// 增量 UTF-8 + SSE 事件解码器
///
/// 保留跨 TCP chunk 截断的不完整 UTF-8 尾部字节，避免按块 `from_utf8_lossy` 产生乱码；
/// 同时兼容 `\n\n` 与 `\r\n\r\n` 两种 SSE 事件分隔符。
#[derive(Default)]
struct SseDecoder {
    pending_utf8: Vec<u8>,
    buffer: String,
}

impl SseDecoder {
    fn push_bytes(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        if self.pending_utf8.is_empty() {
            self.decode_slice(chunk);
            return;
        }
        self.pending_utf8.extend_from_slice(chunk);
        let pending = std::mem::take(&mut self.pending_utf8);
        self.decode_slice(&pending);
    }

    fn decode_slice(&mut self, mut remaining: &[u8]) {
        while !remaining.is_empty() {
            match std::str::from_utf8(remaining) {
                Ok(valid) => {
                    self.buffer.push_str(valid);
                    break;
                }
                Err(err) => {
                    let (valid_bytes, after_valid) = remaining.split_at(err.valid_up_to());
                    if let Ok(valid) = std::str::from_utf8(valid_bytes) {
                        self.buffer.push_str(valid);
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            self.buffer.push('\u{FFFD}');
                            remaining = &after_valid[invalid_len..];
                        }
                        None => {
                            self.pending_utf8.extend_from_slice(after_valid);
                            break;
                        }
                    }
                }
            }
        }
    }

    fn next_event(&mut self) -> Option<String> {
        let (event_end, delim_len) = find_sse_event_delimiter(&self.buffer)?;
        let event = self.buffer[..event_end].to_string();
        self.buffer.drain(..event_end + delim_len);
        Some(event)
    }
}

/// 查找最早出现的 SSE 事件分隔符（兼容 `\n\n` 与 `\r\n\r\n`）
fn find_sse_event_delimiter(buf: &str) -> Option<(usize, usize)> {
    let lf = buf.find("\n\n").map(|pos| (pos, 2));
    let crlf = buf.find("\r\n\r\n").map(|pos| (pos, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// SSE chunk 解析失败日志的限流策略：前 5 条逐条记录，之后每 100 条汇总记录 1 次
pub(crate) fn sse_parse_failure_should_warn(count: u32) -> bool {
    count <= 5 || count % 100 == 0
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造带指定 API Key 的 Transport（不发起网络请求）
    fn make_transport(api_key: &str) -> DeepSeekTransport {
        let config = Config {
            api_key: api_key.to_string(),
            ..Default::default()
        };
        DeepSeekTransport::new(&config)
    }

    #[test]
    fn test_build_headers_trims_api_key() {
        // .env 尾随换行/空白应被 trim 掉，构造成功
        let t = make_transport("sk-abcd1234efgh\r\n ");
        let headers = t.build_headers().expect("trim 后应构造成功");
        let auth = headers.get(AUTHORIZATION).unwrap();
        assert_eq!(auth.as_bytes(), b"Bearer sk-abcd1234efgh");
    }

    #[test]
    fn test_build_headers_rejects_invalid_api_key() {
        // trim 无法去除的控制字符（BEL）→ 返回错误而非 panic
        let t = make_transport("sk-bad\u{0007}key");
        let err = t.build_headers().expect_err("含控制字符应报错");
        assert!(!err.is_retryable(), "非法 API Key 不应重试");
        assert!(
            err.to_string().contains("非法字符"),
            "错误信息应提示非法字符: {err}"
        );
    }

    #[test]
    fn test_sse_parse_failure_warn_policy() {
        // 前 5 条逐条记录
        for n in 1..=5u32 {
            assert!(sse_parse_failure_should_warn(n), "第 {n} 条应记录");
        }
        // 6..=99 静默
        for n in 6..100u32 {
            assert!(!sse_parse_failure_should_warn(n), "第 {n} 条不应记录");
        }
        // 每 100 条汇总记录 1 条
        assert!(sse_parse_failure_should_warn(100));
        assert!(!sse_parse_failure_should_warn(101));
        assert!(sse_parse_failure_should_warn(200));
    }

    #[test]
    fn test_sse_decoder_preserves_split_chinese_utf8() {
        let payload = r#"data: {"content":"齿面磨损"}"#;
        let raw = format!("{payload}\n\n");
        let bytes = raw.as_bytes();
        for split in 1..bytes.len() {
            let mut decoder = SseDecoder::default();
            decoder.push_bytes(&bytes[..split]);
            decoder.push_bytes(&bytes[split..]);
            let event = decoder.next_event().expect("切分后应完整提取 SSE 事件");
            assert_eq!(event, payload);
            assert!(!event.contains('\u{FFFD}'));
            assert!(decoder.next_event().is_none());
        }
    }

    #[test]
    fn test_sse_decoder_handles_4byte_emoji_byte_by_byte() {
        let raw = "data: 🔧\n\n".as_bytes();
        let mut decoder = SseDecoder::default();
        for &b in raw {
            decoder.push_bytes(&[b]);
        }
        assert_eq!(decoder.next_event().as_deref(), Some("data: 🔧"));
        assert!(decoder.next_event().is_none());
    }

    #[test]
    fn test_sse_decoder_replaces_invalid_utf8_and_keeps_split_tail() {
        let sun = "损".as_bytes();
        let mut chunk1 = b"data: A".to_vec();
        chunk1.push(0xFF);
        chunk1.extend_from_slice(&sun[..2]);

        let mut chunk2 = sun[2..].to_vec();
        chunk2.extend_from_slice(b"\n\n");

        let mut decoder = SseDecoder::default();
        decoder.push_bytes(&chunk1);
        assert!(decoder.next_event().is_none());
        decoder.push_bytes(&chunk2);
        assert_eq!(decoder.next_event().as_deref(), Some("data: A\u{FFFD}损"));
        assert!(decoder.next_event().is_none());
    }

    #[test]
    fn test_sse_decoder_supports_crlf_and_mixed_delimiters() {
        let mut decoder = SseDecoder::default();
        decoder.push_bytes(b": x-omniroute-model=m\r\ndata: {\"a\":1}\r\n\r");
        assert!(decoder.next_event().is_none());

        decoder.push_bytes(b"\ndata: {\"b\":2}\n\ndata: [DONE]\r\n\r\n");
        let first = decoder.next_event().expect("应解析出 CRLF 分隔事件");
        let lines: Vec<&str> = first.lines().collect();
        assert_eq!(lines, vec![": x-omniroute-model=m", r#"data: {"a":1}"#]);
        assert_eq!(decoder.next_event().as_deref(), Some(r#"data: {"b":2}"#));
        assert_eq!(decoder.next_event().as_deref(), Some("data: [DONE]"));
        assert!(decoder.next_event().is_none());
    }
}
