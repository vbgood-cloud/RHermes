//! TUI 模块测试：自 mod.rs 的 `mod tests` 机械拆出（测试内容零改动，仅调整 import 与缩进）。

use super::*;
use crate::api::Usage;
use crate::tools::ToolDispatcher;
use crate::tools::ToolRegistry;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::CellWidth;
use ratatui::style::Color;

fn test_dispatcher() -> ToolDispatcher {
    ToolDispatcher::new(ToolRegistry::new())
}

/// 提取整个 Buffer 的文本（跳过双宽 CJK 续格：被 reset 成 " "，按 ratatui Debug 的
/// skip 步进逻辑跳过），用于渲染冒烟断言。
fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
    let width = buffer.area.width as usize;
    let mut out = String::new();
    for row in buffer.content.chunks(width) {
        let mut skip: u16 = 0;
        for c in row {
            if skip == 0 {
                out.push_str(c.symbol());
            }
            skip = std::cmp::max(skip, c.cell_width()).saturating_sub(1);
        }
        out.push('\n');
    }
    out
}

#[test]
fn test_app_new_creates_welcome_messages() {
    let app = App::new(
        "portable",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    assert!(!app.messages.is_empty());
    assert!(app.messages[0].content.contains("RHermes v"));
    assert!(app.messages[0].content.contains("portable"));
}

#[test]
fn test_app_initial_state() {
    let app = App::new(
        "portable",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    assert!(!app.should_quit);
    assert!(!app.running);
    assert!(app.composer.is_empty());
    assert_eq!((app.composer.row(), app.composer.col()), (0, 0));
    assert_eq!(app.scroll_offset, 0);
}

#[test]
fn test_stats_update_from_usage() {
    let mut stats = Stats::default();
    let usage = Usage {
        prompt_tokens: 1000,
        completion_tokens: 100,
        total_tokens: 1100,
        prompt_cache_hit_tokens: 800,
        prompt_cache_miss_tokens: 200,
        cached_tokens: None,
        reasoning_tokens: None,
    };

    stats.update_from_usage(&usage, None);
    assert!(stats.round_cost_cny > 0.0);
    assert!(stats.round_cost_cny < 10.0); // 合理的成本
    assert_eq!(stats.total_cost_cny, stats.round_cost_cny);
    assert!((stats.cache_hit_rate - 80.0).abs() < 0.01); // 800/1000 = 80%
}

/// 3.3：配置了单价的模型按配置计算
#[test]
fn test_stats_uses_configured_model_price() {
    let mut stats = Stats::default(); // model = deepseek-v4-flash
    let mut pricing = crate::core::PricingConfig::default();
    pricing.models.insert(
        "deepseek-v4-flash".into(),
        crate::core::ModelPrice {
            input: 2.0,
            cache_hit: 0.5,
            output: 8.0,
        },
    );
    let usage = Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        total_tokens: 2_000_000,
        prompt_cache_hit_tokens: 0,
        prompt_cache_miss_tokens: 1_000_000,
        cached_tokens: None,
        reasoning_tokens: None,
    };

    stats.update_from_usage(&usage, Some(&pricing));
    // 输入 1M × 2.0 + 输出 1M × 8.0 = 10 元
    assert!((stats.round_cost_cny - 10.0).abs() < 1e-9);
}

/// 3.3：未配置的模型回落到内置常量（输入 1.08 / 输出 4.32）
#[test]
fn test_stats_falls_back_to_default_price() {
    let mut stats = Stats::default();
    stats.model = "unknown-model".into();
    let pricing = crate::core::PricingConfig::default();
    let usage = Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        total_tokens: 2_000_000,
        prompt_cache_hit_tokens: 0,
        prompt_cache_miss_tokens: 1_000_000,
        cached_tokens: None,
        reasoning_tokens: None,
    };

    stats.update_from_usage(&usage, Some(&pricing));
    assert!((stats.round_cost_cny - (1.08 + 4.32)).abs() < 1e-9);
}

/// 3.3：缓存命中的输入 token 按缓存价计算
#[test]
fn test_stats_cache_hit_uses_cache_price() {
    let mut stats = Stats::default();
    let mut pricing = crate::core::PricingConfig::default();
    pricing.models.insert(
        "deepseek-v4-flash".into(),
        crate::core::ModelPrice {
            input: 3.0,
            cache_hit: 0.3,
            output: 0.0,
        },
    );
    let usage = Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 0,
        total_tokens: 1_000_000,
        prompt_cache_hit_tokens: 800_000,
        prompt_cache_miss_tokens: 200_000,
        cached_tokens: None,
        reasoning_tokens: None,
    };

    stats.update_from_usage(&usage, Some(&pricing));
    // 未命中 0.2M × 3.0 + 命中 0.8M × 0.3 = 0.6 + 0.24 = 0.84 元
    assert!((stats.round_cost_cny - 0.84).abs() < 1e-9);
}

/// 3.3：状态栏费用标注「估算」
#[test]
fn test_stats_bar_marks_cost_as_estimate() {
    use ratatui::backend::TestBackend;
    let mut app = test_app();
    app.stats.round_cost_cny = 0.01;
    app.stats.total_cost_cny = 0.02;
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("估算"), "费用应标注为估算: {text}");
}

#[test]
fn test_stats_cache_rate_zero_when_no_cache_data() {
    let mut stats = Stats::default();
    let usage = Usage {
        prompt_tokens: 100,
        completion_tokens: 10,
        total_tokens: 110,
        prompt_cache_hit_tokens: 0,
        prompt_cache_miss_tokens: 0,
        cached_tokens: None,
        reasoning_tokens: None,
    };

    stats.update_from_usage(&usage, None);
    assert_eq!(stats.cache_hit_rate, 0.0);
}

#[test]
fn test_handle_key_enter_without_api() {
    let mut app = App::new(
        "test",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    app.composer.set_text("hello");

    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    // 没有 API 时回到模拟模式
    assert!(app.composer.is_empty());
    assert_eq!((app.composer.row(), app.composer.col()), (0, 0));
    // welcome + tools + user + assistant(simulated) ≥ 3
    assert!(app.messages.len() >= 3);
    assert!(app.messages.iter().any(|m| m.content.contains("hello")));
}

#[test]
fn test_handle_key_quit() {
    let mut app = App::new(
        "test",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.should_quit);
}

#[test]
fn test_bare_esc_does_not_quit_in_normal_mode() {
    let mut app = App::new(
        "test",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    // 普通模式下裸 Esc 只用于关弹窗/取消选择，不退出程序
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.should_quit, "裸 Esc 不应退出");
    // Ctrl+Q 才是退出键
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.should_quit, "Ctrl+Q 应退出");
}

#[test]
fn test_handle_key_text_input() {
    let mut app = App::new(
        "test",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "a");
    assert_eq!(app.composer.col(), 1);
}

#[test]
fn test_message_constructors() {
    assert_eq!(Message::user("hello").role, Role::User);
    assert_eq!(Message::assistant("hi").role, Role::Assistant);
    assert_eq!(Message::system("info").role, Role::System);
}

#[test]
fn test_stats_default() {
    let stats = Stats::default();
    assert_eq!(stats.round_cost_cny, 0.0);
    assert_eq!(stats.model, "deepseek-v4-flash");
}

// ---- P1 新增测试：注册表派生 / handle_submit 分流 / Thinking 累积 / InputMode ----

use super::command_registry as cr;

/// 构造测试用 App（模拟模式：无 API、无 router、无 channel）
fn test_app() -> App {
    App::new(
        "test",
        test_dispatcher(),
        None,
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    )
}

/// router 模式 App（挂接 channel_inbound_tx）
fn test_router_app() -> (App, tokio::sync::mpsc::UnboundedReceiver<InboundMessage>) {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<InboundMessage>();
    app.tui_router_mode = true;
    app.channel_inbound_tx = Some(tx);
    (app, rx)
}

/// 按 Enter 提交当前输入
fn submit(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

#[test]
fn test_input_mode_default_normal() {
    let app = test_app();
    assert_eq!(app.input_mode, InputMode::Normal);
}

#[test]
fn test_lookup_via_registry_module() {
    // mod.rs 侧注册表入口可用（与 command_registry 同一实现）
    assert!(matches!(cr::lookup("/quit"), cr::LookupResult::Local));
    assert!(matches!(cr::lookup("/model"), cr::LookupResult::Router));
    assert!(matches!(cr::lookup("/conf"), cr::LookupResult::UnknownWithSuggestions(_)));
}

#[test]
fn test_submit_local_command_not_forwarded() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("/version");
    submit(&mut app);
    // 本地命令：不外发
    assert!(rx.try_recv().is_err(), "Local 命令不应外发到 channel");
    // 版本消息已上屏，输入已清空
    assert!(app.messages.iter().any(|m| m.content.contains("RHermes v")));
    assert!(app.composer.is_empty());
}

/// 1.7：/clear 只清屏，不动模型上下文
#[test]
fn test_clear_keeps_model_context() {
    let mut app = test_app();
    let mut ctx = crate::core::Context::new("test prompt");
    ctx.push_to_log(crate::core::Message::new(
        crate::tui::Role::User,
        "上下文里的一句话",
    ));
    app.context = Some(ctx);
    app.messages.push(Message::user("屏幕上的对话"));

    assert!(app.dispatch_local_command("/clear", ""));

    let ctx = app.context.as_ref().expect("/clear 不应丢弃 Context");
    assert!(
        ctx.get_messages()
            .iter()
            .any(|m| m.content.contains("上下文里的一句话")),
        "/clear 后模型上下文应保持原样"
    );
    assert_eq!(app.messages.len(), 1);
    assert!(app.messages[0].content.contains("模型仍记得之前的对话"));
    assert!(app.messages[0].content.contains("/new"));
}

/// 1.7：/new 清空本地状态并把命令转给 Router 丢弃会话
#[test]
fn test_new_session_clears_local_state_and_forwards() {
    let (mut app, mut rx) = test_router_app();
    app.messages.push(Message::user("第一句话"));
    app.messages.push(Message::assistant("第一句话的回答"));
    app.learn_topic = Some("测试库".into());
    app.composer.set_text("/new");
    submit(&mut app);

    let forwarded = rx.try_recv().expect("/new 应转发给 SessionRouter");
    assert_eq!(forwarded.content, "/new");
    assert!(
        app.messages.is_empty(),
        "新会话应清空对话: {:?}",
        app.messages
    );
    assert!(app.learn_topic.is_none(), "学习模式应退出");
    assert!(app.composer.is_empty());
}

/// 1.8：一轮进行中 Ctrl+C 取消本轮，输入框恢复可用、可立即发送下一条
#[test]
fn test_ctrl_c_cancels_running_turn() {
    let (mut app, mut rx) = test_router_app();
    let signal = crate::agent::CancelSignal::new();
    app.set_cancel_signal(signal.clone());
    app.running = true;
    app.messages.push(Message::system("⏳ 发送请求中..."));

    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));

    assert!(!app.running, "取消后应停止运行态");
    assert!(app.cancelled_turn, "应标记本轮已取消（丢弃迟到事件）");
    assert!(signal.is_cancelled(), "应通知 AgentSession 中止本轮");
    assert!(!app.messages.iter().any(|m| m.content.starts_with("⏳")));
    assert!(app.messages.iter().any(|m| m.content == "⏹ 已取消本轮"));

    // 取消后可立即发送下一条消息
    app.composer.set_text("下一条消息");
    submit(&mut app);
    let forwarded = rx.try_recv().expect("取消后应能立即发送下一条消息");
    assert_eq!(forwarded.content, "下一条消息");
}

/// 1.8：空闲状态 Ctrl+C 不绑定（不退出、不插入字符、不上屏）
#[test]
fn test_ctrl_c_idle_is_noop() {
    let mut app = test_app();
    let before = app.messages.len();
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(!app.should_quit);
    assert_eq!(app.messages.len(), before);
    assert!(app.composer.is_empty());
    assert!(!app.cancelled_turn);
}

/// 3.4：--resume 历史取走后清空（交给 Router 一次性回填模型上下文）
#[test]
fn test_take_resume_history_moves_and_clears() {
    let mut app = test_app();
    assert!(app.take_resume_history().is_empty(), "未恢复时为空");
    app.resume_history = vec![Message::user("旧问题"), Message::assistant("旧回答")];
    let history = app.take_resume_history();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].content, "旧问题");
    assert!(app.take_resume_history().is_empty(), "取走后应清空");
}

#[test]
fn test_submit_router_command_forwards() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("/model set glm-4.7");
    submit(&mut app);
    let msg = rx.try_recv().expect("Router 命令应外发到 channel");
    assert_eq!(msg.channel, "tui");
    assert_eq!(msg.sender_id, "local");
    assert_eq!(msg.content, "/model set glm-4.7");
    // 历史已记录、输入已清空
    assert_eq!(app.input_history.last().map(String::as_str), Some("/model set glm-4.7"));
    assert!(app.composer.is_empty());
}

#[test]
fn test_submit_unknown_slash_gives_suggestions_and_keeps_input() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("/conf");
    submit(&mut app);
    assert!(rx.try_recv().is_err(), "未知命令不应外发");
    let last = app.messages.last().expect("应有未知命令提示");
    assert!(last.content.contains("未知命令"), "got: {}", last.content);
    assert!(last.content.contains("/config"), "应给出相近命令建议");
    // 输入保留（便于修正）
    assert_eq!(app.composer.text(), "/conf");
}

#[test]
fn test_submit_plain_message_via_router_channel() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("你好");
    submit(&mut app);
    let msg = rx.try_recv().expect("普通消息应外发");
    assert_eq!(msg.content, "你好");
    assert!(app.running);
    assert!(app.messages.iter().any(|m| m.content.starts_with("⏳")));
}

#[test]
fn test_submit_plan_prefix_wraps_in_simulated_mode() {
    let mut app = test_app(); // 模拟模式：tui_router_mode=false、cmd_tx=None
    app.composer.set_text("/plan 写个爬虫");
    submit(&mut app);
    let joined: String = app.messages.iter().map(|m| m.content.as_str()).collect();
    assert!(joined.contains("【计划模式】"), "应有计划包装");
    assert!(joined.contains("写个爬虫"), "计划应包含任务描述");
    assert!(joined.contains("[模拟模式]"), "模拟模式应有回显");
    assert_eq!(app.input_history.last().map(String::as_str), Some("/plan 写个爬虫"));
}

#[test]
fn test_submit_bare_plan_keeps_input() {
    let mut app = test_app();
    app.composer.set_text("/plan");
    submit(&mut app);
    let last = app.messages.last().expect("应有用法提示");
    assert!(last.content.contains("用法: /plan"));
    // 输入保留、历史不记录（与拆分前 return 语义一致）
    assert_eq!(app.composer.text(), "/plan");
    assert!(app.input_history.is_empty());
}

#[test]
fn test_thinking_buffer_accumulates_and_done_clears() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    tx.send(ApiEvent::Thinking("第一段".into())).unwrap();
    tx.send(ApiEvent::Thinking("第二段".into())).unwrap();
    app.handle_api_events();
    assert_eq!(app.thinking_buffer, "第一段第二段");
    tx.send(ApiEvent::Done).unwrap();
    app.handle_api_events();
    assert!(app.thinking_buffer.is_empty(), "Done 后应清空思考缓冲");
    assert!(!app.running);
}

#[test]
fn test_thinking_tail_trims_lines() {
    assert_eq!(
        App::thinking_tail("a\nb\nc\nd", 3).as_deref(),
        Some("b\nc\nd")
    );
    assert_eq!(App::thinking_tail("", 3), None);
}

// ---- P4 可见性：状态事件 / 工具 cell / 运行中提示 ----

/// Status 事件 → ◌ 前缀系统消息；不改变 running（状态提示非错误非完成）
#[test]
fn test_status_event_pushes_system_message_keeps_running() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    app.running = true;
    tx.send(ApiEvent::Status("⚠ 网络请求失败，第 1/3 次重试".into()))
        .unwrap();
    app.handle_api_events();
    assert!(app.running, "状态提示不应结束运行");
    let last = app.messages.last().expect("应有状态消息");
    assert!(last.content.starts_with("◌ "), "got: {}", last.content);
    assert!(last.content.contains("重试"));
}

/// ToolResult 事件 → Codex 式 cell（• 名称 · 耗时 ✓/✗ + └ 输出预览）
#[test]
fn test_tool_result_event_renders_codex_cell() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    tx.send(ApiEvent::ToolResult {
        name: "run_command".into(),
        duration_ms: 42,
        success: true,
        output: "cargo test\nok. 3 passed".into(),
        preview: "cargo test\nok. 3 passed".into(),
    })
    .unwrap();
    app.handle_api_events();
    let last = app.messages.last().expect("应有工具 cell");
    assert!(
        last.content.contains("• run_command · 42ms ✓"),
        "got: {}",
        last.content
    );
    assert!(
        last.content.contains("└ cargo test"),
        "应有输出预览: {}",
        last.content
    );
}

/// ToolResult 失败标记 ✗ + 超长预览截断
#[test]
fn test_tool_result_failure_mark_and_preview_truncation() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    let multi_line = (1..=15)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    tx.send(ApiEvent::ToolResult {
        name: "read_file".into(),
        duration_ms: 7,
        success: false,
        output: multi_line.clone(),
        preview: multi_line.clone(),
    })
    .unwrap();
    app.handle_api_events();
    let last = app.messages.last().expect("应有工具 cell");
    assert!(last.content.contains("✗"), "失败应显示 ✗");
    assert!(last.content.contains('…'), "超长预览应截断");
    assert!(
        last.content.contains("+5 lines"),
        "head+tail 截断应提示省略行数: {}",
        last.content
    );
    assert!(
        last.content.contains("line-15"),
        "尾部行应保留供诊断: {}",
        last.content
    );
    assert!(
        last.tool_output.as_deref() == Some(multi_line.as_str()),
        "完整输出应随消息保存"
    );
}

/// ToolCalls 开始消息：超长参数截 80 字符（原"完整展示"会整段刷屏）
#[test]
fn test_tool_calls_start_message_truncates_args() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    let long_args = "x".repeat(500);
    tx.send(ApiEvent::ToolCalls(vec![crate::api::ToolCallData {
        id: "call_1".into(),
        name: "write_file".into(),
        arguments: long_args,
    }]))
    .unwrap();
    app.handle_api_events();
    let last = app.messages.last().expect("应有开始消息");
    assert!(last.content.contains("🔧 正在执行: write_file("));
    assert!(last.content.contains('…'), "超长参数应截断");
    assert!(
        last.content.chars().count() < 200,
        "开始消息应保持紧凑: {}",
        last.content.chars().count()
    );
}

/// 运行中提交：入队（不再丢弃），本轮 Done 后自动发送下一条
#[test]
fn test_running_submit_queues_and_drains_on_done() {
    let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    let (mut app, mut rx) = test_router_app();
    app.event_rx = ev_rx;

    // 第一条消息让 running=true
    app.composer.set_text("第一问");
    submit(&mut app);
    assert!(app.running);

    // running 中提交 → 入队（不再丢弃），输入框清空，本轮不外发
    app.composer.set_text("第二问");
    submit(&mut app);
    app.composer.set_text("第三问");
    submit(&mut app);
    assert_eq!(app.queued_inputs.len(), 2);
    assert_eq!(
        app.messages
            .iter()
            .filter(|m| m.content.starts_with("📥 已排队"))
            .count(),
        2,
        "每次排队应有提示"
    );
    assert!(app.composer.is_empty(), "入队后输入框应清空");

    let first = rx.try_recv().expect("第一条应已外发");
    assert_eq!(first.content, "第一问");
    assert!(rx.try_recv().is_err(), "排队消息本轮不外发");

    // 本轮 Done → 自动发送队列首条
    ev_tx.send(ApiEvent::Done).unwrap();
    app.handle_api_events();
    let second = rx.try_recv().expect("Done 后应自动发送排队消息");
    assert_eq!(second.content, "第二问");
    assert!(app.running, "发送下一条后应重新进入运行态");
    assert_eq!(app.queued_inputs.len(), 1);

    // 再收尾 → 发送最后一条
    ev_tx.send(ApiEvent::Done).unwrap();
    app.handle_api_events();
    let third = rx.try_recv().expect("应发送最后一条排队消息");
    assert_eq!(third.content, "第三问");
    assert!(app.queued_inputs.is_empty());

    // 队列空后再 Done → 不发送、running=false
    ev_tx.send(ApiEvent::Done).unwrap();
    app.handle_api_events();
    assert!(!app.running);
    assert!(rx.try_recv().is_err());
}

/// L5 + M7：审批弹窗叠加在 Transcript 之上，按键回包后模态要回到 Transcript，
/// 而不是丢掉弹窗的按键控制
#[test]
fn test_approval_request_over_transcript_restores_mode() {
    let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    let (mut app, _rx) = test_router_app();
    app.event_rx = ev_rx;

    // 打开完整记录弹窗（模态 Transcript）
    app.open_transcript();
    assert_eq!(app.input_mode, InputMode::Transcript);

    // 审批请求到达：弹窗接管
    let (respond, mut resp_rx) = tokio::sync::oneshot::channel();
    ev_tx
        .send(ApiEvent::ApprovalRequest {
            tool: "run_command".into(),
            tier: crate::tools::approval::RiskTier::Exec,
            summary: "cargo test".into(),
            respond,
        })
        .unwrap();
    app.handle_api_events();
    assert_eq!(app.input_mode, InputMode::Approval);
    assert!(app.pending_approval.is_some());
    assert!(app.transcript.is_some(), "Transcript 弹窗应仍保留（只是被压住）");

    // 按 y：允许一次并回包；模态回到 Transcript
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(
        resp_rx.try_recv().unwrap(),
        crate::tools::approval::ApprovalDecision::AllowOnce
    );
    assert!(app.pending_approval.is_none());
    assert_eq!(app.input_mode, InputMode::Transcript, "审批后应回到 Transcript");

    // Transcript 仍可按键（↑ 不 panic、Esc 能关）
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.transcript.is_none());
}

/// M7：Transcript 已关闭时审批结束应回 Normal（不进入「隐形 Transcript 模态」）
#[test]
fn test_approval_restore_falls_back_to_normal_when_popup_gone() {
    let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    let (mut app, _rx) = test_router_app();
    app.event_rx = ev_rx;
    app.open_transcript();
    let (respond, _resp_rx) = tokio::sync::oneshot::channel();
    ev_tx
        .send(ApiEvent::ApprovalRequest {
            tool: "write_file".into(),
            tier: crate::tools::approval::RiskTier::Write,
            summary: "a.txt".into(),
            respond,
        })
        .unwrap();
    app.handle_api_events();
    assert_eq!(app.input_mode, InputMode::Approval);

    // 审批期间弹窗被外部关掉
    app.transcript = None;
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.input_mode, InputMode::Normal);
}

/// M1：运行中本地即时命令（/help /version /clear …）立即执行、不入队；
/// 写文件/会话类命令（/note、Router 命令）仍排队
#[test]
fn test_running_local_instant_command_not_queued() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("第一问");
    submit(&mut app);
    assert!(app.running);

    // /version：本地即时命令 → 立刻出结果，不进队列
    app.composer.set_text("/version");
    submit(&mut app);
    assert!(app.queued_inputs.is_empty(), "本地即时命令不应入队");
    assert!(
        app.messages.iter().any(|m| m.content.contains("RHermes v")),
        "版本信息应立即上屏"
    );

    // /note：会写 MEMORY.md，运行中仍排队（避免与进行中的回合抢文件）
    app.composer.set_text("/note 记一笔");
    submit(&mut app);
    assert_eq!(app.queued_inputs.len(), 1, "/note 运行中应入队");

    // Router/普通输入仍入队
    app.composer.set_text("/side 换个问法");
    submit(&mut app);
    assert_eq!(app.queued_inputs.len(), 2);

    let _ = rx.try_recv();
    assert!(rx.try_recv().is_err(), "排队内容本轮不外发");
}

/// Ctrl+C 取消本轮并清空排队消息（全停语义）
#[test]
fn test_cancel_clears_queued_inputs() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("第一问");
    submit(&mut app);
    app.composer.set_text("第二问");
    submit(&mut app);
    assert_eq!(app.queued_inputs.len(), 1);

    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.queued_inputs.is_empty(), "Ctrl+C 应清空排队消息");
    assert!(
        app.messages
            .iter()
            .any(|m| m.content.contains("清空 1 条排队消息")),
        "应提示清空了几条"
    );
    let _ = rx.try_recv();
    assert!(rx.try_recv().is_err(), "运行中输入不外发");
}

/// 滚动锚定语义（P4 修复后）：scroll_offset=0（贴底）显示最新消息。
/// （用户反馈"滚动的方向反了"，诊断确认原实现实际是顶部锚定——
///   scroll=0 显示最旧消息，与滚轮/PageUp/Done 粘底语义相反；已修）
#[test]
fn test_render_scroll_anchor_bottom_shows_newest() {
    let mut app = test_app();
    app.messages.clear();
    // 40 条单行消息：每块 = prefix(1) + content(1) + 空行(1) = 3 行 → 120 行总量
    for i in 0..40 {
        app.messages
            .push(Message::assistant(&format!("msg{i:02}xxxx")));
    }
    let backend = ratatui::backend::TestBackend::new(80, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    app.scroll_offset = 0;
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    // 贴底（scroll=0）：最新可见，最旧不可见
    assert!(
        text.contains("msg39"),
        "scroll=0 应显示最新消息（底部锚定）"
    );
    assert!(
        !text.contains("msg00"),
        "scroll=0 不应显示最旧消息（120 行总量溢出 30 行终端）"
    );
}

/// 滚到顶（scroll_offset 超大 → clamp 到 max）应显示最旧消息
#[test]
fn test_render_scroll_top_shows_oldest() {
    let mut app = test_app();
    app.messages.clear();
    for i in 0..40 {
        app.messages
            .push(Message::assistant(&format!("msg{i:02}xxxx")));
    }
    let backend = ratatui::backend::TestBackend::new(80, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    app.scroll_offset = usize::MAX; // clamp 写回 max
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("msg00"), "滚到顶应显示最旧消息");
    assert!(
        !text.contains("msg39"),
        "滚到顶不应显示最新消息（除非总量小于视口）"
    );
    // clamp 写回：scroll_offset 不再是 usize::MAX
    assert!(app.scroll_offset < usize::MAX);
}

#[test]
fn test_help_text_keys_and_registry_groups() {
    let text = App::help_text();
    for key in ["Enter", "Tab", "PageUp", "Home/End", "Ctrl+Q", "Esc"] {
        assert!(text.contains(key), "帮助应含键位 {key}");
    }
    // issue #6：Ctrl+T（完整会话记录）与 Ctrl+C（取消运行中的任务）入 help
    assert!(text.contains("Ctrl+T"), "帮助应含 Ctrl+T（会话记录弹窗）");
    assert!(text.contains("Ctrl+C"), "帮助应含 Ctrl+C（取消当前轮次）");
    // P2：多行输入换行键位入 help
    assert!(text.contains("Ctrl+J"), "帮助应含换行键 Ctrl+J");
    assert!(text.contains("Shift+Enter"), "帮助应含换行键 Shift+Enter");
    assert!(text.contains("本地命令"), "应含 Local 分组");
    assert!(text.contains("Router 命令"), "应含 Router 分组");
    assert!(text.contains("/quit"), "应列 Local 命令");
    assert!(text.contains("/model"), "应列 Router 命令");
}

#[test]
fn test_recall_aliases_strip_command_name() {
    // 三个别名带参数时，检索关键词都不含命令名（含全角空格分隔）
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let mem = std::sync::Arc::new(std::sync::Mutex::new(
        crate::agent::MemorySystem::open(dir.path().join("mem.db"))
            .expect("打开记忆库失败"),
    ));
    let mut app = App::new(
        "test",
        test_dispatcher(),
        Some(mem),
        None,
        false,
        PathBuf::from(""),
        5000,
        PathBuf::from(""),
        Arc::new(Mutex::new(crate::debug::SessionDebug::new())),
    );

    for input in [
        "/recall 实验代号",
        "/remember 实验代号",
        "/回忆 实验代号",
        "/recall\u{3000}实验代号",
    ] {
        app.messages.clear();
        app.composer.set_text(input);
        submit(&mut app);
        let last = app
            .messages
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        assert!(
            last.contains("未找到与「实验代号」相关的记忆"),
            "{input} 的检索关键词应不含命令名，实际: {last}"
        );
    }
}

#[test]
fn test_skill_command_uninitialized_regression() {
    let mut app = test_app();
    app.composer.set_text("/skill");
    submit(&mut app);
    assert!(
        app.messages.iter().any(|m| m.content.contains("技能系统未初始化")),
        "/skill 拆分后应保持未初始化提示"
    );
}

#[test]
fn test_thinking_toggle_flips() {
    let mut app = test_app();
    let before = app.show_thinking;
    app.composer.set_text("/thinking");
    submit(&mut app);
    assert_eq!(app.show_thinking, !before, "/thinking 应翻转展示开关");
}

#[test]
fn test_scrolled_up_keeps_viewport_on_new_content() {
    let mut app = test_app();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    app.running = true;
    app.scroll_offset = 12;
    app.user_scrolled = true;

    tx.send(ApiEvent::StreamChunk("新回复".into())).unwrap();
    app.handle_api_events();
    assert_eq!(app.scroll_offset, 12, "用户滚动后视口应保持不变");

    app.scroll_offset = 0;
    app.user_scrolled = false;
    tx.send(ApiEvent::StreamChunk("继续输出".into())).unwrap();
    app.handle_api_events();
    assert_eq!(app.scroll_offset, 0, "贴底时应继续自动跟随");
}

#[test]
fn test_scrolling_to_bottom_reenables_autoscroll() {
    let mut app = test_app();
    app.user_scrolled = true;
    app.scroll_offset = 15;
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.scroll_offset, 5);
    assert!(app.user_scrolled, "未到底前仍应视为用户阅读模式");

    app.scroll_offset = 5;
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.scroll_offset, 0);
    assert!(!app.user_scrolled, "回到贴底应恢复自动跟随");
}

// ---- P2 新增测试：多行 composer 键位 / 粘贴 / 历史 ----

#[test]
fn test_shift_enter_newline_not_submit() {
    let mut app = test_app();
    app.composer.set_text("第一行");
    // Shift+Enter：换行而非提交
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.composer.line_count(), 2, "Shift+Enter 应换行");
    assert_eq!(app.composer.text(), "第一行\n");
    assert_eq!((app.composer.row(), app.composer.col()), (1, 0));
    // 未提交：无用户消息上屏、无历史记录
    assert!(!app.messages.iter().any(|m| m.content == "第一行"));
    assert!(app.input_history.is_empty());
}

#[test]
fn test_ctrl_j_newline_not_submit() {
    let mut app = test_app();
    app.composer.set_text("ab");
    // Ctrl+J：Shift+Enter 的兜底换行键位
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    assert_eq!(app.composer.line_count(), 2, "Ctrl+J 应换行");
    assert_eq!(app.composer.text(), "ab\n");
    assert!(!app.messages.iter().any(|m| m.content == "ab"));
    assert!(app.input_history.is_empty());
}

#[test]
fn test_paste_multiline_with_newlines() {
    let mut app = test_app();
    app.composer.set_text("头部");
    app.handle_paste("中段\n尾段".into());
    // 粘贴多行文本：整体插入（含换行），不触发提交
    assert_eq!(app.composer.text(), "头部中段\n尾段");
    assert_eq!(app.composer.line_count(), 2);
    assert!(!app.messages.iter().any(|m| m.content.contains("尾段")));
    assert!(app.input_history.is_empty());
}

#[test]
fn test_handle_paste_truncates_over_limit() {
    let mut app = test_app();
    // 超过 100_000 字符上限的粘贴被截断（外部 clamp）
    let big = "x".repeat(100_005);
    app.handle_paste(big);
    assert_eq!(app.composer.text().chars().count(), 100_000);
}

#[test]
fn test_up_moves_between_lines_first() {
    let mut app = test_app();
    app.input_history.push("历史条目".into());
    app.history_idx = app.input_history.len();
    app.composer.set_text("a\nb"); // 光标在末行
    // 多行时 ↑ 先在行间移动（不触发历史浏览）
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.composer.row(), 0, "↑ 应移动到首行");
    assert_eq!(app.composer.text(), "a\nb", "↑ 移动行时不应替换为历史");
}

#[test]
fn test_up_at_first_line_browses_history() {
    let mut app = test_app();
    app.input_history.push("旧输入".into());
    app.history_idx = app.input_history.len(); // 未浏览状态
    app.composer.set_text("当前");
    // 光标在首行再按 ↑：浏览历史上一条
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "旧输入", "首行 ↑ 应回填历史");
    assert_eq!(app.history_idx, 0);
    // 再按 ↓：回到末尾之后 → 清空输入
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(app.composer.is_empty(), "越界 ↓ 应清空输入");
}

#[test]
fn test_submit_multiline_text_via_router_channel() {
    let (mut app, mut rx) = test_router_app();
    app.composer.set_text("第一行\n第二行");
    submit(&mut app);
    // 多行消息整体外发，换行保留
    let msg = rx.try_recv().expect("多行消息应整体外发");
    assert_eq!(msg.content, "第一行\n第二行");
    // 历史按整段多行文本记录，提交后 composer 清空
    assert_eq!(
        app.input_history.last().map(String::as_str),
        Some("第一行\n第二行")
    );
    assert!(app.composer.is_empty());
}

// ---- P3 新增测试：命令面板确认语义 / /model use 弹窗化 / Selection 模式 ----

/// 写临时配置（config.toml + .env），返回 (App 路径, 弹窗期望顺序参考)
fn write_test_config(dir: &std::path::Path) {
    std::fs::write(
        dir.join("config.toml"),
        "[providers.deepseek]\nmodel = \"deepseek-v4-flash\"\n\n[providers.zhipu]\nmodel = \"glm-4.7\"\n\n[agent]\ndefault_provider = \"zhipu\"\n",
    )
    .unwrap();
    // 占位假 Key（仅测试注入用，非真实凭证）
    std::fs::write(
        dir.join(".env"),
        "DEEPSEEK_API_KEY=test-key-deepseek\nZHIPU_API_KEY=test-key-zhipu\n",
    )
    .unwrap();
}

/// router 模式 App + 临时配置目录（config.toml + .env 各含两个 provider）。
/// 返回 TempDir 句柄：测试函数持有它防止目录提前清理。
fn test_selection_app_with_providers()
-> (App, tokio::sync::mpsc::UnboundedReceiver<InboundMessage>, tempfile::TempDir) {
    std::fs::create_dir_all(".tmp-tests").unwrap();
    let dir = tempfile::tempdir_in(".tmp-tests").unwrap();
    write_test_config(dir.path());
    let (mut app, rx) = test_router_app();
    app.config_path = dir.path().join("config.toml");
    (app, rx, dir)
}

#[test]
fn test_model_use_no_args_opens_selection_popup() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    // 弹窗打开：模式切到 Selection，composer 不清空（Esc 可回原输入态）
    assert_eq!(app.input_mode, InputMode::Selection);
    let popup = app.selection.as_ref().expect("应打开选择弹窗");
    assert_eq!(popup.title, "选择提供商");
    // 过滤规则同 router：有 key 的 provider，按名排序
    let labels: Vec<&str> = popup.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["deepseek", "zhipu"]);
    // 当前 default_provider（zhipu）hint 带 ★，另一个不带；model 取配置值
    assert_eq!(popup.items[0].hint, "deepseek-v4-flash");
    assert_eq!(popup.items[1].hint, "glm-4.7 ★");
    assert_eq!(popup.selected, 0);
    // composer 保留、不外发、不推用户消息
    assert_eq!(app.composer.text(), "/model use");
    assert!(rx.try_recv().is_err(), "开弹窗不应外发消息");
    assert!(!app.messages.iter().any(|m| m.content == "/model use"));
}

#[test]
fn test_model_use_popup_enter_confirms_and_forwards() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    assert!(app.selection.is_some());
    // Enter 确认：发送 "/model use deepseek"（排序后 idx=0）
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let msg = rx
        .try_recv()
        .expect("确认选择应经 channel_inbound_tx 外发");
    assert_eq!(msg.channel, "tui");
    assert_eq!(msg.sender_id, "local");
    assert_eq!(msg.content, "/model use deepseek");
    // 弹窗关闭回 Normal、composer 清空、推 system 提示
    assert!(app.selection.is_none());
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.composer.is_empty());
    assert!(app.cmd_suggestions.is_empty());
    let last = app.messages.last().expect("应有确认提示");
    assert!(last.content.contains("已选择提供商: deepseek"));
    // 确认路径不写输入历史（用户未逐字输入该命令）
    assert!(app.input_history.is_empty());
}

#[test]
fn test_model_use_popup_esc_keeps_composer() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    assert!(app.selection.is_some());
    // Esc 取消：仅关弹窗回 Normal，composer 原样保留
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.selection.is_none());
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.composer.text(), "/model use");
    assert!(rx.try_recv().is_err(), "取消不应外发消息");
    assert!(!app.messages.iter().any(|m| m.content.contains("已选择提供商")));
}

#[test]
fn test_model_use_popup_digit_direct_select() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    // 数字键 2 直达第二项（zhipu）并确认
    app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    let msg = rx.try_recv().expect("数字直达应确认并发送");
    assert_eq!(msg.content, "/model use zhipu");
    assert!(app.selection.is_none());
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.messages.last().unwrap().content.contains("已选择提供商: zhipu"));
}

#[test]
fn test_model_use_popup_digit_out_of_range_ignored() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    // 数字键 9 越界（仅 2 项）：忽略，不关弹窗不外发
    app.handle_key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
    assert!(app.selection.is_some(), "越界数字应被忽略");
    assert_eq!(app.input_mode, InputMode::Selection);
    assert_eq!(app.selection.as_ref().unwrap().selected, 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_model_use_popup_arrow_navigation_wraps() {
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    // ↑ 在顶部循环到末项（zhipu）
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selection.as_ref().unwrap().selected, 1);
    // ↓ 循环回首项
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selection.as_ref().unwrap().selected, 0);
    // 导航不外发
    assert!(rx.try_recv().is_err());
    // Enter 确认当前高亮（回到 idx 0 → deepseek）
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(rx.try_recv().unwrap().content, "/model use deepseek");
}

#[test]
fn test_model_use_degrades_to_router_forwarding_when_no_providers() {
    // providers 全无 key（非 ollama/lmstudio）→ 不弹窗，照旧走 Router 转发
    std::fs::create_dir_all(".tmp-tests").unwrap();
    let dir = tempfile::tempdir_in(".tmp-tests").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[providers.nokey]\nmodel = \"m\"\n",
    )
    .unwrap();
    let (mut app, mut rx) = test_router_app();
    app.config_path = dir.path().join("config.toml");
    app.composer.set_text("/model use");
    submit(&mut app);
    // 降级路径：原样转发给 router（由 router 回复自己的用法/错误文本）
    assert!(app.selection.is_none(), "无可用 provider 不应弹窗");
    assert_eq!(app.input_mode, InputMode::Normal);
    let msg = rx.try_recv().expect("降级应照旧转发");
    assert_eq!(msg.content, "/model use");
    assert_eq!(msg.channel, "tui");
    assert_eq!(msg.sender_id, "local");
    // router 转发分支语义保持：推用户消息 + 清空 composer + 历史记录
    assert!(app.messages.iter().any(|m| m.content == "/model use"));
    assert!(app.composer.is_empty());
    assert_eq!(app.input_history.last().map(String::as_str), Some("/model use"));
}

#[test]
fn test_model_use_with_args_still_forwards() {
    // 带参形态不弹窗，照旧走 Router
    let (mut app, mut rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use zhipu");
    submit(&mut app);
    assert!(app.selection.is_none());
    assert_eq!(app.input_mode, InputMode::Normal);
    let msg = rx.try_recv().expect("带参应照旧转发");
    assert_eq!(msg.content, "/model use zhipu");
}

#[test]
fn test_palette_bare_slash_enter_completes_only() {
    let (mut app, mut rx) = test_router_app();
    // 输入裸 '/'（面板显示全部命令，高亮第一项 /help）
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/");
    assert!(!app.cmd_suggestions.is_empty());
    // Enter：只补全高亮项、不提交
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/help", "裸 / + Enter 应补全为高亮命令");
    assert!(rx.try_recv().is_err(), "不应外发");
    assert!(app.input_history.is_empty(), "不应记录历史");
    assert!(!app.messages.iter().any(|m| m.content == "/help" || m.content == "/"));
}

#[test]
fn test_palette_space_after_command_enter_completes_only() {
    let (mut app, mut rx) = test_router_app();
    // 输入 "/me"（/m 有 /model 与 /memory 两个候选；/me 唯一匹配但不再自动改写，issue #3），
    // Tab 显式补全为 /memory，再敲空格（面板仍显示 /memory）
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/me", "唯一匹配也不得抢跑改写输入");
    assert_eq!(app.cmd_suggestions, vec!["/memory"]);
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/memory");
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/memory ");
    assert_eq!(app.cmd_suggestions, vec!["/memory"]);
    // Enter：命令后空格 → 只补全（去掉尾空格）、不提交
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.composer.text(), "/memory", "命令后空格 + Enter 应只补全不提交");
    assert!(rx.try_recv().is_err(), "不应外发");
    assert!(app.input_history.is_empty());
}

#[test]
fn test_typing_command_prefix_does_not_autocomplete() {
    // issue #3：唯一匹配只高亮提示，不再抢跑改写输入
    let (mut app, _rx) = test_router_app();
    for ch in ['/', 'l'] {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.composer.text(), "/l", "唯一匹配也不得抢跑改写输入");
    assert_eq!(app.cmd_suggestions, vec!["/learn"]);
    for ch in ['e', 'a'] {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.composer.text(), "/lea", "续打不得拼出 /learnea");
    assert_eq!(app.cmd_suggestions, vec!["/learn"]);
}

#[test]
fn test_tab_completion_cycles_all_candidates() {
    // issue #3：补全首项后候选列表不得收缩，Tab 应能循环切换全部候选
    let (mut app, _rx) = test_router_app();
    for ch in ['/', 's'] {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.composer.text(), "/s");
    assert_eq!(
        app.cmd_suggestions,
        vec!["/skill", "/stop", "/summary", "/side"]
    );
    for want in ["/skill", "/stop", "/summary", "/side", "/skill"] {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.composer.text(), want);
    }
}

#[test]
fn test_submit_typo_command_is_blocked_with_suggestion() {
    // issue #3：手误 /lern 与粘连拼写 /learnern 都必须本地拦截，不外发
    for (input, expect) in [("/lern", "/learn"), ("/learnern", "/learn")] {
        let (mut app, mut rx) = test_router_app();
        app.composer.set_text(input);
        submit(&mut app);
        assert!(rx.try_recv().is_err(), "{input} 不应外发到模型");
        let last = app.messages.last().expect("应有未知命令提示");
        assert!(last.content.contains("未知命令"), "got: {}", last.content);
        assert!(
            last.content.contains(expect),
            "{input} 应建议 {expect}，got: {}",
            last.content
        );
        assert_eq!(app.composer.text(), input, "输入应保留便于修正");
    }
}

#[test]
fn test_start_new_session_resets_counts_but_keeps_runtime_fields() {
    // issue #2：/new 只清会话级计数，model / mode / balance_cny 必须保留
    let mut app = test_app();
    app.stats.model = "deepseek-v4.1-flash-1214".into();
    app.stats.mode = "docker".into();
    app.stats.balance_cny = 12.34;
    app.stats.round_cost_cny = 0.5;
    app.stats.total_cost_cny = 1.5;
    app.stats.cache_hit_rate = 30.0;
    app.stats.input_tokens = 100;
    app.stats.output_tokens = 20;
    app.stats.cache_hit_tokens = 30;
    app.stats.cache_miss_tokens = 70;
    app.stats.routed_model = "glm-4.7-flash".into();
    app.stats.last_latency_ms = 123;

    app.start_new_session();

    assert_eq!(app.stats.model, "deepseek-v4.1-flash-1214");
    assert_eq!(app.stats.mode, "docker");
    assert_eq!(app.stats.balance_cny, 12.34);
    assert_eq!(app.stats.round_cost_cny, 0.0);
    assert_eq!(app.stats.total_cost_cny, 0.0);
    assert_eq!(app.stats.cache_hit_rate, 0.0);
    assert_eq!(app.stats.input_tokens, 0);
    assert_eq!(app.stats.output_tokens, 0);
    assert_eq!(app.stats.cache_hit_tokens, 0);
    assert_eq!(app.stats.cache_miss_tokens, 0);
    assert!(app.stats.routed_model.is_empty());
    assert_eq!(app.stats.last_latency_ms, 0);
    assert!(app.messages.is_empty());
}

#[test]
fn test_visible_window_keeps_short_blocks_after_first_visible() {
    // issue #4：首块进入视口后，后续短块不得再被 skip_remain 吞掉
    // 高度 [20,3,3,3,8]、skip=15 → 首块裁 15 行，其余 4 块全部可见
    assert_eq!(views::visible_window(&[20, 3, 3, 3, 8], 15), (0, 15));
    // 整块跳过：12+3+3=18 → 从第 3 块（下标 3）开始，无首块裁剪
    assert_eq!(views::visible_window(&[12, 3, 3, 5, 4], 18), (3, 0));
    // 跳过 2 整块、第 3 块裁 2 行；其后 h=1 的短块同样可见
    assert_eq!(views::visible_window(&[5, 5, 6, 1, 2], 12), (2, 2));
    // 边界：空列表 / 全部跳过
    assert_eq!(views::visible_window(&[], 0), (0, 0));
    assert_eq!(views::visible_window(&[2, 2], 9), (2, 0));
}

#[test]
fn test_selection_mode_ignores_unrelated_keys() {
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    let before = app.composer.text();
    // 字母 / 翻页等无关键在 Selection 模式下被忽略（不透传 composer）
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.input_mode, InputMode::Selection, "无关键不应退出弹窗");
    assert!(app.selection.is_some());
    assert_eq!(app.composer.text(), before, "无关键不应改动 composer");
    assert_eq!(app.selection.as_ref().unwrap().selected, 0);
}

#[test]
fn test_selection_mode_missing_popup_recovers_to_normal() {
    // 状态不一致防御：Selection 模式但弹窗缺失 → 任意键回 Normal（防按键黑洞）
    let mut app = test_app();
    app.input_mode = InputMode::Selection;
    app.selection = None;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.input_mode, InputMode::Normal);
}

#[test]
fn test_render_with_selection_popup_smoke() {
    use ratatui::backend::TestBackend;
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/model use");
    submit(&mut app);
    assert!(app.selection.is_some());
    // TestBackend 渲染冒烟：不 panic，buffer 含弹窗标题
    // （双宽 CJK 续格被 reset 成 " "，按 ratatui Debug 的 skip 步进跳过后文本才连续）
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let text = buffer_text(buffer);
    assert!(text.contains("选择提供商"), "渲染应包含弹窗标题");
    assert!(text.contains("↑↓ 选择"), "渲染应包含键位提示");
}

#[test]
fn test_render_palette_and_selection_stack_smoke() {
    use ratatui::backend::TestBackend;
    // 命令面板 + 选择弹窗同时存在（极端叠层）：渲染不 panic
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    app.composer.set_text("/");
    app.update_suggestions();
    assert!(!app.cmd_suggestions.is_empty());
    app.selection = Some(SelectionPopup::new(
        "选择提供商",
        vec![
            SelectionItem::new("deepseek", "m ★"),
            SelectionItem::new("zhipu", "m"),
        ],
    ));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    // 选择弹窗最后渲染，标题仍在（压在面板之上）
    assert!(text.contains("选择提供商"));
    assert!(text.contains("命令"));
}

#[test]
fn test_ctrl_t_opens_and_esc_closes_transcript() {
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    app.messages.push(Message::user("完整记录测试"));
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    assert_eq!(app.input_mode, InputMode::Transcript);
    assert!(app.transcript.is_some());

    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.transcript.is_none());
}

#[test]
fn test_transcript_popup_renders_full_snapshot() {
    use ratatui::backend::TestBackend;
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    app.messages.push(Message::user("第一"));
    app.messages.push(Message::assistant("第二"));
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("会话记录"));
    assert!(text.contains("第一"));
    assert!(text.contains("第二"));
}

#[test]
fn test_transcript_shows_full_tool_output() {
    use ratatui::backend::TestBackend;
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<ApiEvent>();
    app.event_rx = rx;
    tx.send(ApiEvent::ToolResult {
        name: "run_command".into(),
        duration_ms: 5,
        success: false,
        output: "short head\n...\nerror tail".into(),
        preview: "short head\n...\nerror tail".into(),
    })
    .unwrap();
    app.handle_api_events();
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("完整工具输出"));
    assert!(text.contains("error tail"));
}

#[test]
fn test_render_footer_contains_context_and_shortcuts() {
    use ratatui::backend::TestBackend;
    let (mut app, _rx, _dir) = test_selection_app_with_providers();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Ctrl+T 记录"));
    assert!(text.contains("折叠预算"));
}

#[test]
fn test_footer_uses_active_global_context_estimate() {
    let mut app = test_app();
    app.context = None;
    crate::core::set_global_context(Arc::new(Mutex::new(
        crate::core::Context::new("global footer"),
    )));
    assert!(
        crate::core::with_global_context_read(|context| context.estimated_tokens())
            .is_some_and(|tokens| tokens > 0),
        "活跃全局 Context 应提供非零估算"
    );
    crate::core::clear_global_context();
}

#[test]
fn test_bcp_command_shows_fold_status() {
    let mut app = test_app();
    app.context = Some(crate::core::Context::new("bcp status"));
    app.composer.set_text("/bcp");
    submit(&mut app);

    let last = app.messages.last().expect("/bcp 应上屏账本状态");
    assert!(last.content.contains("折叠账本状态"), "got: {}", last.content);
    assert!(last.content.contains("估算 token"), "got: {}", last.content);
}

// ---- D27 主题系统：App 接线 / `/theme` 命令 / 弹窗预览与持久化 ----

/// 主题测试 App：临时 config.toml（带用户注释，用于校验 save_annotated 保注释）
/// + 隔离的主题目录，避免读写真实 home/themes。
fn test_theme_app() -> (App, tempfile::TempDir) {
    std::fs::create_dir_all(".tmp-tests").unwrap();
    let dir = tempfile::tempdir_in(".tmp-tests").unwrap();
    let theme_dir = dir.path().join("themes");
    std::fs::create_dir_all(&theme_dir).unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        "# 用户注释：切换主题时不得丢失\n[ui]\ntheme = \"default\"\n",
    )
    .unwrap();
    let mut app = test_app();
    app.config_path = config_path;
    app.theme_dir = theme_dir;
    (app, dir)
}

#[test]
fn app_default_theme_is_default_preset() {
    let app = test_app();
    assert_eq!(app.theme.name, "default");
    assert_eq!(app.theme_gen, 0);
    // default 预设必须与改造前的硬编码色一致
    assert_eq!(app.theme.c.bg, Color::Reset);
    assert_eq!(app.theme.c.panel_bg, Color::Black);
    assert_eq!(app.theme.c.border, Color::DarkGray);
}

#[test]
fn apply_theme_switches_and_bumps_gen() {
    let (mut app, _dir) = test_theme_app();
    // 先塞一条缓存，验证切换主题后缓存被清空
    app.render_cache
        .get("缓存探针", 20, true, &app.theme, app.theme_gen);
    assert_eq!(app.render_cache.len(), 1);

    let light = theme::preset("light").expect("light 预设必须存在");
    app.apply_theme(light, false).unwrap();
    assert_eq!(app.theme.name, "light");
    assert_eq!(app.theme_gen, 1, "切换主题必须 bump 代次");
    assert_eq!(app.render_cache.len(), 0, "切换主题必须清空渲染缓存");
}

#[test]
fn render_default_uses_legacy_border_color() {
    use ratatui::backend::TestBackend;
    let mut app = test_app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buffer = terminal.backend().buffer();
    // 主面板从第 1 行开始（首行是标题栏），左上角圆角即边框色
    let corner = buffer.cell((0u16, 1u16)).expect("边框单元格必须存在");
    assert_eq!(corner.fg, Color::DarkGray, "default 主题边框须为旧版 DarkGray");
}

#[test]
fn canvas_reset_paints_nothing() {
    use ratatui::backend::TestBackend;
    let (mut app, _dir) = test_theme_app();
    // bg=Reset：不铺画布，边框格背景保持终端默认
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let cell = terminal
        .backend()
        .buffer()
        .cell((0u16, 1u16))
        .expect("边框单元格必须存在");
    assert_eq!(cell.bg, Color::Reset, "bg=Reset 时不应铺任何背景");

    // bg=White：整屏画布必须真的变白（浅色主题的基础）
    let mut white = theme::preset("default").unwrap();
    white.c.bg = Color::White;
    app.apply_theme(white, false).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let cell = terminal
        .backend()
        .buffer()
        .cell((0u16, 1u16))
        .expect("边框单元格必须存在");
    assert_eq!(cell.bg, Color::White, "bg=White 时画布应铺成白色");
}

#[test]
fn theme_command_opens_popup_with_builtins() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme");
    submit(&mut app);
    assert_eq!(app.input_mode, InputMode::Selection);
    assert_eq!(app.selection_kind, SelectionKind::Theme);
    let popup = app.selection.as_ref().expect("应打开主题选择弹窗");
    assert_eq!(popup.title, "选择主题");
    let labels: Vec<&str> = popup.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(&labels[..4], &theme::BUILTIN_NAMES[..]);
    // 当前主题 default 应被选中并带「当前」提示
    assert_eq!(popup.items[popup.selected].label, "default");
    assert!(popup.items[popup.selected].hint.contains("当前"));
}

#[test]
fn theme_popup_enter_applies_and_persists() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme");
    submit(&mut app);
    // 内置顺序 default/light/... → 下移到 light 再 Enter
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.theme.name, "light");
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.selection.is_none());

    let saved = std::fs::read_to_string(&app.config_path).unwrap();
    assert!(saved.contains("theme = \"light\""), "配置应落盘新主题");
    assert!(saved.contains("用户注释"), "save_annotated 必须保留用户注释");
    let reloaded = crate::core::Config::load(&app.config_path).unwrap();
    assert_eq!(reloaded.ui.theme, "light");
}

#[test]
fn theme_popup_esc_reverts() {
    let (mut app, _dir) = test_theme_app();
    let before = std::fs::read_to_string(&app.config_path).unwrap();
    app.composer.set_text("/theme");
    submit(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.theme.name, "light", "下移应实时预览 light");

    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.theme.name, "default", "Esc 应回滚到打开前的主题");
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.theme_before_popup.is_none());
    let after = std::fs::read_to_string(&app.config_path).unwrap();
    assert_eq!(before, after, "预览/取消都不应写盘");
}

#[test]
fn theme_set_rejects_illegal_name() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme set ../../x");
    submit(&mut app);
    let last = app.messages.last().expect("应给出错误提示");
    assert!(last.content.contains("非法主题名"), "got: {}", last.content);
    assert_eq!(app.theme.name, "default", "非法名字不得切换主题");
}

#[test]
fn theme_list_and_path_work() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme path");
    submit(&mut app);
    let path_msg = app.messages.last().unwrap().content.clone();
    assert!(
        path_msg.contains(&app.theme_dir.display().to_string()),
        "path 应输出主题目录: {path_msg}"
    );

    app.composer.set_text("/theme list");
    submit(&mut app);
    let list_msg = app.messages.last().unwrap().content.clone();
    for name in theme::BUILTIN_NAMES {
        assert!(list_msg.contains(name), "list 应包含 {name}: {list_msg}");
    }
}

#[test]
fn theme_set_builtin_switches_and_persists() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme set nord");
    submit(&mut app);
    assert_eq!(app.theme.name, "nord");
    let reloaded = crate::core::Config::load(&app.config_path).unwrap();
    assert_eq!(reloaded.ui.theme, "nord");
}

#[test]
fn config_set_ui_theme_applies() {
    let (app, _dir) = test_theme_app();
    app.set_config_value("ui.theme", "nord").unwrap();
    let reloaded = crate::core::Config::load(&app.config_path).unwrap();
    assert_eq!(reloaded.ui.theme, "nord");
    let saved = std::fs::read_to_string(&app.config_path).unwrap();
    assert!(saved.contains("用户注释"), "/config set ui.theme 也应保留注释");
    // 非法值必须先被拦下
    assert!(app.set_config_value("ui.theme", "../evil").is_err());
}

#[test]
fn theme_new_creates_file() {
    let (mut app, _dir) = test_theme_app();
    app.composer.set_text("/theme new mine");
    submit(&mut app);
    let path = app.theme_dir.join("mine.toml");
    assert!(path.exists(), "/theme new 应生成主题骨架文件");
    let outcome = theme::load_in("mine", &app.theme_dir);
    assert!(outcome.warning.is_none(), "骨架文件必须能被解析");
    assert_eq!(outcome.theme.c, app.theme.c, "骨架基于当前主题取色");

    // 内置保留名必须拒绝
    app.composer.set_text("/theme new light");
    submit(&mut app);
    let last = app.messages.last().unwrap();
    assert!(last.content.contains("内置主题保留名"), "got: {}", last.content);
}
