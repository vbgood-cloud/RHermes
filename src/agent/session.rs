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

/// D23 §2.6：硬兜底摘要子请求的单段最大字符数
///
/// 约 24k token（2 bytes/token 估算口径），为 1024 token 输出与 system 指令
/// 留足余量；超长历史切多段各摘要后合并。
const SUMMARIZE_SEGMENT_MAX_CHARS: usize = 48000;

/// D23 §2.6：软 nudge 节流间隔 —— 每 3 轮最多注入一次
const NUDGE_THROTTLE_ROUNDS: u64 = 3;

/// 一轮对话的取消信号（TUI Ctrl+C 触发，Session 协作式退出）
///
/// 与 ACP `session/cancel` 同一语义（置位 + 中止在途工作），但跨进程内
/// 通道传递：用 `watch` 是因为 Session 在等待流式事件 / 工具执行时需要
/// 可 await 的通知，`watch` 不会丢唤醒且允许多个接收者。
pub struct CancelSignal {
    tx: tokio::sync::watch::Sender<bool>,
}

impl CancelSignal {
    pub fn new() -> Arc<Self> {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        Arc::new(Self { tx })
    }

    /// 每个会话取一个接收端（绑定到 AgentSession）
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.tx.subscribe()
    }

    /// 请求取消当前轮
    ///
    /// 用 `send_replace` 而非 `send`：会话创建前（尚无订阅者）也要能置位，
    /// 之后 attach 的接收端在 `subscribe` 时直接拿到当前值。
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    /// 新一轮开始前复位
    pub fn reset(&self) {
        self.tx.send_replace(false);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }
}

/// 等待取消；无信号源时永远挂起（供 `select!` 的空分支使用）
async fn wait_cancelled(rx: Option<tokio::sync::watch::Receiver<bool>>) {
    let Some(mut rx) = rx else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
            return;
        }
    }
}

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
    /// D23 §2.6：上下文窗口大小（token 估算口径；原 CONTEXT_WINDOW=128000 硬编码移入 config）
    pub window_tokens: usize,
    /// D23 §2.6：软 nudge 阈值比例（超过注入折叠引导 system 消息）
    pub nudge_ratio: f64,
    /// D23 §2.6：硬兜底阈值比例（超过自动折叠最老可折叠范围）
    pub hard_ratio: f64,
}

impl SessionConfig {
    pub fn from_config(config: &crate::core::Config) -> Self {
        Self {
            max_rounds: config.agent.max_rounds,
            compress_ratio: config.context.compress_ratio,
            creation_nudge_interval: config.agent.creation_nudge_interval,
            memory_nudge_interval: config.agent.memory_nudge_interval,
            tool_result_max_chars: config.display.tool_result_max_chars,
            guardrails_enabled: config.agent.guardrails_enabled,
            guardrails_max_retries: config.agent.guardrails_max_retries,
            guardrails_storm_window_secs: config.agent.guardrails_storm_window_secs,
            guardrails_storm_max_repeats: config.agent.guardrails_storm_max_repeats,
            window_tokens: config.context.window_tokens,
            nudge_ratio: config.context.nudge_ratio,
            hard_ratio: config.context.hard_ratio,
        }
    }
}

/// Agent 会话
///
/// 每个会话维护一个三段式 Context，独立处理消息。
///
/// D23 §2.2/2.5：`context` 为 `Arc<Mutex<Context>>` —— 会话内通过
/// task-local 作用域（D26 P2）供 bcp 四工具（compress/decompress/
/// search_context/bcp_status）在 dispatcher 内访问；同时保留
/// `set_global_context` 注入作为无作用域旧路径的回退。
pub struct AgentSession {
    session_id: String,
    /// D23：Context 会话句柄（bcp 四工具经作用域/全局回退访问同一份）
    ///
    /// 锁纪律（防死锁，见 `lock_context`）：绝不跨 await 持锁。
    context: Arc<Mutex<Context>>,
    /// 会话工作区（D26 P2：工具路径边界按会话而非进程单例）
    workspace: String,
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
    /// D23 §2.6：会话级单调轮次计数（跨 handle_message 累计，供软 nudge 节流）
    round_counter: u64,
    /// D23 §2.6：上次注入软 nudge 时的轮次（None=从未注入；每 3 轮最多一次）
    last_nudge_round: Option<u64>,
    /// 上次上屏的工具筛选提示（相同则不再重复打印，避免每轮迭代刷屏）
    last_tool_hint: Option<String>,
    /// 取消信号接收端（None = 不可取消；Router 创建会话时注入）
    cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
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
        // D23 §2.5：在冻结 Immutable Prefix 之前拼装 BCP 压缩哲学节
        // （必须在 Context::new 冻结前追加，否则破坏前缀缓存——升级后首请求
        // 一次性失效，之后整段稳定命中）。
        let system_prompt = format!(
            "{system_prompt}\n\n{}",
            crate::tools::bcp_prompt_section()
        );
        let mut context = Context::new(system_prompt);
        // D23 §2.8：折叠块持久化（home/sessions/<id>/blocks.jsonl，D22 铁律：
        // 路径由 PathManager 运行时解析；初始化失败仅告警，折叠走内存缓存）
        context.set_fold_store(&session_id);
        let context = Arc::new(Mutex::new(context));
        // D23 §2.2：注入全局句柄，作为无 task-local 作用域时的回退
        // （TUI footer / 旧测试）；dispatcher 内的 bcp 工具优先走会话作用域。
        crate::core::set_global_context(Arc::clone(&context));
        // 会话工作区默认取启动期全局值；ACP 等按会话 cwd 的场景用
        // `with_workspace` 覆盖。
        let workspace = crate::tools::current_workspace().unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| ".".to_string())
        });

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
            workspace,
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
            round_counter: 0,
            last_nudge_round: None,
            last_tool_hint: None,
            cancel_rx: None,
        }
    }

    /// 锁 Context 并取 guard（D23：毒化恢复）
    ///
    /// Context 为纯数据结构（无内部锁/不变量），持锁 panic 不破坏数据一致性，
    /// 直接从 PoisonError 取回 guard 继续，避免一次工具 panic 永久毒化会话。
    ///
    /// 纪律：**绝不跨 await 持锁** —— bcp 四工具经全局句柄在 dispatcher 内
    /// lock 同一把 Mutex；handle_message 若跨 await 持锁会与其互等死锁。
    /// 需要异步操作时：先在锁内 clone 出所需数据（guard 作用域结束即释放），
    /// 再 await。
    fn lock_context(&self) -> std::sync::MutexGuard<'_, Context> {
        self.context.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 追加 volatile 层（时间/画像/项目上下文）到 Immutable Prefix
    /// 必须在首条消息之前调用（router 创建会话后立即注入）
    pub fn append_volatile(&mut self, text: &str) {
        if !text.is_empty() {
            self.lock_context().extend_prefix(text.as_bytes());
        }
    }

    /// 挂接取消信号（Router 创建会话时注入；不挂接则本轮不可取消）
    pub fn attach_cancel(&mut self, rx: tokio::sync::watch::Receiver<bool>) {
        self.cancel_rx = Some(rx);
    }

    /// 当前是否已请求取消
    fn cancel_requested(&self) -> bool {
        self.cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
    }

    /// 回灌历史消息（ACP `session/load`）：按原次序写入 Context 请求流
    ///
    /// 只接受 User/Assistant 文本消息；System（内部提示词）与空白文本跳过，
    /// 与 ACP 历史回放的过滤规则一致。返回实际灌入条数。
    /// 锁内为纯内存操作，不跨 await 持锁。
    pub fn seed_history(&mut self, history: &[crate::tui::Message]) -> usize {
        let mut ctx = self.lock_context();
        let mut seeded = 0usize;
        for msg in history {
            if msg.content.trim().is_empty() {
                continue;
            }
            let role = match msg.role {
                crate::tui::Role::User => crate::tui::Role::User,
                crate::tui::Role::Assistant => crate::tui::Role::Assistant,
                crate::tui::Role::System => continue,
            };
            ctx.push_to_log(Message::new(role, &msg.content));
            seeded += 1;
        }
        seeded
    }

    /// 获取 session_id
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 覆盖会话工作区（ACP 多会话不同 cwd 场景）
    ///
    /// `AgentSession::new` 默认继承启动期工作区；构建后调用本方法可在
    /// dispatcher 执行工具时使用独立边界与相对路径基准。
    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = crate::tools::normalize_workspace(workspace.into());
        self
    }

    /// 当前会话的 task-local 作用域（workspace + Context）
    fn session_scope(&self) -> Arc<crate::core::SessionScope> {
        Arc::new(crate::core::SessionScope {
            workspace: self.workspace.clone(),
            context: Arc::clone(&self.context),
        })
    }

    /// 知识库学习模式：当前激活的知识库名
    pub fn kb_mode(&self) -> Option<&str> {
        self.kb_mode.as_deref()
    }

    /// 进入知识库学习模式（/learn）。热更 system_prompt 追加教学规则。
    pub fn enter_kb_mode(&mut self, topic: &str) {
        self.kb_mode = Some(topic.to_string());
        let base = self.lock_context().system_prompt().to_string();
        // 若已注入过学习块则先剥离，避免叠加
        let base = strip_kb_block(&base);
        let prompt = format!("{base}\n\n{KB_TUTOR_BLOCK}");
        self.lock_context().set_system_prompt(prompt);
    }

    /// 退出知识库学习模式（/stop）。剥离教学规则块。
    pub fn exit_kb_mode(&mut self) {
        if self.kb_mode.take().is_some() {
            let base = self.lock_context().system_prompt().to_string();
            let base = strip_kb_block(&base);
            self.lock_context().set_system_prompt(base);
        }
    }

    /// 处理用户消息（完整的 Agent Loop）
    ///
    /// 包含多轮工具调用、上下文压缩、记忆召回/写入、技能提炼等全部能力。
    pub async fn handle_message(&mut self, user_msg: &str) {
        // D23 §2.2 + D26 P2：全局句柄仅作无作用域旧路径的回退（TUI footer
        // 等）；工具执行一律在下方 dispatch 处的 task-local 会话作用域内，
        // 多会话并发不会互相覆盖。
        crate::core::set_global_context(Arc::clone(&self.context));

        // 每个用户回合重置护栏重试预算：该字段是会话级累加的，
        // 若不重置，一旦某回合耗尽额度，本会话后续回合的 tool-call
        // 纠正/校验重试会永久失效。
        self.guardrail_retry_count = 0;

        // 1. 用户消息 → Context
        self.lock_context()
            .push_to_log(Message::new(crate::tui::Role::User, user_msg));

        let max_rounds = self.config.max_rounds;
        let compress_ratio = self.config.compress_ratio;
        // D23 §2.6：上下文窗口与软/硬触发阈值（[context] 配置，取代硬编码窗口）
        let window_tokens = self.config.window_tokens;
        let nudge_ratio = self.config.nudge_ratio;
        let hard_ratio = self.config.hard_ratio;
        let creation_nudge_interval = self.config.creation_nudge_interval;
        let memory_nudge_interval = self.config.memory_nudge_interval;
        let tool_result_max_chars = self.config.tool_result_max_chars;

        // 2c. 记忆召回（每回合一次）
        // 此前该块位于 loop 内，工具轮会把同一批记忆反复注入 Context，
        // 既浪费 token 又污染历史；召回结果对同一 user_msg 是稳定的。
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
                        self.lock_context().push_to_log(Message::new(
                            crate::tui::Role::System,
                            &format!("【相关记忆】\n{}", recall),
                        ));
                    }
                }
            }
        }

        let mut round = 0u32;
        let mut tool_call_counter: u32 = 0;
        // 空响应兜底重试计数（模型只调工具未给文字/直接空响应时，nudge 后重试）
        // fatal_api_error：API 层已报错（如 401 鉴权失败）时置位，此时空响应不可靠 nudge 挽回，
        // 直接终止循环——错误原文已通过 on_error 回显给用户
        let mut fatal_api_error = false;
        let mut empty_response_retries: u32 = 0;
        loop {
            // 1.8：轮次开始前已取消 → 直接结束（不发请求、不执行工具）
            if self.cancel_requested() {
                tracing::info!("本轮已被取消（轮次开始前）");
                self.sink.on_done().await;
                return;
            }
            round += 1;
            // D23 §2.6：会话级单调轮次计数（跨 handle_message 累计，软 nudge 节流用）
            self.round_counter += 1;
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
            let choice_message_tool_calls: Option<Vec<crate::api::ResponseToolCall>>;
            let mut raw_response_calls: Vec<crate::api::ResponseToolCall> = Vec::new();

            // 2a. 每 5 轮展示进化建议
            if round % 5 == 0 && round > 0 {
                if let Some(ref se) = self.skill_engine {
                    if let Ok(engine) = se.lock() {
                        let suggestions = engine.suggest_optimizations();
                        if suggestions.len() > 1 || !suggestions[0].starts_with("✅") {
                            let msg = format!("📊 进化建议:\n{}", suggestions.join("\n"));
                            self.lock_context()
                                .push_to_log(Message::new(crate::tui::Role::System, &msg));
                        }
                    }
                }
            }

            // 2b. 上下文折叠触发检查（D23 §2.6）
            //
            // 软 nudge（> nudge_ratio·窗口，默认 60%）：注入 system 消息列出可折叠
            // 范围，引导模型调 compress 工具自主折叠（每 3 轮最多一次，节流）。
            // 硬兜底（> hard_ratio·窗口，默认 90%）：自动折叠最老可折叠范围，
            // 复用现有子请求摘要路径（完整历史喂摘要器，超长分段多请求）。
            // 窗口与阈值来自 [context] 配置（原 CONTEXT_WINDOW=128000 硬编码已移除）。
            {
                // 锁内快照（短临界区，不跨 await）：估算 token 与可折叠范围
                let est_tokens;
                let ranges: Vec<(u64, u64, usize)>;
                {
                    let ctx = self.lock_context();
                    est_tokens = ctx.estimated_tokens();
                    // D23 §2.2 契约：可折叠范围（seq 区间 + 估算 token，
                    // 不含保护尾部、不与已有块重叠）
                    ranges = ctx.compressible_ranges();
                }

                // 硬兜底优先：超过 hard_ratio 且 needs_compress 判定可折叠
                // （D23 §2.6：现有 needs_compress/compress 保留为硬兜底实现）
                // 注意：needs_compress 结果先取出再进 if —— if 条件里的临时
                // MutexGuard 会活到整个 if 块结束（跨块内 await → future !Send
                // 且持锁跨 await 违反锁纪律）
                let hard_over = self.lock_context().needs_compress(window_tokens, hard_ratio);
                if hard_over {
                    tracing::info!(
                        "Context 达到 {}% 硬兜底阈值（估算 {} / {} tokens），自动折叠",
                        (hard_ratio * 100.0) as u32,
                        est_tokens,
                        window_tokens
                    );
                    self.sink
                        .on_chunk(&format!(
                            "⏳ 上下文接近窗口上限（{}/{} tokens，{}%），自动折叠历史…\n",
                            est_tokens,
                            window_tokens,
                            (hard_ratio * 100.0) as u32
                        ))
                        .await;

                    // 锁内取全量历史文本（D23 修复：去掉原 500 字符截断，
                    // 完整内容喂摘要器），guard 随语句结束释放，再走子请求
                    let history_items: Vec<String> = self
                        .lock_context()
                        .get_messages()
                        .iter()
                        .skip(1) // 首条为冻结的 system 前缀消息
                        .map(|m| {
                            let role_label = match m.role.as_str() {
                                "user" => "用户",
                                "assistant" => "AI",
                                // 工具结果消息（role=tool）
                                "tool" => "工具",
                                _ => "系统",
                            };
                            format!("{role_label}: {}", m.content)
                        })
                        .collect();

                    // 分段摘要：超长历史切 N 段各摘要后合并（await，此时不持锁）
                    let summary = self.summarize_history_segments(&history_items).await;

                    // 折叠执行（联调点，见方法注释）
                    self.execute_hard_fold(
                        window_tokens,
                        hard_ratio,
                        compress_ratio,
                        &ranges,
                        summary.clone(),
                    )
                    .await;

                    // 归档到 data_root/compressions/（可移动），不写到 CWD
                    let (msg_count, ctx_len) = {
                        let ctx = self.lock_context();
                        (ctx.scratch_count(), ctx.prefix_len() + ctx.log_len())
                    };
                    let session_id = self
                        .session_debug
                        .as_ref()
                        .and_then(|d| d.lock().ok())
                        .map(|d| d.session_id.clone())
                        .unwrap_or_else(|| "unknown".into());
                    let archive_root =
                        crate::core::PathManager::detect().data_root().to_path_buf();
                    crate::core::archive_compression(
                        &archive_root,
                        &session_id,
                        round,
                        msg_count,
                        ctx_len / 2,
                        &summary,
                    );
                } else if est_tokens > fold_threshold(window_tokens, nudge_ratio)
                    && nudge_due(self.last_nudge_round, self.round_counter)
                    && !ranges.is_empty()
                {
                    // 软 nudge：仅注入引导消息（模型自主决定是否调 compress 工具）
                    let nudge = build_nudge_message(est_tokens, window_tokens, &ranges);
                    tracing::info!(
                        "Context 达到 {}% 软 nudge 阈值（估算 {}/{} tokens），注入折叠引导",
                        (nudge_ratio * 100.0) as u32,
                        est_tokens,
                        window_tokens
                    );
                    self.lock_context()
                        .push_to_log(Message::new(crate::tui::Role::System, &nudge));
                    self.last_nudge_round = Some(self.round_counter);
                }
            }

            let messages: Vec<ApiMessage> = self.lock_context().get_messages();

            // 3. 调用 API（先发送 typing 状态）
            self.sink.on_typing().await;

            // P0: 流式调用 + P1: 动态工具筛选
            let selection =
                select_tools_with(self.dispatcher.as_ref().map(|d| d.registry()), user_msg);
            // 每轮把筛选结果显示一行（与上次相同则跳过，避免迭代内刷屏）
            let hint = selection.hint();
            if self.last_tool_hint.as_deref() != Some(hint.as_str()) {
                self.sink.on_status(&hint).await;
                self.last_tool_hint = Some(hint);
            }
            let request = ChatRequest {
                model: self.transport.model_name().to_string(),
                messages,
                stream: true, // P0: 流式
                max_tokens: Some(4096),
                temperature: None,
                tools: Some(selection.tools), // P1: 动态筛选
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
                // 1.8：流式接收期间可被取消——中止底层请求并结束本轮
                let recv = tokio::select! {
                    ev = tokio::time::timeout(Duration::from_secs(120), rx.recv()) => Some(ev),
                    _ = wait_cancelled(self.cancel_rx.clone()) => None,
                };
                let Some(recv) = recv else {
                    tracing::info!("用户在流式接收期间取消本轮");
                    stream_task.abort();
                    self.sink.on_done().await;
                    return;
                };
                match recv {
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
                        // D23 §2.7：usage 回填（锁内快速纯内存操作：滚动窗口记账
                        // 最近 20 条 + bytes→token 比率 EMA 校准，不阻塞流循环）
                        self.lock_context().record_usage(
                            usage.prompt_tokens as u64,
                            usage.prompt_cache_hit_tokens as u64,
                            usage.prompt_cache_miss_tokens as u64,
                            usage.completion_tokens as u64,
                        );
                        self.sink.on_usage(&usage).await;
                    }
                    Ok(Some(crate::api::ApiEvent::ProviderMeta(_))) => {}
                    Ok(Some(crate::api::ApiEvent::Balance(_))) => {}
                    Ok(Some(crate::api::ApiEvent::Status(text))) => {
                        // P4 可见性：pool/session 中间状态（重试/空响应等）转发 sink 上屏
                        self.sink.on_status(&text).await;
                    }
                    Ok(Some(crate::api::ApiEvent::ToolResult { .. })) => {
                        // transport 层不发 ToolResult（由 TuiSink 在工具执行完成后
                        // 直发 TUI）；此臂仅为 match 穷尽性服务
                    }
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

            tracing::debug!("Context 消息数: {}", self.lock_context().scratch_count());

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
                        self.lock_context().push_to_log(Message::new(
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
                        self.lock_context()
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
                    // （D23：Arc<Mutex> 后经 lock_context 短临界区写入，
                    // dispatch await 前锁已释放——工具内经全局句柄 lock 不会死锁）
                    // 1.8：取消已到达时不落 assistant(tool_calls)，避免悬挂 tool_call_id
                    if self.cancel_requested() {
                        tracing::info!("工具调用前已取消，跳过本轮工具执行");
                        self.sink.on_done().await;
                        return;
                    }
                    self.lock_context().push_to_log(Message::assistant_with_tool_calls(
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
                    // D26 P2：把本会话的 workspace + Context 绑定到工具执行
                    // 任务（dispatcher 会为并行子任务复制该作用域）。
                    // 1.8：工具执行期间可取消——丢弃 dispatch future（JoinSet 随
                    // 之 abort，信号量许可由子任务 guard 释放），并给每个调用补
                    // 一条 tool 结果，保证 tool_call_id 仍有配对。
                    let dispatch_fut = crate::core::with_session_scope(
                        self.session_scope(),
                        dispatcher.dispatch(calls_to_dispatch),
                    );
                    let results = tokio::select! {
                        results = dispatch_fut => results,
                        _ = wait_cancelled(self.cancel_rx.clone()) => {
                            tracing::info!("工具执行期间取消本轮，剩余调用不再执行");
                            for tc in &tool_calls {
                                self.lock_context().push_to_log(Message::tool_result(
                                    &tc.id,
                                    &format!("工具「{}」已取消（用户中断）", tc.name),
                                ));
                            }
                            self.sink.on_done().await;
                            return;
                        }
                    };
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
                            self.lock_context().push_to_log(Message::tool_result(
                                &r.call_id,
                                &format!("工具「{}」执行完成:\n{}", r.name, output),
                            ));
                            continue;
                        }
                        if r.name == "skill_patch" || r.name == "skill_create" {
                            self.sink.on_chunk(&format!("\n🧬 {}\n", r.output)).await;
                            self.sink.on_done().await;
                            // 技能变更结果以标准 tool 结果消息进 context（原为 System 模拟）
                            self.lock_context()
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
                        self.lock_context()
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
                    // P4 可见性：空响应重试上屏（此前只写日志，用户只见 ⏳ 卡住）
                    self.sink
                        .on_status(&format!(
                            "⚠ 模型空响应（第 {}/2 次），自动重试中…",
                            empty_response_retries
                        ))
                        .await;
                    self.lock_context().push_to_log(Message::new(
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
                self.lock_context()
                    .push_to_log(Message::new(crate::tui::Role::Assistant, &final_text));
            }
            // 6a. 记忆写入
            if !final_text.is_empty() && !user_msg.is_empty() {
                if let Some(ref mem) = self.memory {
                    if let Ok(mut mem_lock) = mem.lock() {
                        let tags = vec!["auto", "conversation"];
                        match mem_lock.remember(
                            &format!("【问题】{}\n【回答】{}", user_msg, final_text),
                            &tags,
                            "rhermes",
                        ) {
                            Ok(id) => {
                                tracing::debug!("记忆已写入 (id={id})");
                                // 每 100 条自动落库做一次保留上限清理，防止
                                // SQLite/FTS 随会话无限膨胀；只清 auto 标签，
                                // 不动 memory 工具写入的长期记忆。
                                if id % 100 == 0 {
                                    if let Err(e) = mem_lock.prune_tagged_working("auto", 2000) {
                                        tracing::warn!("自动记忆清理失败: {e}");
                                    }
                                }
                            }
                            Err(e) => tracing::warn!("记忆写入失败: {e}"),
                        }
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

    // ------------------------------------------------------------------
    // D23 §2.6：硬兜底 — 分段摘要与折叠执行（联调点集中区）
    // ------------------------------------------------------------------

    /// 硬兜底摘要：完整历史（无截断）→ 分段 → 各段子请求摘要 → 合并
    ///
    /// 原 500 字符截断已去除（保真铁律）；超长历史按消息边界切段
    /// （单段 ≤ SUMMARIZE_SEGMENT_MAX_CHARS，单条超限消息整段保留不截断），
    /// 各段独立子请求摘要后，再发一次合并子请求产出单一 6 段结构文档
    /// （多段直接拼接会被 compress() 的 extract_section 只保留每段首节，丢信息）。
    ///
    /// 失败语义：单段失败以占位文本继续（其余段不受影响）；合并请求失败时
    /// 退化为分段摘要的直接拼接（有内容总比占位文本强）。全程不持 Context 锁。
    async fn summarize_history_segments(&self, history_items: &[String]) -> String {
        const SYS_PROMPT_SUMMARIZE: &str = "你是一个对话摘要助手。请将以下历史对话按 6 段结构总结，每段 1-2 行，用中文。如果某段无内容就写\"无\"。6 段为: Goal, Decisions & rationale, Files & code, Commands & outcomes, Errors & fixes, Pending & next step。只输出摘要，不要额外说明。";
        const SYS_PROMPT_MERGE: &str = "你是一个对话摘要助手。以下是一份长对话按时间顺序的分段摘要。请把它们合并、去重为一份统一的 6 段结构总结，每段 1-2 行，保留各段的关键信息（文件路径、决策、错误、待办）。6 段为: Goal, Decisions & rationale, Files & code, Commands & outcomes, Errors & fixes, Pending & next step。只输出摘要，不要额外说明。";

        let segments = pack_segments(history_items, SUMMARIZE_SEGMENT_MAX_CHARS);
        if segments.is_empty() {
            return String::new();
        }
        let model = self.transport.model_name();

        // 1. 各段子请求摘要（单段时即最终摘要，无需合并）
        let mut segment_summaries: Vec<String> = Vec::with_capacity(segments.len());
        for (i, seg) in segments.iter().enumerate() {
            let user_content = if segments.len() > 1 {
                format!("【第 {}/{} 段】\n{}", i + 1, segments.len(), seg)
            } else {
                seg.clone()
            };
            let req = Self::summarize_request(&model, SYS_PROMPT_SUMMARIZE, user_content);
            match self.transport.chat(req).await {
                Ok(resp) => {
                    let s = resp
                        .choices
                        .first()
                        .and_then(|c| c.message.content.as_ref())
                        .cloned()
                        .unwrap_or_else(|| format!("（第 {} 段摘要为空）", i + 1));
                    segment_summaries.push(s);
                }
                Err(e) => {
                    tracing::warn!("硬兜底第 {}/{} 段摘要失败: {e}", i + 1, segments.len());
                    segment_summaries.push(format!("（第 {} 段摘要失败: {e}）", i + 1));
                }
            }
        }
        if segment_summaries.len() == 1 {
            return segment_summaries.pop().unwrap_or_default();
        }

        // 2. 合并子请求 → 单一 6 段结构摘要
        let joined = segment_summaries.join("\n\n---\n\n");
        let req = Self::summarize_request(&model, SYS_PROMPT_MERGE, joined.clone());
        match self.transport.chat(req).await {
            Ok(resp) => resp
                .choices
                .first()
                .and_then(|c| c.message.content.as_ref())
                .cloned()
                .unwrap_or(joined),
            Err(e) => {
                tracing::warn!("硬兜底摘要合并失败（退化为分段拼接）: {e}");
                joined
            }
        }
    }

    /// 构建摘要子请求（非流式；D23 §2.6「复用现有子请求摘要路径」）
    fn summarize_request(model: &str, sys_prompt: &str, user_content: String) -> ChatRequest {
        ChatRequest {
            model: model.to_string(),
            messages: vec![
                ApiMessage {
                    role: "system".into(),
                    content: sys_prompt.into(),
                    tool_calls: None,
                    tool_call_id: None,
                },
                ApiMessage {
                    role: "user".into(),
                    content: user_content,
                    tool_calls: None,
                    tool_call_id: None,
                },
            ],
            stream: false,
            max_tokens: Some(1024),
            temperature: None,
            tools: None,
            reasoning_effort: None,
        }
    }

    /// 硬兜底折叠执行（D23 §2.6）
    ///
    /// 主路径：折叠**最老可折叠范围**（`compressible_ranges()` 首段）——
    /// 调 ctx-ledger 契约 API `fold_range`（内部处理 tool_call 配对吸附、
    /// 与已有块不重叠、保护尾校验），成功返回块 id，随后 sink 提示
    /// 「⏳ 已自动折叠 mXXXX–mXXXX → 块 bN」。
    ///
    /// 兼容回退：fold_range 失败（区间校验不过、恰好被并发折叠等）时走
    /// ctx-ledger 保留的 `compress()`（D23 2.6「现有 needs_compress/compress
    /// 保留为硬兜底实现」——内部同样基于 fold_range，自选最老段+尾部预算）。
    /// 自检阈值取 `compress_ratio.min(hard_ratio)`——用 compress_ratio 保留
    /// 原路径语义，取 min 保证外部触发（hard_ratio）后内部自检不可能否决
    /// 已决定的折叠。
    ///
    /// 锁纪律：fold_range/compress 均为同步锁内快速操作（无 await →
    /// 不跨 await 持锁）；sink.on_chunk 在锁释放后调用。
    async fn execute_hard_fold(
        &self,
        window_tokens: usize,
        hard_ratio: f64,
        compress_ratio: f64,
        ranges: &[(u64, u64, usize)],
        summary: String,
    ) {
        // 主路径：契约 fold_range 折叠最老可折叠段
        if let Some(&(from, to, _)) = ranges.first() {
            // 注意：fold_range 结果先取出再进 match —— match scrutinee 里的临时
            // MutexGuard 会活到整个 match 结束（跨 Ok 臂 on_chunk await →
            // future !Send 且持锁跨 await 违反锁纪律）
            let fold_result = self.lock_context().fold_range(from, to, summary.clone());
            match fold_result {
                Ok(block_id) => {
                    self.sink.on_chunk(&auto_fold_notice(from, to, &block_id)).await;
                    // S3：折叠成功 → on_compaction（摘要前 200 字符）。
                    // AcpSink 侧映射为 CompactionUpdate，TUI/通道 sink 默认空实现不受影响
                    let head: String = summary.chars().take(200).collect();
                    self.sink.on_compaction(&head).await;
                    return;
                }
                Err(e) => {
                    tracing::warn!(
                        "fold_range(m{from}–m{to}) 失败，退回兼容 compress 路径: {e}"
                    );
                }
            }
        }
        // 兼容回退：ctx-ledger 保留的一次式压缩（内部同样基于 fold_range）
        // compress() 无返回值：折叠是否发生以「最老可折叠范围是否位移」判定
        // （无 await 介入，entries 不会变化；范围变化即有新块落账）
        let range_before = self.lock_context().compressible_ranges().first().copied();
        // S3：摘要前 200 字符需在 compress 闭包 move 掉 summary 之前截取
        let summary_head: String = summary.chars().take(200).collect();
        let fold_ratio = compress_ratio.min(hard_ratio);
        self.lock_context()
            .compress(window_tokens, fold_ratio, |_| summary);
        let range_after = self.lock_context().compressible_ranges().first().copied();
        if range_before != range_after {
            self.sink
                .on_chunk("✅ 已自动折叠历史（硬兜底）\n")
                .await;
            // S3：兼容回退折叠成功 → on_compaction（摘要前 200 字符）
            self.sink.on_compaction(&summary_head).await;
        } else {
            // compress() 静默失败（区间校验不过/全部在保护尾内）时不能谎报成功
            tracing::warn!("硬兜底折叠未生效：compress() 未改变可折叠范围");
        }
    }
}

// ---------------------------------------------------------------------------
// D23 §2.6：上下文折叠触发辅助（纯函数，便于单测）
// ---------------------------------------------------------------------------

/// 触发阈值计算（token）：window * ratio
///
/// 与 `Context::needs_compress` 内部口径一致
/// （`(context_window as f64 * ratio) as usize`）
fn fold_threshold(window_tokens: usize, ratio: f64) -> usize {
    (window_tokens as f64 * ratio) as usize
}

/// 软 nudge 节流判定：距上次注入 ≥ NUDGE_THROTTLE_ROUNDS 轮才允许再注入
///
/// `last` = 上次注入时的会话级轮次计数（None = 从未注入过）
fn nudge_due(last: Option<u64>, current_round: u64) -> bool {
    match last {
        None => true,
        Some(l) => current_round.saturating_sub(l) >= NUDGE_THROTTLE_ROUNDS,
    }
}

/// 构建软 nudge 注入的 system 消息（D23 §2.6）
///
/// 内容 = 当前估算/窗口百分比 + 可折叠范围列表（seq 区间 + 估算 token）
/// + 引导语（引导模型调 compress 工具自主折叠）
fn build_nudge_message(est_tokens: usize, window_tokens: usize, ranges: &[(u64, u64, usize)]) -> String {
    let pct = if window_tokens == 0 {
        100
    } else {
        est_tokens * 100 / window_tokens
    };
    let mut msg = format!(
        "【上下文水位提示】当前估算 {est_tokens} / {window_tokens} tokens（约 {pct}%），已超过软阈值。\n"
    );
    if ranges.is_empty() {
        msg.push_str("当前没有可折叠的历史范围（近期消息受保护）。\n");
    } else {
        msg.push_str("可折叠范围（seq 区间 · 估算 token）：\n");
        for (from, to, tok) in ranges {
            msg.push_str(&format!("- m{from:05}–m{to:05} · ~{tok} tokens\n"));
        }
    }
    msg.push_str("建议对已消化范围调用 compress 工具，摘要遵循系统提示词的压缩哲学。");
    msg
}

/// 硬兜底折叠完成后的用户提示（D23 §2.6：折叠后 sink.on_chunk 提示）
fn auto_fold_notice(from_seq: u64, to_seq: u64, block_id: &str) -> String {
    format!("⏳ 已自动折叠 m{from_seq:05}–m{to_seq:05} → 块 {block_id}")
}

/// 摘要分段打包：把消息文本按 ≤max_chars 的段分组（在消息边界切分）
///
/// - 单条消息超限时整段保留（保真优先，不截断单条内容）
/// - 段内以 "\n---\n" 连接（与原 history_text 格式一致）
fn pack_segments(items: &[String], max_chars: usize) -> Vec<String> {
    let mut segments: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    for item in items {
        let l = item.len();
        if cur_len + l > max_chars && !cur.is_empty() {
            segments.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        cur.push_str(item);
        cur.push_str("\n---\n");
        cur_len += l + 5;
    }
    if !cur.is_empty() {
        segments.push(cur);
    }
    segments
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
///
/// `registry = None` 时回退到进程级注册表（`all_tool_defs()`）；
/// ACP 传入会话注册表（以 base 为 fallback），因此会话级 MCP 工具、
/// 以及 MCP 工具列表热刷新产生的增删都能进入本次请求。
/// P1 工具筛选结果（工具定义 + 本轮启用情况，供界面提示）
struct ToolSelection {
    tools: Vec<crate::api::ToolDef>,
    total: usize,
    active_groups: Vec<&'static str>,
}

impl ToolSelection {
    /// 界面提示行：「本轮工具 12/37（已启用：技能、网页）」
    fn hint(&self) -> String {
        if self.tools.len() == self.total {
            format!("本轮工具 {}/{}（全量下发）", self.tools.len(), self.total)
        } else if self.active_groups.is_empty() {
            format!("本轮工具 {}/{}（仅常驻工具）", self.tools.len(), self.total)
        } else {
            format!(
                "本轮工具 {}/{}（已启用：{}）",
                self.tools.len(),
                self.total,
                self.active_groups.join("、")
            )
        }
    }
}

fn select_tools_with(
    registry: Option<&crate::tools::ToolRegistry>,
    user_msg: &str,
) -> ToolSelection {
    let all = match registry {
        Some(registry) => crate::api::tools_from_registry(registry),
        None => crate::tools::all_tool_defs(),
    };
    let msg = user_msg.to_lowercase();
    // 分组与关键词只在 tools::TOOL_GROUPS 定义一次（/tools 与本文共用）
    let groups = crate::tools::active_tool_groups(&msg);
    let mut wanted: Vec<&str> = crate::tools::ALWAYS_ON_TOOLS.to_vec();
    for group in &groups {
        wanted.extend(group.tools.iter().copied());
    }
    let filtered: Vec<crate::api::ToolDef> = all
        .iter()
        .filter(|t| {
            let name = t.function.name.as_str();
            // MCP 远程工具 / 资源工具按 Server 配置整体保留：白名单无法预知
            // 其名称，漏发即等于模型不可见（热刷新后新工具也随之下发）。
            wanted.contains(&name) || name.starts_with("mcp__")
        })
        .cloned()
        .collect();
    let total = all.len();
    if filtered.len() >= 5 {
        tracing::debug!("工具筛选: {} → {} 个", total, filtered.len());
        ToolSelection {
            tools: filtered,
            total,
            active_groups: groups.iter().map(|g| g.label).collect(),
        }
    } else {
        ToolSelection {
            tools: all,
            total,
            active_groups: Vec::new(),
        }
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

// ---------------------------------------------------------------------------
// 测试：D23 §2.6 上下文折叠触发（P2/P3 会话层集成）
//
// - 纯函数级：阈值/节流/nudge 文案/折叠通知/分段打包/SessionConfig 映射
// - 集成级（MockTransport + MockSink）：软 nudge 注入与 3 轮节流、
//   硬兜底触发 fold_range（块 b1 + 通知 + 装配摘要）、record_usage 记账
// ---------------------------------------------------------------------------

#[cfg(test)]
mod context_fold_tests {
    use super::*;
    use crate::api::{ApiEvent, ChatResponse, Choice, ResponseMessage, Usage};
    use crate::provider::Transport;
    use tokio::sync::mpsc::UnboundedSender;

    // ---- 测试基建：Mock Transport / Mock Sink ----

    /// 可编程 Mock Transport：`chat` 返回固定摘要文本（供硬兜底子请求摘要），
    /// `chat_stream` 发 StreamChunk + Usage(带缓存字段) + Done
    struct MockTransport {
        chat_reply: String,
        stream_reply: String,
        chat_calls: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl Transport for MockTransport {
        async fn chat(
            &self,
            _req: ChatRequest,
        ) -> Result<ChatResponse, crate::api::ApiError> {
            *self.chat_calls.lock().unwrap() += 1;
            Ok(ChatResponse {
                id: "mock-chat".into(),
                choices: vec![Choice {
                    index: 0,
                    message: ResponseMessage {
                        role: "assistant".into(),
                        content: Some(self.chat_reply.clone()),
                        reasoning_content: None,
                        tool_calls: None,
                    },
                    finish_reason: Some("stop".into()),
                }],
                usage: None,
            })
        }

        async fn chat_stream(
            &self,
            _req: ChatRequest,
            tx: UnboundedSender<ApiEvent>,
        ) -> Result<(), crate::api::ApiError> {
            let _ = tx.send(ApiEvent::StreamChunk(self.stream_reply.clone()));
            // D23 §2.7：带缓存命中/未命中字段的 usage（验证 record_usage 接线）
            let _ = tx.send(ApiEvent::Usage(Usage {
                prompt_tokens: 100,
                completion_tokens: 10,
                total_tokens: 110,
                prompt_cache_hit_tokens: 40,
                prompt_cache_miss_tokens: 60,
                cached_tokens: None,
                reasoning_tokens: None,
            }));
            let _ = tx.send(ApiEvent::Done);
            Ok(())
        }

        async fn get_balance(&self) -> Result<f64, crate::api::ApiError> {
            Ok(0.0)
        }

        fn model_name(&self) -> String {
            "mock-model".into()
        }
    }

    /// 收集型 Mock Sink：记录 chunk 文本（验证硬兜底通知）
    struct MockSink {
        chunks: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::agent::event_sink::EventSink for MockSink {
        async fn on_chunk(&self, text: &str) {
            self.chunks.lock().unwrap().push(text.to_string());
        }
        async fn on_tool_calls(&self, _calls: &[crate::api::ToolCallData]) {}
        async fn on_tool_result(&self, _name: &str, _output: &str, _duration_ms: u64, _success: bool) {}
        async fn on_done(&self) {}
        async fn on_error(&self, _error: &str) {}
    }

    /// 构建测试会话（无 dispatcher/memory/skill/debug；护栏关闭避免修复依赖）
    fn make_session(
        session_id: &str,
        window_tokens: usize,
        nudge_ratio: f64,
        hard_ratio: f64,
    ) -> (AgentSession, Arc<MockTransport>, Arc<MockSink>) {
        let transport = Arc::new(MockTransport {
            chat_reply: "## Goal\n- 硬兜底摘要测试\n## Decisions\n- 无\n## Files\n- 无\n## Commands\n- 无\n## Errors\n- 无\n## Pending\n- 无".into(),
            stream_reply: "好的".into(),
            chat_calls: Mutex::new(0),
        });
        let sink = Arc::new(MockSink {
            chunks: Mutex::new(Vec::new()),
        });
        let config = SessionConfig {
            max_rounds: 8,
            compress_ratio: 0.8,
            creation_nudge_interval: 15,
            memory_nudge_interval: 10,
            tool_result_max_chars: 1000,
            guardrails_enabled: false,
            guardrails_max_retries: 3,
            guardrails_storm_window_secs: 60,
            guardrails_storm_max_repeats: 3,
            window_tokens,
            nudge_ratio,
            hard_ratio,
        };
        let session = AgentSession::new(
            session_id.to_string(),
            "你是测试助手".to_string(),
            None,
            None,
            None,
            transport.clone(),
            sink.clone(),
            config,
            None,
        );
        (session, transport, sink)
    }

    // ---- 纯函数级 ----

    /// 阈值口径与 Context::needs_compress 一致（window * ratio）
    #[test]
    fn test_fold_threshold() {
        assert_eq!(fold_threshold(128000, 0.6), 76800);
        assert_eq!(fold_threshold(128000, 0.9), 115200);
        assert_eq!(fold_threshold(128000, 0.0), 0);
        assert_eq!(fold_threshold(0, 0.9), 0);
    }

    /// 软 nudge 节流：每 3 轮最多一次（None=从未注入 → 允许）
    #[test]
    fn test_nudge_due_throttle() {
        assert!(nudge_due(None, 1));
        assert!(!nudge_due(Some(1), 2)); // 差 1 轮 → 节流
        assert!(!nudge_due(Some(1), 3)); // 差 2 轮 → 节流
        assert!(nudge_due(Some(1), 4)); // 差 3 轮 → 允许
        assert!(!nudge_due(Some(4), 6));
        assert!(nudge_due(Some(4), 7));
        assert!(nudge_due(Some(10), 13));
    }

    /// nudge 文案：水位百分比 + 可折叠范围（seq 区间 · 估算 token）+ 引导语
    #[test]
    fn test_build_nudge_message() {
        let msg = build_nudge_message(80000, 128000, &[(3, 10, 4200)]);
        assert!(msg.contains("【上下文水位提示】"));
        assert!(msg.contains("80000 / 128000"));
        assert!(msg.contains("62%")); // 80000*100/128000 整数除
        assert!(msg.contains("m00003–m00010"));
        assert!(msg.contains("~4200 tokens"));
        assert!(msg.contains("compress 工具"));
        assert!(msg.contains("压缩哲学"));
        // 空范围分支（近期消息受保护）
        let empty = build_nudge_message(90000, 128000, &[]);
        assert!(empty.contains("没有可折叠的历史范围"));
        // 零窗口保护（不 panic）
        let _ = build_nudge_message(10, 0, &[]);
    }

    /// 硬兜底折叠通知格式（lead 契约原文）
    #[test]
    fn test_auto_fold_notice_format() {
        assert_eq!(
            auto_fold_notice(3, 10, "b1"),
            "⏳ 已自动折叠 m00003–m00010 → 块 b1"
        );
    }

    /// 分段打包：消息边界切分 / 单条超限整段保留 / 空输入
    #[test]
    fn test_pack_segments() {
        // 空输入 → 无段
        assert!(pack_segments(&[], 100).is_empty());

        // 单条超限 → 整段保留（保真优先，不截断）
        let big = vec!["很长的单条消息内容".repeat(50)];
        let segs = pack_segments(&big, 10);
        assert_eq!(segs.len(), 1);
        assert!(segs[0].contains("很长的单条消息内容"));

        // 多条小消息 → 在边界切分；所有原文完整保留在拼接结果中
        let items: Vec<String> = (0..10).map(|i| format!("msg-{i}-{}", "x".repeat(30))).collect();
        let segs = pack_segments(&items, 100);
        assert!(segs.len() >= 2, "应至少切成 2 段");
        let joined = segs.join("");
        for it in &items {
            assert!(joined.contains(it.as_str()), "消息原文不得被截断");
        }
    }

    /// P1：BCP 四工具必须随请求下发，否则软 nudge 引导调用时模型看不到定义
    #[test]
    fn test_select_tools_includes_bcp_tools() {
        let names: Vec<String> = select_tools_with(None, "随便聊聊")
            .tools
            .iter()
            .map(|t| t.function.name.clone())
            .collect();
        for required in ["compress", "decompress", "search_context", "bcp_status"] {
            assert!(
                names.iter().any(|n| n == required),
                "select_tools 缺少 {required}: {names:?}"
            );
        }
        assert!(names.iter().any(|n| n == "read_file"));
    }

    /// 1.9：筛选提示与实际下发的工具一致
    #[test]
    fn test_tool_selection_hint_reports_groups() {
        let plain = select_tools_with(None, "随便聊聊");
        assert!(plain.active_groups.is_empty());
        assert!(plain.hint().contains("仅常驻工具"), "{}", plain.hint());
        assert!(plain.tools.len() < plain.total);

        let sheet = select_tools_with(None, "帮我把这份数据整理成表");
        assert!(
            sheet.tools.iter().any(|t| t.function.name == "write_excel"),
            "命中关键词后应下发 Excel 工具"
        );
        assert!(sheet.hint().contains("已启用：Excel"), "{}", sheet.hint());
    }

    /// 会话注册表中的 MCP 工具（含热刷新新增、资源工具）必须随请求下发；
    /// 白名单外的普通内置工具仍应被过滤（保持 P1 的省 token 语义）
    struct McpNamedTool(&'static str);

    #[async_trait::async_trait]
    impl crate::tools::Tool for McpNamedTool {
        fn name(&self) -> String {
            self.0.to_string()
        }
        fn description(&self) -> String {
            "mcp tool".into()
        }
        fn parallel_safe(&self) -> bool {
            true
        }
        fn parameters(&self) -> Vec<crate::tools::ParamDef> {
            Vec::new()
        }
        async fn execute(
            &self,
            _args: serde_json::Value,
        ) -> Result<String, crate::tools::ToolError> {
            Ok(String::new())
        }
    }

    #[test]
    fn test_select_tools_with_includes_mcp_tools() {
        let registry = crate::tools::builtin_registry(&crate::core::Config::default());
        registry.upsert(Arc::new(McpNamedTool("mcp__srv__alpha")));
        registry.upsert(Arc::new(McpNamedTool("mcp__srv__list_resources")));

        let names: Vec<String> = select_tools_with(Some(&registry), "随便聊聊")
            .tools
            .iter()
            .map(|t| t.function.name.clone())
            .collect();
        assert!(names.iter().any(|n| n == "mcp__srv__alpha"));
        assert!(names.iter().any(|n| n == "mcp__srv__list_resources"));
        assert!(names.iter().any(|n| n == "read_file"));
        // skill_list 属白名单外（消息未提“技能”），应仍被过滤
        assert!(!names.iter().any(|n| n == "skill_list"));
    }

    // ---- ACP session/load：历史回灌 ----

    /// seed_history：User/Assistant 按原序进入请求流，System 与空白文本跳过
    #[test]
    fn test_seed_history_filters_and_orders() {
        let (mut session, _transport, _sink) = make_session("test-seed", 128_000, 0.6, 0.9);
        let history = vec![
            crate::tui::Message::user("第一问"),
            crate::tui::Message::assistant("第一答"),
            crate::tui::Message::system("内部提示词"),
            crate::tui::Message::user("   "),
            crate::tui::Message::user("第二问"),
        ];
        assert_eq!(session.seed_history(&history), 3, "System/空白文本不计入");
        let msgs = session.lock_context().messages();
        let pairs: Vec<(crate::tui::Role, &str)> = msgs
            .iter()
            .map(|m| (m.role.clone(), m.content.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (crate::tui::Role::User, "第一问"),
                (crate::tui::Role::Assistant, "第一答"),
                (crate::tui::Role::User, "第二问"),
            ]
        );
    }

    /// seed_history：空历史返回 0，不污染 Context
    #[test]
    fn test_seed_history_empty() {
        let (mut session, _transport, _sink) = make_session("test-seed-empty", 128_000, 0.6, 0.9);
        assert_eq!(session.seed_history(&[]), 0);
        assert!(session.lock_context().messages().is_empty());
    }

    /// SessionConfig 从 [context] 节映射（默认值）
    #[test]
    fn test_session_config_context_defaults() {
        let sc = SessionConfig::from_config(&crate::core::Config::default());
        assert_eq!(sc.window_tokens, 128000);
        assert!((sc.compress_ratio - 0.8).abs() < 1e-9);
        assert!((sc.nudge_ratio - 0.6).abs() < 1e-9);
        assert!((sc.hard_ratio - 0.9).abs() < 1e-9);
    }

    /// SessionConfig 从 [context] 节映射（自定义覆盖）
    #[test]
    fn test_session_config_context_overrides() {
        let mut cfg = crate::core::Config::default();
        cfg.context = crate::core::ContextConfig {
            window_tokens: 64000,
            compress_ratio: 0.7,
            nudge_ratio: 0.5,
            hard_ratio: 0.85,
        };
        let sc = SessionConfig::from_config(&cfg);
        assert_eq!(sc.window_tokens, 64000);
        assert!((sc.compress_ratio - 0.7).abs() < 1e-9);
        assert!((sc.nudge_ratio - 0.5).abs() < 1e-9);
        assert!((sc.hard_ratio - 0.85).abs() < 1e-9);
    }

    // ---- 集成级（MockTransport + MockSink） ----

    /// 软 nudge：水位超 60% 注入引导消息；4 轮恰好 2 次（第 1、4 轮），
    /// 硬兜底不触发（水位 < 90%）
    #[tokio::test]
    async fn test_soft_nudge_injection_and_throttle() {
        let (mut session, _transport, sink) =
            make_session("test-soft-nudge", usize::MAX, 0.6, 0.9);

        // 灌 4 条 ~1000 字节消息抬高水位（entries>2 保证 compressible_ranges 非空）
        for i in 0..4 {
            session.lock_context().push_to_log(Message::new(
                crate::tui::Role::User,
                &format!("背景消息{i}-{}", "x".repeat(1000)),
            ));
        }

        // 动态定窗口（prefix 含 bcp 压缩哲学节，大小随文案变化，不可写死）：
        //   0.6×window = 0.9×est_base < est_base（稳定触发 nudge）
        //   0.9×window = 1.35×est_base > est_base + 增长（2 次 nudge + 4 轮
        //   对话的 est 增量 ~400 token，不触发硬兜底）
        let est_base = session.lock_context().estimated_tokens();
        assert!(est_base > 1800, "基线水位应含 4KB 历史消息");
        session.config.window_tokens = (est_base as f64 * 1.5) as usize;

        for i in 0..4 {
            session.handle_message(&format!("第{i}条消息")).await;
        }

        // nudge 恰好 2 次（round_counter 1 与 4；2、3 轮被节流）
        let nudge_count = session
            .lock_context()
            .messages()
            .iter()
            .filter(|m| m.content.contains("【上下文水位提示】"))
            .count();
        assert_eq!(nudge_count, 2, "4 轮应注入 2 次 nudge（每 3 轮最多一次）");

        // 硬兜底未触发：无折叠块、sink 无折叠通知
        let status = session.lock_context().fold_status();
        assert!(status.contains("折叠块: 0"), "不应触发硬兜底:\n{status}");
        let chunks = sink.chunks.lock().unwrap().join("");
        assert!(!chunks.contains("已自动折叠"));
        assert!(!chunks.contains("上下文接近窗口上限"));

        // 清理全局句柄（避免并行测试互踩，见 new() 注释）
        crate::core::clear_global_context();
    }

    /// 硬兜底：水位超 90% → 子请求摘要（完整历史无截断）→ fold_range
    /// 折叠最老范围 → 块 b1 + sink 通知；record_usage 经 Usage 事件记账
    #[tokio::test]
    async fn test_hard_fold_triggers_fold_range_and_notice() {
        let (mut session, transport, sink) = make_session("test-hard-fold", 1000, 0.6, 0.9);

        // 灌 3 条大消息：est 远超 90%×1000 且 entries>2（含保护尾校验前提）
        for i in 0..3 {
            session.lock_context().push_to_log(Message::new(
                crate::tui::Role::User,
                &format!("历史消息{i}-{}", "x".repeat(2000)),
            ));
        }

        session.handle_message("继续").await;

        let chunks = sink.chunks.lock().unwrap().join("");
        assert!(
            chunks.contains("上下文接近窗口上限"),
            "应提示接近窗口上限，实际 chunks:\n{chunks}"
        );
        assert!(
            chunks.contains("已自动折叠") && chunks.contains("块 b1"),
            "应输出自动折叠通知（m 区间 → 块 b1），实际 chunks:\n{chunks}"
        );

        // 摘要子请求路径被复用（完整历史喂摘要器，非流式 chat）
        assert!(
            *transport.chat_calls.lock().unwrap() >= 1,
            "硬兜底应走 transport.chat 子请求摘要"
        );

        // 折叠块已建；record_usage 已记账（Usage 事件 → hit/miss）
        let status = session.lock_context().fold_status();
        assert!(status.contains("折叠块: 1"), "fold_status:\n{status}");
        assert!(
            status.contains("hit 40 / miss 60"),
            "record_usage 应记录缓存命中/未命中:\n{status}"
        );

        // 装配消息含块摘要（D23 §2.4 格式「【折叠摘要 b1 m…–m…】」）
        let assembled = session.lock_context().get_messages();
        assert!(
            assembled
                .iter()
                .any(|m| m.content.contains("折叠摘要 b1")),
            "装配应包含块 b1 摘要消息"
        );

        crate::core::clear_global_context();
    }

    /// D26 P2：两个会话的 BCP 工具各自命中自己的 Context
    ///
    /// 会话 B 后创建、全局回退句柄已指向 B；A 的 compress/bcp_status
    /// 仍必须通过 task-local 作用域操作 A 的账本，不能被 B 覆盖。
    #[tokio::test]
    async fn test_session_scope_isolates_bcp_context() {
        use crate::core::with_session_scope;
        use crate::tools::Tool;

        let (a, _, _) = make_session("scope-bcp-a", 128000, 0.8, 0.9);
        let (b, _, _) = make_session("scope-bcp-b", 128000, 0.8, 0.9);

        // A：6 条消息，可供 compress；B：仅 1 条
        for i in 0..6 {
            a.lock_context().push_to_log(Message::new(
                crate::tui::Role::User,
                format!("A 会话历史 {i}"),
            ));
        }
        b.lock_context()
            .push_to_log(Message::new(crate::tui::Role::User, "B 会话唯一历史"));

        // 通过 A 的作用域调用 compress（经过 bcp 工具的 with_ctx）
        let summary = format!(
            "会话 A 专属摘要: 目标、决策、文件路径与行号、错误原文、开放事项均已记录。{}",
            "补充细节。".repeat(10)
        );
        let compressed = with_session_scope(a.session_scope(), async {
            crate::tools::BcpCompress
                .execute(serde_json::json!({
                    "from_seq": 1,
                    "to_seq": 2,
                    "content": summary,
                }))
                .await
        })
        .await;
        assert!(compressed.is_ok(), "A 的 compress 应成功: {compressed:?}");

        // A 的状态：1 个折叠块；B 的状态：0 个
        let status_a = with_session_scope(a.session_scope(), async {
            crate::tools::BcpStatus.execute(serde_json::json!({})).await
        })
        .await
        .expect("A 的 bcp_status 应成功");
        let status_b = with_session_scope(b.session_scope(), async {
            crate::tools::BcpStatus.execute(serde_json::json!({})).await
        })
        .await
        .expect("B 的 bcp_status 应成功");

        assert!(
            status_a.contains("折叠块: 1"),
            "A 应看到自己的折叠块:\n{status_a}"
        );
        assert!(
            status_b.contains("折叠块: 0"),
            "B 不应看到 A 的折叠块:\n{status_b}"
        );
        assert!(
            status_b.contains("未折叠条目: 1"),
            "B 应只有自己的 1 条历史:\n{status_b}"
        );

        crate::core::clear_global_context();
    }
}

// ---------------------------------------------------------------------------
// 测试：1.8 中断当前轮（CancelSignal 协作式取消）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod cancel_tests {
    use super::*;
    use crate::api::{ApiError, ApiEvent, ChatResponse, Choice, ResponseMessage};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc::UnboundedSender;

    /// 首次 chat_stream 挂起不返回（模拟长回答），之后正常返回：
    /// 既用于验证取消能及时退出，也用于验证取消后可立即开始下一轮
    struct HangingTransport {
        streams: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Transport for HangingTransport {
        async fn chat(&self, _req: ChatRequest) -> Result<ChatResponse, ApiError> {
            Ok(ChatResponse {
                id: "mock-chat".into(),
                choices: vec![Choice {
                    index: 0,
                    message: ResponseMessage {
                        role: "assistant".into(),
                        content: Some("摘要".into()),
                        reasoning_content: None,
                        tool_calls: None,
                    },
                    finish_reason: Some("stop".into()),
                }],
                usage: None,
            })
        }

        async fn chat_stream(
            &self,
            _req: ChatRequest,
            tx: UnboundedSender<ApiEvent>,
        ) -> Result<(), ApiError> {
            if self.streams.fetch_add(1, Ordering::SeqCst) == 0 {
                // 一直挂起，直到取消时 stream_task 被 abort
                std::future::pending::<()>().await;
            }
            let _ = tx.send(ApiEvent::StreamChunk("好的".into()));
            let _ = tx.send(ApiEvent::Done);
            Ok(())
        }

        async fn get_balance(&self) -> Result<f64, ApiError> {
            Ok(0.0)
        }

        fn model_name(&self) -> String {
            "hang-model".into()
        }
    }

    /// 记录 on_done / on_chunk，便于断言取消路径
    struct RecordingSink {
        chunks: Mutex<Vec<String>>,
        done: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl EventSink for RecordingSink {
        async fn on_chunk(&self, text: &str) {
            self.chunks.lock().unwrap().push(text.to_string());
        }
        async fn on_tool_calls(&self, _calls: &[ToolCallData]) {}
        async fn on_tool_result(
            &self,
            _name: &str,
            _output: &str,
            _duration_ms: u64,
            _success: bool,
        ) {
        }
        async fn on_done(&self) {
            self.done.fetch_add(1, Ordering::SeqCst);
        }
        async fn on_error(&self, _error: &str) {}
    }

    fn make_cancelable_session() -> (AgentSession, Arc<RecordingSink>) {
        let transport = Arc::new(HangingTransport {
            streams: AtomicUsize::new(0),
        });
        let sink = Arc::new(RecordingSink {
            chunks: Mutex::new(Vec::new()),
            done: AtomicUsize::new(0),
        });
        let config = SessionConfig {
            max_rounds: 8,
            compress_ratio: 0.8,
            creation_nudge_interval: 15,
            memory_nudge_interval: 10,
            tool_result_max_chars: 1000,
            guardrails_enabled: false,
            guardrails_max_retries: 3,
            guardrails_storm_window_secs: 60,
            guardrails_storm_max_repeats: 3,
            window_tokens: 128000,
            nudge_ratio: 0.6,
            hard_ratio: 0.9,
        };
        let session = AgentSession::new(
            "cancel-test".to_string(),
            "你是测试助手".to_string(),
            None,
            None,
            None,
            transport,
            sink.clone(),
            config,
            None,
        );
        (session, sink)
    }

    /// 流式等待期间取消：本轮立即结束、回调 on_done、不留下半截 assistant 回复
    #[tokio::test]
    async fn test_cancel_during_stream_returns_without_assistant_message() {
        let (mut session, sink) = make_cancelable_session();
        let signal = CancelSignal::new();
        session.attach_cancel(signal.subscribe());

        let handle = tokio::spawn(async move {
            session.handle_message("讲个超长故事").await;
            session
        });
        // 等会话进入流式等待
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!handle.is_finished(), "取消前应仍在等待模型输出");

        signal.cancel();
        let session = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("取消后本轮应立即结束")
            .expect("会话任务不应 panic");

        assert_eq!(sink.done.load(Ordering::SeqCst), 1, "取消后应回调 on_done");
        assert!(sink.chunks.lock().unwrap().is_empty());
        let messages = session.lock_context().get_messages();
        assert!(
            !messages.iter().any(|m| m.role == "assistant"),
            "取消后不应留下 assistant 消息: {messages:?}"
        );
    }

    /// 取消并复位后可立即发送下一条消息（输入框恢复可用）
    #[tokio::test]
    async fn test_cancel_then_next_message_works() {
        let (mut session, sink) = make_cancelable_session();
        let signal = CancelSignal::new();
        session.attach_cancel(signal.subscribe());

        let handle = tokio::spawn(async move {
            session.handle_message("第一条").await;
            session
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        signal.cancel();
        let mut session = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("取消后本轮应立即结束")
            .expect("会话任务不应 panic");

        // 与 Router::dispatch 一致：新一轮开始前复位信号
        signal.reset();
        tokio::time::timeout(Duration::from_secs(5), session.handle_message("第二条"))
            .await
            .expect("取消后应能立即开始下一轮");

        assert!(
            sink.chunks
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains("好的")),
            "下一轮应正常收到模型输出"
        );
        let messages = session.lock_context().get_messages();
        assert!(
            messages
                .iter()
                .any(|m| m.role == "assistant" && m.content.contains("好的")),
            "下一轮应正常写入 assistant 回复: {messages:?}"
        );
    }
}
