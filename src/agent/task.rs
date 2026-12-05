//! RHermes 子 Agent 系统
//!
//! 允许主 Agent 将子任务委托给独立的子 Agent 执行。
//! 子 Agent 在隔离的 tokio task 中运行，使用共享的 ProviderPool。
//!
//! ## 使用场景
//!
//! - **并行调研**: 同时搜索多个文件，分别分析后汇总
//! - **深度分析**: 对单个文件进行深入分析，不影响主对话上下文
//! - **嵌套任务**: 子 Agent 可以再派生子 Agent（受深度限制）

use std::sync::Arc;

use crate::api::ChatRequest;
use crate::core::Config;
use crate::provider::Transport;
use crate::tools::Tool;

/// 子 Agent 的执行结果
#[derive(Debug, Clone)]
pub struct SubAgentResult {
    /// 子 Agent 的输出文本
    pub output: String,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
    /// 是否成功
    pub success: bool,
}

/// 运行一个子 Agent 执行指定任务
///
/// 子 Agent 会创建一个独立的 API 调用，使用专门的 system prompt，
/// 专注于完成给定的任务并返回简洁结论。
pub async fn run_sub_agent(
    task: &str,
    context: &str,
    config: &Config,
    transport: Arc<dyn Transport>,
) -> SubAgentResult {
    let start = std::time::Instant::now();

    // 构建子 Agent 的系统提示
    let system_prompt = format!(
        "你是一个专注的助手。请完成以下任务，直接给出结果，不要多余的解释。\
         \n\n## 任务\n{task}\
         \n\n## 上下文\n{context}\
         \n\n请基于以上信息完成任务并返回结果。"
    );

    let request = ChatRequest {
        model: config.api.model.clone(),
        messages: vec![crate::api::ApiMessage {
            role: "system".into(),
            content: system_prompt,
            tool_calls: None,
            tool_call_id: None,
        }],
        stream: false,
        max_tokens: Some(2048),
        temperature: None,
        tools: Some(crate::tools::all_tool_defs()),
        reasoning_effort: None,
    };

    match transport.chat(request).await {
        Ok(response) => {
            let elapsed = start.elapsed().as_millis() as u64;
            if let Some(choice) = response.choices.first() {
                let text = choice.message.content.clone().unwrap_or_default();
                SubAgentResult {
                    output: text,
                    duration_ms: elapsed,
                    success: true,
                }
            } else {
                SubAgentResult {
                    output: "子 Agent 未返回结果".into(),
                    duration_ms: elapsed,
                    success: false,
                }
            }
        }
        Err(e) => {
            let elapsed = start.elapsed().as_millis() as u64;
            SubAgentResult {
                output: format!("子 Agent 执行失败: {e}"),
                duration_ms: elapsed,
                success: false,
            }
        }
    }
}

/// 自动技能提炼 Agent
///
/// 审查对话，决定是否创建或更新技能。最多执行 max_iterations 轮。
pub async fn auto_refine_skill(
    user_msg: &str,
    assistant_msg: &str,
    config: &Config,
    transport: Arc<dyn Transport>,
) -> SubAgentResult {
    let start = std::time::Instant::now();
    let max_iterations = 8u32;

    let system_prompt = format!(
        "你是一个技能提炼助手。审查以下对话，判断是否有可固化的经验。\n\
        规则：\n\
        1. 如果对话中有经过试错、调整方向或用户期望不同做法的经验，用 skill_manage 创建或更新技能\n\
        2. 如果没什么值得保存的，回复 'Nothing to save.'\n\
        3. 最多执行 {max_iterations} 轮工具调用\n\
        4. 技能名称用小写英文+短横线\n\n\
        当前对话：\n用户: {user_msg}\nAI: {assistant_msg}"
    );

    let tools = crate::tools::all_tool_defs();

    let mut messages = vec![crate::api::ApiMessage {
        role: "system".into(),
        content: system_prompt,
        tool_calls: None,
        tool_call_id: None,
    }];

    for _round in 0..max_iterations {
        let request = ChatRequest {
            model: config.api.model.clone(),
            messages: messages.clone(),
            stream: false,
            max_tokens: Some(4096),
            temperature: None,
            tools: Some(tools.clone()),
            reasoning_effort: None,
        };

        match transport.chat(request).await {
            Ok(response) => {
                if let Some(choice) = response.choices.first() {
                    // 检查 tool_calls
                    if let Some(ref calls) = choice.message.tool_calls {
                        for call in calls {
                            let tool_name = &call.function.name;
                            let args_str = &call.function.arguments;

                            // 执行 skill_manage 工具
                            if tool_name == "skill_manage" {
                                if let Ok(args) =
                                    serde_json::from_str::<serde_json::Value>(args_str)
                                {
                                    let engine_arc = match crate::tools::get_global_skill_engine() {
                                        Some(e) => e,
                                        None => {
                                            messages.push(crate::api::ApiMessage {
                                                role: "assistant".into(),
                                                content: "技能引擎未初始化".into(),
                                                tool_calls: None,
                                                tool_call_id: None,
                                            });
                                            continue;
                                        }
                                    };
                                    let mut engine =
                                        engine_arc.lock().unwrap_or_else(|e| e.into_inner());

                                    let name = args["name"].as_str().unwrap_or("unknown");
                                    let description = args["description"].as_str().unwrap_or("");
                                    let body = args["body"].as_str().unwrap_or("");
                                    let category = args.get("category").and_then(|v| v.as_str());

                                    if engine.get(name).is_some() {
                                        let _ = engine.update_skill(
                                            name,
                                            Some(description),
                                            Some(body),
                                            None,
                                            None,
                                        );
                                        messages.push(crate::api::ApiMessage {
                                            role: "assistant".into(),
                                            content: format!("已更新技能「{name}」"),
                                            tool_calls: None,
                                            tool_call_id: None,
                                        });
                                    } else {
                                        let skill_body = format!(
                                            "---\nname: {name}\ndescription: {description}\nrun_as: subagent\n---\n\n# {name}\n\n{body}"
                                        );
                                        let _ = engine.create_with_category(
                                            name,
                                            category,
                                            description,
                                            &skill_body,
                                            crate::agent::RunAs::Subagent,
                                        );
                                        messages.push(crate::api::ApiMessage {
                                            role: "assistant".into(),
                                            content: format!("已创建技能「{name}」"),
                                            tool_calls: None,
                                            tool_call_id: None,
                                        });
                                    }
                                }
                            } else {
                                messages.push(crate::api::ApiMessage {
                                    role: "assistant".into(),
                                    content: format!(
                                        "工具「{tool_name}」执行失败（自动提炼仅支持 skill_manage）"
                                    ),
                                    tool_calls: None,
                                    tool_call_id: None,
                                });
                            }
                        }
                        // 继续下一轮
                        continue;
                    }

                    // 没有 tool_calls → 最终回复
                    let text = choice.message.content.clone().unwrap_or_default();
                    let elapsed = start.elapsed().as_millis() as u64;
                    let is_ok = !text.contains("失败") && !text.contains("Nothing to save");
                    return SubAgentResult {
                        output: text,
                        duration_ms: elapsed,
                        success: is_ok,
                    };
                }
            }
            Err(e) => {
                let elapsed = start.elapsed().as_millis() as u64;
                return SubAgentResult {
                    output: format!("自动提炼失败: {e}"),
                    duration_ms: elapsed,
                    success: false,
                };
            }
        }
    }

    let elapsed = start.elapsed().as_millis() as u64;
    SubAgentResult {
        output: "自动提炼超过最大轮次".into(),
        duration_ms: elapsed,
        success: false,
    }
}

/// 自动记忆提炼 Agent
///
/// 审查对话是否包含值得持久化的用户事实，调用 memory 工具写入 USER.md。
///
/// 注意：必须真正执行模型返回的 `memory` tool_calls。早期实现只读取
/// `message.content` 就返回，模型按提示发出 tool_calls 时正文为空，
/// 结果是每 N 轮白烧一次 LLM 调用、什么都没写入（且 success 还判为 true）。
pub async fn auto_refine_memory(
    user_msg: &str,
    assistant_msg: &str,
    config: &Config,
    transport: Arc<dyn Transport>,
) -> SubAgentResult {
    let start = std::time::Instant::now();
    const MAX_ROUNDS: u32 = 4;

    let system_prompt = format!(
        "你是用户画像助手。审查以下对话中是否有值得跨会话记住的用户偏好、纠正或个人信息。\n\
        规则：\n\
        1. 如果发现值得记住的用户事实，用 memory(action='add', target='user', content='...') 记录下来\n\
        2. 如果没有值得记录的内容，回复 'Nothing to save.'\n\
        3. 只记录明确表达的用户事实，不要猜测或推断\n\
        4. 内容要简洁完整，如'用户偏好 Python 而非 JavaScript'\n\n\
        当前对话：\n用户: {user_msg}\nAI: {assistant_msg}"
    );

    let tools = crate::tools::all_tool_defs();
    let mut messages = vec![crate::api::ApiMessage {
        role: "system".into(),
        content: system_prompt,
        tool_calls: None,
        tool_call_id: None,
    }];

    for _ in 0..MAX_ROUNDS {
        let request = ChatRequest {
            model: config.api.model.clone(),
            messages: messages.clone(),
            stream: false,
            max_tokens: Some(2048),
            temperature: None,
            tools: Some(tools.clone()),
            reasoning_effort: None,
        };

        match transport.chat(request).await {
            Ok(response) => {
                let Some(choice) = response.choices.first() else {
                    return SubAgentResult {
                        output: "记忆审查无结果".into(),
                        duration_ms: start.elapsed().as_millis() as u64,
                        success: false,
                    };
                };
                let content = choice.message.content.clone().unwrap_or_default();

                if let Some(calls) = choice
                    .message
                    .tool_calls
                    .clone()
                    .filter(|calls| !calls.is_empty())
                {
                    // assistant(tool_calls) 必须先入历史，role=tool 结果才能按 id 对齐
                    messages.push(crate::api::ApiMessage {
                        role: "assistant".into(),
                        content: content.clone(),
                        tool_calls: Some(
                            calls
                                .iter()
                                .map(|c| crate::core::ApiToolCall {
                                    id: c.id.clone(),
                                    call_type: c
                                        .call_type
                                        .clone()
                                        .unwrap_or_else(|| "function".into()),
                                    function: crate::core::ApiToolCallFunction {
                                        name: c.function.name.clone(),
                                        arguments: c.function.arguments.clone(),
                                    },
                                })
                                .collect(),
                        ),
                        tool_call_id: None,
                    });
                    for call in &calls {
                        let output = if call.function.name == "memory" {
                            match serde_json::from_str::<serde_json::Value>(
                                &call.function.arguments,
                            ) {
                                Ok(args) => match crate::tools::Memory.execute(args).await {
                                    Ok(out) => out,
                                    Err(e) => format!("memory 工具执行失败: {e}"),
                                },
                                Err(e) => format!("memory 参数不是合法 JSON: {e}"),
                            }
                        } else {
                            format!(
                                "自动记忆提炼仅支持 memory 工具，已忽略 {}",
                                call.function.name
                            )
                        };
                        messages.push(crate::api::ApiMessage {
                            role: "tool".into(),
                            content: output,
                            tool_calls: None,
                            tool_call_id: Some(call.id.clone()),
                        });
                    }
                    continue;
                }

                let elapsed = start.elapsed().as_millis() as u64;
                let text = content.trim().to_string();
                let saved = !text.is_empty() && !text.contains("Nothing to save");
                return SubAgentResult {
                    output: if text.is_empty() {
                        "记忆审查: 无新增（模型未输出内容）".into()
                    } else {
                        format!("记忆审查: {text}")
                    },
                    duration_ms: elapsed,
                    success: saved,
                };
            }
            Err(e) => {
                return SubAgentResult {
                    output: format!("记忆审查失败: {e}"),
                    duration_ms: start.elapsed().as_millis() as u64,
                    success: false,
                };
            }
        }
    }

    SubAgentResult {
        output: "记忆审查超过最大轮次".into(),
        duration_ms: start.elapsed().as_millis() as u64,
        success: false,
    }
}

/// 并行运行多个子 Agent
///
/// 所有子 Agent 同时启动，等待全部完成后返回结果。
pub async fn run_parallel(
    tasks: Vec<(String, String)>,
    config: &Config,
    transport: Arc<dyn Transport>,
) -> Vec<SubAgentResult> {
    let mut handles = Vec::new();

    for (task, context) in tasks {
        let config = config.clone();
        let transport = transport.clone();
        handles.push(tokio::spawn(async move {
            run_sub_agent(&task, &context, &config, transport).await
        }));
    }

    let mut results = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(result) => results.push(result),
            Err(e) => results.push(SubAgentResult {
                output: format!("子 Agent 任务崩溃: {e}"),
                duration_ms: 0,
                success: false,
            }),
        }
    }
    results
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        ApiEvent, ChatResponse, Choice, ResponseMessage, ResponseToolCall, ResponseToolFunction,
    };
    use std::sync::Mutex;
    use tokio::sync::mpsc::UnboundedSender;

    /// 第一轮返回 tool_calls，第二轮返回最终文本。
    /// 用于锁定「auto_refine_memory 必须处理 tool_calls」这一行为。
    struct ToolCallThenText {
        calls: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl Transport for ToolCallThenText {
        async fn chat(&self, _req: ChatRequest) -> Result<ChatResponse, crate::api::ApiError> {
            let mut n = self.calls.lock().unwrap();
            *n += 1;
            let message = if *n == 1 {
                ResponseMessage {
                    role: "assistant".into(),
                    content: None,
                    reasoning_content: None,
                    tool_calls: Some(vec![ResponseToolCall {
                        id: "call_1".into(),
                        call_type: Some("function".into()),
                        function: ResponseToolFunction {
                            // 非 memory 工具：函数应回一条提示并继续循环，
                            // 不会产生磁盘副作用，适合做纯行为测试
                            name: "read_file".into(),
                            arguments: r#"{"path":"x"}"#.into(),
                        },
                    }]),
                }
            } else {
                ResponseMessage {
                    role: "assistant".into(),
                    content: Some("Nothing to save.".into()),
                    reasoning_content: None,
                    tool_calls: None,
                }
            };
            Ok(ChatResponse {
                id: "mock".into(),
                choices: vec![Choice {
                    index: 0,
                    message,
                    finish_reason: Some("stop".into()),
                }],
                usage: None,
            })
        }

        async fn chat_stream(
            &self,
            _req: ChatRequest,
            _tx: UnboundedSender<ApiEvent>,
        ) -> Result<(), crate::api::ApiError> {
            Ok(())
        }

        async fn get_balance(&self) -> Result<f64, crate::api::ApiError> {
            Ok(0.0)
        }

        fn model_name(&self) -> String {
            "mock".into()
        }
    }

    #[tokio::test]
    async fn test_auto_refine_memory_processes_tool_calls() {
        let transport = Arc::new(ToolCallThenText {
            calls: Mutex::new(0),
        });
        let result = auto_refine_memory(
            "用户喜欢 Rust",
            "好的",
            &Config::default(),
            transport.clone(),
        )
        .await;
        assert_eq!(
            *transport.calls.lock().unwrap(),
            2,
            "应先处理 tool_calls 再取最终回复（旧实现只调用 1 次）"
        );
        assert!(!result.success);
        assert!(
            result.output.contains("Nothing to save"),
            "应返回最终文本: {}",
            result.output
        );
    }
}
