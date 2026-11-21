//! Agent Session — 提取自理型 Agent Loop
//!
//! 将 TUI 的 `init_api` 中内联的 ~600 行 Agent Loop 封装为独立的
//! `AgentSession` 结构体，通过 `EventSink` 输出事件。
//!
//! TUI 模式和 Gateway 模式共用相同的 `handle_message()` 逻辑。

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use crate::agent::MemorySystem;
use crate::agent::SkillEngine;
use crate::agent::event_sink::EventSink;
use crate::api::{ApiMessage, ChatRequest, ToolCallData};
use crate::core::Context;
use crate::core::Message;
use crate::provider::Transport;
use crate::tools::{ToolCall, ToolDispatcher};

/// D18 P3a: 修复后 tool_calls 可信度问法
const REPAIR_TRUST_QUESTION: &str = "以下工具调用是从模型损坏输出中修复还原的，其语义是否完整可信（工具选择合理、参数明确无缺失）？";

/// Session 配置
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub max_rounds: u32,
    pub compress_ratio: f64,
    pub creation_nudge_interval: u32,
    pub memory_nudge_interval: u32,
    pub tool_result_max_chars: usize,
    pub guardrails_enabled: bool,
    pub guardrails_max_retries: u32,
    pub guardrails_storm_window_secs: u64,
    pub guardrails_storm_max_repeats: u32,
}

impl SessionConfig {
    pub fn from_config(config: &crate::core::Config) -> Self {
        Self {
            max_rounds: config.agent.max_rounds,
            compress_ratio: config.agent.compression_ratio,
            creation_nudge_interval: config.agent.creation_nudge_interval,
            memory_nudge_interval: config.agent.memory_nudge_interval,
            tool_result_max_chars: config.display.tool_result_max_chars,
            guardrails_enabled: config.agent.guardrails_enabled,
            guardrails_max_retries: config.agent.guardrails_max_retries,
            guardrails_storm_window_secs: config.agent.guardrails_storm_window_secs,
            guardrails_storm_max_repeats: config.agent.guardrails_storm_max_repeats,
        }
    }
}

/// Agent 会话
///
/// 每个会话维护一个三段式 Context，独立处理消息。
pub struct AgentSession {
    session_id: String,
    context: Context,
    dispatcher: Option<ToolDispatcher>,
    memory: Option<Arc<Mutex<MemorySystem>>>,
    skill_engine: Option<Arc<Mutex<SkillEngine>>>,
    transport: Arc<dyn Transport>,
    sink: Arc<dyn EventSink>,
    config: SessionConfig,
    session_debug: Option<Arc<Mutex<crate::debug::SessionDebug>>>,
    /// 护栏管线（跨轮次持久，StormSuppression 需要历史）
    repair_pipeline: Option<crate::agent::repair::RepairPipeline>,
    /// 护栏重试计数（跨轮累加）
    guardrail_retry_count: u32,
    /// 知识库学习模式：当前激活的知识库名（/learn 进入，/stop 退出）
    kb_mode: Option<String>,
}

impl AgentSession {
    /// 创建新的 Agent 会话
    pub fn new(
        session_id: String,
        system_prompt: String,
        dispatcher: Option<ToolDispatcher>,
        memory: Option<Arc<Mutex<MemorySystem>>>,
        skill_engine: Option<Arc<Mutex<SkillEngine>>>,
        transport: Arc<dyn Transport>,
        sink: Arc<dyn EventSink>,
        config: SessionConfig,
        debug: Option<Arc<Mutex<crate::debug::SessionDebug>>>,
    ) -> Self {
        let context = Context::new(system_prompt);

        // 初始化护栏管线
        let repair_pipeline = if config.guardrails_enabled {
            Some(crate::agent::repair::RepairPipeline::new(
                config.guardrails_storm_window_secs,
                config.guardrails_storm_max_repeats,
            ))
        } else {
            None
        };

        Self {
            session_id,
            context,
            dispatcher,
            memory,
            skill_engine,
            transport,
            sink,
            config,
            session_debug: debug,
            repair_pipeline,
            guardrail_retry_count: 0,
            kb_mode: None,
        }
    }

    /// 追加 volatile 层（时间/画像/项目上下文）到 Immutable Prefix
    /// 必须在首条消息之前调用（router 创建会话后立即注入）
    pub fn append_volatile(&mut self, text: &str) {
        if !text.is_empty() {
            self.context.extend_prefix(text.as_bytes());
        }
    }

    /// 获取 session_id
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 知识库学习模式：当前激活的知识库名
    pub fn kb_mode(&self) -> Option<&str> {
        self.kb_mode.as_deref()
    }

    /// 进入知识库学习模式（/learn）。热更 system_prompt 追加教学规则。
    pub fn enter_kb_mode(&mut self, topic: &str) {
        self.kb_mode = Some(topic.to_string());
        let base = self.context.system_prompt().to_string();
        // 若已注入过学习块则先剥离，避免叠加
        let base = strip_kb_block(&base);
        let prompt = format!("{base}\n\n{KB_TUTOR_BLOCK}");
        self.context.set_system_prompt(prompt);
    }

    /// 退出知识库学习模式（/stop）。剥离教学规则块。
    pub fn exit_kb_mode(&mut self) {
        if self.kb_mode.take().is_some() {
            let base = strip_kb_block(self.context.system_prompt());
            self.context.set_system_prompt(base);
        }
    }

    /// 处理用户消息（完整的 Agent Loop）
    ///
    /// 包含多轮工具调用、上下文压缩、记忆召回/写入、技能提炼等全部能力。
    pub async fn handle_message(&mut self, user_msg: &str) {
        // 1. 用户消息 → Context
        self.context
            .push_to_log(Message::new(crate::tui::Role::User, user_msg));

        let max_rounds = self.config.max_rounds;
        let compress_ratio = self.config.compress_ratio;
        let creation_nudge_interval = self.config.creation_nudge_interval;
        let memory_nudge_interval = self.config.memory_nudge_interval;
        let tool_result_max_chars = self.config.tool_result_max_chars;

        let mut round = 0u32;
        let mut tool_call_counter: u32 = 0;
        // 空响应兜底重试计数（模型只调工具未给文字/直接空响应时，nudge 后重试）
        // fatal_api_error：API 层已报错（如 401 鉴权失败）时置位，此时空响应不可靠 nudge 挽回，
        // 直接终止循环——错误原文已通过 on_error 回显给用户
        let mut fatal_api_error = false;
        let mut empty_response_retries: u32 = 0;
        loop {
            round += 1;
            if round > max_rounds {
                tracing::warn!("Agent Loop 超过 {} 轮，强制终止", max_rounds);
                self.sink
                    .on_error(&format!(
                        "工具调用次数过多（超过 {} 轮），已终止",
                        max_rounds
                    ))
                    .await;
                break;
            }
            let mut final_text = String::new();
            let mut tool_calls: Vec<ToolCallData> = Vec::new();
            let mut choice_message_tool_calls: Option<Vec<crate::api::ResponseToolCall>> = None;
            let mut raw_response_calls: Vec<crate::api::ResponseToolCall> = Vec::new();

            // 2a. 每 5 轮展示进化建议
            if round % 5 == 0 && round > 0 {
                if let Some(ref se) = self.skill_engine {
                    if let Ok(engine) = se.lock() {
                        let suggestions = engine.suggest_optimizations();
                        if suggestions.len() > 1 || !suggestions[0].starts_with("✅") {
                            let msg = format!("📊 进化建议:\n{}", suggestions.join("\n"));
                            self.context
                                .push_to_log(Message::new(crate::tui::Role::System, &msg));
                        }
                    }
                }
            }

            // 2b. 上下文压缩检查
            const CONTEXT_WINDOW: usize = 128000;
            if self.context.needs_compress(CONTEXT_WINDOW, compress_ratio) {
                tracing::info!("Context 达到 80% 阈值，触发压缩");
                self.sink.on_chunk("⏳ 压缩历史记录...").await;
                let history_text: String = self
                    .context
                    .get_messages()
                    .iter()
                    .skip(1)
                    .map(|m| {
                        let role_label = match m.role.as_str() {
                            "user" => "用户",
                            "assistant" => "AI",
                            // 工具结果消息（role=tool）
                            "tool" => "工具",
                            _ => "系统",
                        };
                        let preview: String = m.content.chars().take(500).collect();
                        format!("{}: {}", role_label, preview)
                    })
                    .collect::<Vec<_>>()
                    .join("\n---\n");
                let sys_prompt = "你是一个对话摘要助手。请将以下历史对话按 6 段结构总结，每段 1-2 行，用中文。如果某段无内容就写\"无\"。6 段为: Goal, Decisions & rationale, Files & code, Commands & outcomes, Errors & fixes, Pending & next step。只输出摘要，不要额外说明。";
                let sub_request = ChatRequest {
                    model: self.transport.model_name().to_string(),
                    messages: vec![
                        ApiMessage {
                            role: "system".into(),
                            content: sys_prompt.into(),
                            tool_calls: None,
                            tool_call_id: None,
                        },
                        ApiMessage {
                            role: "user".into(),
                            content: history_text,
                            tool_calls: None,
                            tool_call_id: None,
                        },
                    ],
                    stream: false,
                    max_tokens: Some(1024),
                    temperature: None,
                    tools: None,
                    reasoning_effort: None,
                };
                let summary = match self.transport.chat(sub_request).await {
                    Ok(resp) => resp
                        .choices
                        .first()
                        .and_then(|c| c.message.content.as_ref())
                        .cloned()
                        .unwrap_or_else(|| "压缩失败".into()),
                    Err(e) => format!("压缩失败: {e}"),
                };
                let msg_count = self.context.scratch_count();
                let ctx_len = self.context.prefix_len() + self.context.log_len();
                let summary_for_archive = summary.clone();
                let session_id = self
                    .session_debug
                    .as_ref()
                    .and_then(|d| d.lock().ok())
                    .map(|d| d.session_id.clone())
                    .unwrap_or_else(|| "unknown".into());
                self.context
                    .compress(CONTEXT_WINDOW, compress_ratio, |_| summary);
                // 归档到 data_root/compressions/（可移动），不再写到 CWD
                let archive_root =
                    crate::core::PathManager::detect().data_root().to_path_buf();
                crate::core::archive_compression(
                    &archive_root,
                    &session_id,
                    round,
                    msg_count,
                    ctx_len / 2,
                    &summary_for_archive,
                );
                self.sink.on_chunk("✅ 压缩完成\n").await;
            }

            // 2c. 记忆召回
            if let Some(ref mem) = self.memory {
                if let Ok(mem_lock) = mem.lock() {
                    if let Ok(results) = mem_lock.search(user_msg, 5) {
                        if !results.is_empty() {
                            let recall: String = results
                                .iter()
                                .map(|e| format!("- [{}] {}", e.memory_type.as_str(), e.content))
                                .collect::<Vec<_>>()
                                .join("\n");
                            tracing::debug!("召回 {} 条记忆", results.len());
                            self.context.push_to_log(Message::new(
                                crate::tui::Role::System,
                                &format!("【相关记忆】\n{}", recall),
                            ));
                        }
                    }
                }
            }

            let messages: Vec<ApiMessage> = self.context.get_messages();

            // 3. 调用 API（先发送 typing 状态）
            self.sink.on_typing().await;

            // P0: 流式调用 + P1: 动态工具筛选
            let request = ChatRequest {
                model: self.transport.model_name().to_string(),
                messages,
                stream: true, // P0: 流式
                max_tokens: Some(4096),
                temperature: None,
                tools: Some(select_tools(user_msg)), // P1: 动态筛选
                reasoning_effort: infer_reasoning_effort(user_msg).map(|s| s.to_string()),
            };

            // P0: spawn 流式请求 + P2b: 30s 超时
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::api::ApiEvent>();
            let transport_clone = Arc::clone(&self.transport);
            let stream_task =
                tokio::spawn(async move { transport_clone.chat_stream(request, tx).await });

            let mut thinking_buf = String::new();
            let mut thinking_flushed = false;
            let mut timed_out = false;

            loop {
                match tokio::time::timeout(Duration::from_secs(120), rx.recv()).await {
                    Ok(Some(crate::api::ApiEvent::StreamChunk(text))) => {
                        // 过滤 <think> 标签：底层模型可能把思考内容放在 content 中
                        let filtered = text.replace("<think>", "").replace("</think>", "");
                        if filtered.trim().is_empty() && !text.trim().is_empty() {
                            // 整个 chunk 都是 think 标记，跳过
                            continue;
                        }
                        if !thinking_flushed && !thinking_buf.is_empty() {
                            self.sink
                                .on_chunk(&format_thinking_block(&thinking_buf))
                                .await;
                            thinking_flushed = true;
                        }
                        final_text.push_str(&filtered);
                        self.sink.on_chunk(&filtered).await;
                    }
                    Ok(Some(crate::api::ApiEvent::Thinking(text))) => {
                        thinking_buf.push_str(&text);
                    }
                    Ok(Some(crate::api::ApiEvent::ToolCalls(calls))) => {
                        tracing::debug!("流式工具调用: {} 个", calls.len());
                        for tc in &calls {
                            raw_response_calls.push(crate::api::ResponseToolCall {
                                id: tc.id.clone(),
                                call_type: Some("function".into()),
                                function: crate::api::ResponseToolFunction {
                                    name: tc.name.clone(),
                                    arguments: tc.arguments.clone(),
                                },
                            });
                        }
                        tool_calls = calls;
                        if !tool_calls.is_empty() {
                            self.sink.on_tool_calls(&tool_calls).await;
                        }
                    }
                    Ok(Some(crate::api::ApiEvent::Usage(usage))) => {
                        self.sink.on_usage(&usage).await;
                    }
                    Ok(Some(crate::api::ApiEvent::ProviderMeta(_))) => {}
                    Ok(Some(crate::api::ApiEvent::Balance(_))) => {}
                    Ok(Some(crate::api::ApiEvent::Done)) => break,
                    Ok(Some(crate::api::ApiEvent::Error(e))) => {
                        tracing::error!("流式 API 错误: {e}");
                        self.sink.on_error(&format!("API 错误: {e}")).await;
                        fatal_api_error = true;
                        break;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        timed_out = true;
                        tracing::error!("API 调用超时（120s）");
                        self.sink.on_error("API 请求超时（120秒）").await;
                        break;
                    }
                }
            }

            // Done 时未 flush 的思考流
            if !thinking_flushed && !thinking_buf.is_empty() {
                self.sink
                    .on_chunk(&format_thinking_block(&thinking_buf))
                    .await;
            }
            if timed_out {
                stream_task.abort();
            }
            choice_message_tool_calls = if raw_response_calls.is_empty() {
                None
            } else {
                Some(raw_response_calls)
            };

            tracing::debug!("Context 消息数: {}", self.context.scratch_count());

            // 4.5 护栏管线 — 修复 + 校验 tool_calls
            if !tool_calls.is_empty() && self.repair_pipeline.is_some() {
                let pipeline = self.repair_pipeline.as_mut().unwrap();
                let api_calls = choice_message_tool_calls.as_deref();
                let repaired = pipeline.repair_with_api(&final_text, api_calls);

                // 记录修复动作
                for action in &repaired.actions {
                    tracing::debug!("护栏修复: {:?}", action);
                }

                // 接线：截断修复文本 — 修复管线真的改写了文本（闭合了截断 JSON）时，
                // 用修复后的版本替换 final_text。后续进入对话流的是补全后的文本而非截断残文
                // （风暴全抑制/校验全拦截后 tool_calls 清空、跌落到最终回复路径时生效；
                // 正常工具轮 final_text 不进 log，替换无副作用）。文本未变则不动，
                // delegate_task 的占位文本在 dispatch 阶段才写入，不受此处影响。
                if let Some(fixed) = apply_repaired_content(&final_text, repaired.content.as_deref())
                {
                    tracing::info!(
                        "护栏：截断文本已修复（{} → {} 字符）",
                        final_text.len(),
                        fixed.len()
                    );
                    final_text = fixed;
                }

                // 接线：风暴抑制标志 — 原设计（9cb5d48"自动注入反思"）拟由上层注入
                // 反思轮次，但反思提示词从未落地；按纪律只做记录（日志 + debug 缓冲），
                // 不发明新的注入行为。
                if repaired.injected_reflection {
                    tracing::warn!("护栏：风暴抑制生效，本轮有参数完全相同的重复工具调用被拦截");
                    if let Some(ref d) = self.session_debug {
                        if let Ok(mut dbg) = d.lock() {
                            note_storm_suppressed(&mut dbg);
                        }
                    }
                }

                // D18 P3a: 修复过的 tool_calls 做语义可信度判断
                // 仅在明确不可信（p ≤ 0.25）时注入纠正重试；模糊/失败 → 走后续 validation（回退）
                if !repaired.actions.is_empty() && !repaired.tool_calls.is_empty() {
                    let state = repaired
                        .tool_calls
                        .iter()
                        .map(|c| format!("工具 {} 参数 {}", c.name, c.arguments))
                        .collect::<Vec<_>>()
                        .join("；");
                    let mut judge_reject = false;
                    if let Some(j) = crate::judge::global_judge() {
                        judge_reject = j
                            .noul(&state, REPAIR_TRUST_QUESTION, 0.75)
                            .await
                            .unwrap_or(false);
                    }
                    if judge_reject
                        && self.guardrail_retry_count < self.config.guardrails_max_retries
                    {
                        tracing::warn!("D18 P3a: 修复后的 tool_calls 语义不可信，注入纠正重试");
                        self.context.push_to_log(Message::new(
                            crate::tui::Role::System,
                            "上一轮工具调用经修复后语义仍不完整或不可信，请重新输出完整、参数明确的标准 tool_calls。",
                        ));
                        self.guardrail_retry_count += 1;
                        continue;
                    }
                }

                // 如果有 dispatcher（持有 registry），执行校验
                if let Some(ref dispatcher) = self.dispatcher {
                    let registry = dispatcher.registry();
                    let registry_arc = std::sync::Arc::new(registry.clone());
                    let validator = crate::agent::guardrails::ResponseValidator::new(registry_arc);
                    let validation = validator.validate(&repaired.tool_calls);

                    if !validation.is_ok()
                        && self.guardrail_retry_count < self.config.guardrails_max_retries
                    {
                        // 有校验错误且未达重试上限 → 注入纠正消息
                        let nudge = crate::agent::guardrails::NudgeBuilder::build(
                            &validation.errors,
                            dispatcher.registry(),
                        );
                        tracing::warn!("护栏校验失败，注入纠正消息:\n{nudge}");
                        self.context
                            .push_to_log(Message::new(crate::tui::Role::System, &nudge));
                        self.guardrail_retry_count += 1;
                        continue; // 重新调用 API
                    }

                    // 校验通过或达到重试上限 → 用 valid_calls
                    tool_calls = validation
                        .valid_calls
                        .iter()
                        .map(|c| ToolCallData {
                            id: c.id.clone(),
                            name: c.name.clone(),
                            arguments: c.arguments.to_string(),
                        })
                        .collect();
                } else {
                    // 无 dispatcher → 直接用修复后的 calls
                    tool_calls = repaired
                        .tool_calls
                        .iter()
                        .map(|c| ToolCallData {
                            id: c.id.clone(),
                            name: c.name.clone(),
                            arguments: c.arguments.to_string(),
                        })
                        .collect();
                }

                if tool_calls.is_empty() && !repaired.tool_calls.is_empty() {
                    tracing::warn!("护栏：所有工具调用被校验拦截");
                }
            }

            // 5. 工具调用执行
            if !tool_calls.is_empty() {
                tracing::info!("开始执行 {} 个工具调用", tool_calls.len());
                for tc in &tool_calls {
                    tracing::info!("  工具: {}({})", tc.name, tc.arguments);
                }
                let calls_to_dispatch: Vec<ToolCall> = tool_calls
                    .iter()
                    .map(|tc| ToolCall {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        arguments: serde_json::from_str(&tc.arguments)
                            .unwrap_or(serde_json::Value::Null),
                    })
                    .collect();

                if let Some(ref dispatcher) = self.dispatcher {
                    // 工具轮 assistant 消息（含 tool_calls）进 context —— OpenAI 标准：
                    // 模型需要看到自己上一轮发出的 tool_calls 才能与 role=tool 结果的
                    // tool_call_id 对齐（否则多轮工具链失忆）。
                    // 放在 dispatcher 存在分支内：保证 push 之后必有 tool 结果配对，
                    // dispatcher=None 时保持原行为（工具轮消息不进 log，无悬挂风险）。
                    self.context.push_to_log(Message::assistant_with_tool_calls(
                        final_text.clone(),
                        tool_calls
                            .iter()
                            .map(|tc| crate::core::ContextToolCall {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                arguments: tc.arguments.clone(),
                            })
                            .collect(),
                    ));
                    let results = dispatcher.dispatch(calls_to_dispatch).await;
                    tracing::info!("工具执行完成: {} 个结果", results.len());
                    tool_call_counter += results.len() as u32;

                    // 安全检查: 全局工具调用次数限制
                    const MAX_TOTAL_TOOL_CALLS: u32 = 200;
                    if tool_call_counter > MAX_TOTAL_TOOL_CALLS {
                        tracing::warn!(
                            "⛔ 工具调用总数超限 ({})，强制终止 Agent Loop",
                            tool_call_counter
                        );
                        self.sink
                            .on_error(&format!(
                                "工具调用次数过多（{} 次），可能存在循环，已强制终止。",
                                tool_call_counter
                            ))
                            .await;
                        break;
                    }

                    if let Some(ref d) = self.session_debug {
                        if let Ok(mut dbg) = d.lock() {
                            for r in &results {
                                dbg.record_tool_call(
                                    &r.name,
                                    "",
                                    &r.output,
                                    r.duration_ms,
                                    r.success,
                                );
                            }
                        }
                    }

                    let mut has_delegate = false;
                    for r in &results {
                        tracing::debug!(
                            "工具结果: {} ({}ms, success={})",
                            r.name,
                            r.duration_ms,
                            r.success
                        );
                        if r.name == "delegate_task" {
                            has_delegate = true;
                            final_text = r.output.clone();
                            if !final_text.is_empty() {
                                self.sink.on_chunk(&final_text).await;
                            }
                            // 结果同样以 role=tool 进 context（含截断保护）：
                            // 该轮 assistant 已带 tool_calls，若不补配对结果，
                            // 下一轮请求会携带悬挂 tool_call_id 被 API 拒绝
                            let max_chars = max_output_for_tool(&r.name, tool_result_max_chars);
                            let output = truncate_tool_output(&r.output, max_chars);
                            self.context.push_to_log(Message::tool_result(
                                &r.call_id,
                                &format!("工具「{}」执行完成:\n{}", r.name, output),
                            ));
                            continue;
                        }
                        if r.name == "skill_patch" || r.name == "skill_create" {
                            self.sink.on_chunk(&format!("\n🧬 {}\n", r.output)).await;
                            self.sink.on_done().await;
                            // 技能变更结果以标准 tool 结果消息进 context（原为 System 模拟）
                            self.context
                                .push_to_log(Message::tool_result(&r.call_id, &r.output));
                            continue;
                        }
                        let mut output = r.output.clone();
                        // P3a: 分级截断 + P3b: 头尾保留
                        let max_chars = max_output_for_tool(&r.name, tool_result_max_chars);
                        output = truncate_tool_output(&output, max_chars);
                        let result_msg = if r.success {
                            format!(
                                "工具「{}」执行成功 ({}ms):\n{}",
                                r.name, r.duration_ms, output
                            )
                        } else {
                            format!("工具「{}」执行失败:\n{}", r.name, output)
                        };
                        // 工具结果以 OpenAI 标准 role=tool + tool_call_id 进 context
                        // （原为 User 角色模拟文本，模型看不到自己对齐 id 的调用记录）
                        self.context
                            .push_to_log(Message::tool_result(&r.call_id, &result_msg));
                        self.sink
                            .on_tool_result(&r.name, &r.output, r.duration_ms, r.success)
                            .await;
                    }

                    if has_delegate {
                        self.sink.on_done().await;
                        break;
                    }
                    continue;
                }
            }

            // 6. 最终文本回复
            tracing::info!("Agent Loop 完成, final_text_len={}", final_text.len());

            if let Some(ref d) = self.session_debug {
                if let Ok(mut dbg) = d.lock() {
                    dbg.record_round(round, user_msg, &final_text, 0);
                }
            }

            // 空响应兜底：模型只调工具（如判分）后未输出文字、或直接空响应时，
            // 注入 nudge 重试（最多 2 次）；仍空则显式提示，避免用户侧"没反应"。
            // 例外：API 层已报致命错误（401/403 鉴权失败、连接拒绝等）时不再 nudge——
            // 重试同样的请求只会重复失败，错误原文已在 on_error 里回显。
            if final_text.is_empty() {
                if fatal_api_error {
                    tracing::warn!("API 致命错误导致的空响应，跳过 nudge 直接结束");
                    self.sink.on_done().await;
                } else if empty_response_retries < 2 {
                    empty_response_retries += 1;
                    tracing::warn!("空响应（第 {empty_response_retries} 次），注入 nudge 重试");
                    self.context.push_to_log(Message::new(
                        crate::tui::Role::System,
                        "你上一轮没有输出任何文字内容给用户。请直接用中文文字回复用户，不要只调用工具或留空。",
                    ));
                    continue;
                }
                tracing::error!(
                    "空响应重试 {} 次仍为空，显式提示用户",
                    empty_response_retries
                );
                self.sink
                    .on_chunk("⚠ 模型返回了空响应（可能输出被截断），请重发消息或换个问法。")
                    .await;
                self.sink.on_done().await;
            }

            if !final_text.is_empty() {
                self.context
                    .push_to_log(Message::new(crate::tui::Role::Assistant, &final_text));
            }
            // 6a. 记忆写入
            if !final_text.is_empty() && !user_msg.is_empty() {
                if let Some(ref mem) = self.memory {
                    if let Ok(mut mem_lock) = mem.lock() {
                        let tags = vec!["auto", "conversation"];
                        let _ = mem_lock.remember(
                            &format!("【问题】{}\n【回答】{}", user_msg, final_text),
                            &tags,
                            "rhermes",
                        );
                        tracing::debug!("记忆已写入");
                    }
                }
            }
            // 6b. 自动技能提炼
            if creation_nudge_interval > 0
                && tool_call_counter >= creation_nudge_interval
                && !user_msg.is_empty()
            {
                let _ = std::mem::replace(&mut tool_call_counter, 0);
                let nudge_msg = user_msg.to_string();
                let nudge_text = final_text.clone();
                let _se = self.skill_engine.clone();
                let refine_transport = self.transport.clone();
                let config = crate::tools::get_global_config();
                tokio::spawn(async move {
                    if let Some(cfg) = config {
                        let result = crate::agent::auto_refine_skill(
                            &nudge_msg,
                            &nudge_text,
                            &cfg,
                            refine_transport,
                        )
                        .await;
                        tracing::info!(
                            "自动技能提炼结果: {} ({}ms)",
                            result.output,
                            result.duration_ms
                        );
                    }
                });
            }
            // 6b2. 自动记忆提炼
            if memory_nudge_interval > 0
                && round % memory_nudge_interval == 0
                && !final_text.is_empty()
            {
                let mem_msg = user_msg.to_string();
                let mem_text = final_text.clone();
                let mem_transport = self.transport.clone();
                let config = crate::tools::get_global_config();
                tokio::spawn(async move {
                    if let Some(cfg) = config {
                        let result = crate::agent::auto_refine_memory(
                            &mem_msg,
                            &mem_text,
                            &cfg,
                            mem_transport,
                        )
                        .await;
                        tracing::info!(
                            "自动记忆提炼结果: {} ({}ms)",
                            result.output,
                            result.duration_ms
                        );
                    }
                });
            }

            self.sink.on_done().await;
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// reasoning_effort 推断（P2 动态思考强度）
//
// 根据用户消息特征推断合适的思考强度，对 omniroute/GLM-5.2 等支持 thinking
// 的模型生效；对不支持的模型发送该参数会被忽略（无副作用）。
//
// 判断依据：关键词 + 消息长度
// ---------------------------------------------------------------------------

fn infer_reasoning_effort(user_msg: &str) -> Option<&'static str> {
    let msg = user_msg.trim();
    let len = msg.chars().count();

    // 1. 复杂推理类（分析/设计/重构/对比/架构/why）→ 高 effort 思考更深（优先级最高）
    let complex_markers = [
        "分析",
        "设计",
        "重构",
        "优化",
        "对比",
        "比较",
        "为什么",
        "为何",
        "权衡",
        "architecture",
        "架构",
        "debug",
        "调试",
        "根因",
        "explain",
        "方案设计",
        "review",
        "审查",
        "评估",
    ];
    if complex_markers
        .iter()
        .any(|m| msg.to_lowercase().contains(m))
        || len > 500
    {
        return Some("high");
    }

    // 2. 简单工具调用类（读取/查看/运行/list/cat 等）→ 低 effort 省 tokens
    let simple_markers = [
        "读取",
        "查看",
        "看下",
        "看一下",
        "运行",
        "执行",
        "列出",
        "list",
        "show",
        "cat",
        "ls ",
        "状态",
        "status",
        "当前目录",
        "pwd",
        "是什么",
        "在哪",
        "多少",
    ];
    if simple_markers
        .iter()
        .any(|m| msg.to_lowercase().contains(m))
    {
        return Some("low");
    }

    // 3. 极短消息（打招呼、简单确认，≤ 2 字符或命中 trivial 词表）→ 不触发思考
    let trivial_markers = [
        "hi", "hello", "你好", "嗯", "ok", "好的", "谢谢", "继续", "再见",
    ];
    if len <= 2 || trivial_markers.iter().any(|m| msg.eq_ignore_ascii_case(m)) {
        return None;
    }

    // 4. 默认（中等对话、工具编排）→ medium
    Some("medium")
}

// ---------------------------------------------------------------------------
// 工具调用优化辅助函数 (P0/P1/P3a)
// ---------------------------------------------------------------------------

/// P1: 按消息内容动态筛选工具列表，减少 prompt token 开销
fn select_tools(user_msg: &str) -> Vec<crate::api::ToolDef> {
    let all = crate::tools::all_tool_defs();
    let msg = user_msg.to_lowercase();
    let mut wanted: Vec<&str> = vec![
        "read_file",
        "write_file",
        "run_command",
        "get_current_time",
        "memory",
        "search_content",
        "glob",
    ];
    if msg.contains("技能") || msg.contains("skill") {
        wanted.extend([
            "run_skill",
            "skill_list",
            "skill_search",
            "skill_create",
            "skill_patch",
            "skill_manage",
        ]);
    }
    if msg.contains("搜索")
        || msg.contains("查一下")
        || msg.contains("search")
        || msg.contains("百度")
    {
        wanted.push("web_search");
    }
    if msg.contains("网页") || msg.contains("url") || msg.contains("fetch") {
        wanted.push("web_fetch");
    }
    if msg.contains("excel") || msg.contains("表格") || msg.contains("xlsx") {
        wanted.extend(["read_excel", "write_excel"]);
    }
    if msg.contains("word") || msg.contains("docx") || msg.contains("文档") {
        wanted.extend(["read_docx", "write_docx"]);
    }
    if msg.contains("ppt") || msg.contains("pptx") || msg.contains("幻灯片") {
        wanted.push("read_pptx");
    }
    if msg.contains("pdf") {
        wanted.push("read_pdf");
    }
    if msg.contains("解析") || msg.contains("parse") || msg.contains("截图") {
        wanted.extend([
            "parse_document",
            "screenshot_document",
            "check_document_complexity",
        ]);
    }
    if msg.contains("委派") || msg.contains("delegate") || msg.contains("子任务") {
        wanted.push("delegate_task");
    }
    if msg.contains("学习")
        || msg.contains("知识库")
        || msg.contains("kb_")
        || msg.contains("/learn")
    {
        wanted.extend([
            "kb_create",
            "kb_append",
            "kb_graph",
            "kb_learn",
            "kb_quiz",
            "kb_stats",
            "kb_list",
        ]);
    }
    let filtered: Vec<crate::api::ToolDef> = all
        .iter()
        .filter(|t| wanted.contains(&t.function.name.as_str()))
        .cloned()
        .collect();
    if filtered.len() >= 5 {
        tracing::debug!("工具筛选: {} → {} 个", all.len(), filtered.len());
        filtered
    } else {
        all
    }
}

/// P3a: 按工具类型返回最大输出字符数
fn max_output_for_tool(name: &str, default_max: usize) -> usize {
    match name {
        "run_command" => 5000.min(default_max),
        "web_search" => 4000.min(default_max),
        "web_fetch" => 8000.min(default_max),
        "read_file" | "read_pdf" => 10000.min(default_max),
        "read_docx" | "read_pptx" | "read_excel" => 8000.min(default_max),
        "delegate_task" => default_max,
        "search_content" | "glob" => 5000.min(default_max),
        _ => 5000.min(default_max),
    }
}

/// P3b: 工具输出头尾保留截断 —— 头 3/4 + 尾 1/4，中间以省略标记替代
///
/// 从 agent loop 内联逻辑提取为函数，delegate_task 结果路径同样需要截断保护
fn truncate_tool_output(output: &str, max_chars: usize) -> String {
    if output.len() <= max_chars {
        return output.to_string();
    }
    let lines_before = output.lines().count();
    let head_chars = max_chars * 3 / 4;
    let tail_chars = max_chars / 4;
    let head: String = output.chars().take(head_chars).collect();
    let tail: String = output
        .chars()
        .rev()
        .take(tail_chars)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!(
        "{}\n\n... [省略 {} 字, 共 {} 行] ...\n\n{}",
        head,
        output.len() - max_chars,
        lines_before,
        tail
    )
}

/// P0: 格式化思考流为 markdown 引用块
fn format_thinking_block(thinking: &str) -> String {
    let cc = thinking.chars().count();
    if cc > 200 {
        let head: String = thinking.chars().take(180).collect();
        format!(
            "🤔 **思考过程** ({}字)
> {}

",
            cc,
            head.replace(
                "
", "
> "
            )
        )
    } else {
        format!(
            "🤔 **思考过程**
> {}

",
            thinking.replace(
                "
", "
> "
            )
        )
    }
}

// ---------------------------------------------------------------------------
// 知识库学习模式（/learn · /stop）
// ---------------------------------------------------------------------------

/// 学习模式注入的教学规则块（enter/exit 的标记边界用于剥离）
pub const KB_TUTOR_BLOCK: &str = r#"<!--kb-tutor-begin-->
【学习模式已激活】
你现在是一位知识库学习导师。遵守：
1. 用 kb_learn(topic=当前库) 取下一个知识点，围绕摘要讲解，结合前置知识承上启下，一段一问。
2. 用户回答后出 1-2 道题验证，严格判分（全对 90-100 / 部分 50-79 / 未答上 0-49），立即用 kb_quiz 回填（topic/node/score/question/answer）。
3. 每 3-5 个节点调 kb_graph 刷新图谱，把生成的 HTML 文件路径告知用户（浏览器打开）。
4. 用户闲聊时简短回应一句，随即拉回当前学习节点。
5. 全部节点掌握度 >= 80% 时主动祝贺收官，kb_stats html=true 出 Bento 战绩。
6. 用户中途要「总结一下/小结/学到哪了/进度如何」等：不退出学习模式，调 kb_stats 出阶段报告（已点亮节点、平均掌握度、薄弱点），给简短小结后询问继续下一节点还是休息；用户明确要结束学习时才走退出流程。
<!--kb-tutor-end-->"#;

/// 从 system prompt 中剥离已注入的教学块
fn strip_kb_block(prompt: &str) -> String {
    if let (Some(s), Some(e)) = (
        prompt.find("<!--kb-tutor-begin-->"),
        prompt.find("<!--kb-tutor-end-->"),
    ) {
        if e > s {
            let mut out = String::with_capacity(prompt.len());
            out.push_str(&prompt[..s]);
            // 吃掉块后的前导换行
            let after = &prompt[e + "<!--kb-tutor-end-->".len()..];
            out.push_str(after.trim_start_matches('\n'));
            return out.trim_end().to_string();
        }
    }
    prompt.to_string()
}

// ---------------------------------------------------------------------------
// 护栏接线辅助（纯函数，便于单测）
// ---------------------------------------------------------------------------

/// 决定是否采用修复管线改写后的文本作为最终回复文本
///
/// 仅当 content 非空且与原文不同（截断 JSON 真的被闭合补全）时返回 `Some(修复文本)`；
/// 其余情况返回 `None`（保持原文，避免覆盖纯文本回复/工具占位文本）。
fn apply_repaired_content(original: &str, repaired: Option<&str>) -> Option<String> {
    repaired
        .filter(|c| !c.is_empty() && *c != original)
        .map(str::to_string)
}

/// 风暴抑制事件的 debug 缓冲记录（仅记录，不注入任何对话行为）
fn note_storm_suppressed(dbg: &mut crate::debug::SessionDebug) {
    dbg.record_error(
        "guardrails",
        "风暴抑制：参数完全相同的重复工具调用被拦截（injected_reflection）",
    );
}

// ---------------------------------------------------------------------------
// 测试：知识库学习模式 prompt 注入/剥离（纯函数级，不依赖 transport）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod kb_mode_tests {
    use super::*;

    #[test]
    fn test_strip_kb_block() {
        let plain = "基础提示词";
        assert_eq!(strip_kb_block(plain), "基础提示词");

        let injected = format!("基础提示词\n\n{KB_TUTOR_BLOCK}");
        let stripped = strip_kb_block(&injected);
        assert!(stripped.starts_with("基础提示词"));
        assert!(!stripped.contains("kb-tutor-begin"));
        assert!(!stripped.contains("学习模式已激活"));
        // 双重剥离幂等
        assert_eq!(strip_kb_block(&stripped), stripped);
    }

    #[test]
    fn test_kb_tutor_block_content() {
        assert!(KB_TUTOR_BLOCK.contains("kb_learn"));
        assert!(KB_TUTOR_BLOCK.contains("kb_quiz"));
        assert!(KB_TUTOR_BLOCK.contains("kb_graph"));
        assert!(KB_TUTOR_BLOCK.contains("kb_stats"));
        assert!(KB_TUTOR_BLOCK.contains("总结一下"));
        // 标记成对
        assert_eq!(KB_TUTOR_BLOCK.matches("kb-tutor").count(), 2);
    }

    #[test]
    fn test_reenter_no_duplicate_block() {
        // 模拟连续两次 enter 的 prompt 叠加防护
        let base = "BASE";
        let once = format!("{base}\n\n{KB_TUTOR_BLOCK}");
        let once = strip_kb_block(&once);
        let twice = format!("{once}\n\n{KB_TUTOR_BLOCK}");
        let twice = strip_kb_block(&twice);
        assert_eq!(once, twice);
        assert_eq!(once, "BASE");
    }
}

// ---------------------------------------------------------------------------
// 测试：护栏接线（修复文本替换 / 风暴抑制记录）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod guardrail_wiring_tests {
    use super::*;

    /// 截断文本真的被修复改写 → 采用修复文本（替换分支）
    #[test]
    fn test_apply_repaired_content_replaces_truncated() {
        let original = "一些思考内容 {\"name\": \"read_file\"";
        let repaired = "一些思考内容 {\"name\": \"read_file\"}";
        assert_eq!(
            apply_repaired_content(original, Some(repaired)).as_deref(),
            Some(repaired)
        );
    }

    /// 修复文本与原文相同 / content 缺失 / 空 content → 保持原文（不替换分支）
    #[test]
    fn test_apply_repaired_content_keeps_original() {
        let same = "正常文本，无需修复";
        assert_eq!(apply_repaired_content(same, Some(same)), None);
        assert_eq!(apply_repaired_content(same, None), None);
        assert_eq!(apply_repaired_content(same, Some("")), None);
    }

    /// 风暴抑制标志的记录路径：写入 debug 缓冲一条 error 条目
    #[test]
    fn test_note_storm_suppressed_records_debug_entry() {
        let mut dbg = crate::debug::SessionDebug::new();
        let before = dbg.stats.total_errors;
        note_storm_suppressed(&mut dbg);
        assert_eq!(dbg.stats.total_errors, before + 1);
    }
}
