//! TUI 本地命令：`/learn`、`/model`、`/config`、`/theme`、`/skill` 等
//! 斜杠命令的本地分发与执行，以及 `/help` 文本生成。
//!
//! 自 mod.rs 机械拆出，逻辑零改动。

use std::time::Instant;

use super::App;
use super::command_registry;
use super::markdown;
use super::selection::{SelectionItem, SelectionPopup};
use super::theme;
use super::types::{AppCommand, Message, Role};
use super::{InputMode, SelectionKind};
use crate::channel::InboundMessage;

impl App {
    /// /learn 命令：进入（或继续）知识库学习模式
    fn handle_learn_command(&mut self, arg: &str) -> Result<String, String> {
        use crate::knowledge as kb;

        // 子命令：列出所有知识库
        if arg == "list" || arg == "列表" {
            let conn = kb::open_db().map_err(|e| e.to_string())?;
            let rows = kb::store::list_topics(&conn).map_err(|e| e.to_string())?;
            if rows.is_empty() {
                return Ok("📚 还没有任何知识库。/learn <名称> <主题> 创建，或直接 /learn <名称> 后告诉我想学什么。".to_string());
            }
            let lines: Vec<String> = rows
                .iter()
                .map(|(name, source, total, lit, avg)| {
                    format!("📚 {name}（{source}）— 点亮 {lit}/{total} · 平均掌握 {avg}%")
                })
                .collect();
            return Ok(format!(
                "📚 我的知识库（用 /learn <名称> 继续）：\n{}",
                lines.join("\n")
            ));
        }

        let arg = arg.trim();
        if arg.is_empty() {
            return Ok("用法：\n  /learn <文件路径> — 从文件内容建库学习\n  /learn <名称> [主题提示] — 继续或创建知识库\n  /learn list — 列出所有知识库\n  /stop — 退出学习模式\n  /summary — 阶段总结（不退出，随时可用）".to_string());
        }

        // 参数是文件路径？-> 以文件内容为学习资料，库名取文件名（去扩展名）
        let first_token = arg.split_whitespace().next().unwrap_or("");
        let looks_like_file = first_token.contains('.')
            || first_token.starts_with('/')
            || first_token.starts_with("~/")
            || first_token.starts_with("./");
        if looks_like_file {
            let file_path = if first_token.starts_with("~/") {
                let home = std::env::var("HOME").unwrap_or_default();
                first_token.replacen("~", &home, 1)
            } else {
                first_token.to_string()
            };
            let meta = std::fs::metadata(&file_path)
                .map_err(|e| format!("文件不存在: {file_path}（{e}）"))?;
            if !meta.is_file() {
                return Err(format!("{file_path} 不是普通文件"));
            }
            let size_kb = meta.len() / 1024;
            // 库名 = 文件名去扩展名；同名冲突时直接续学该库
            let stem = std::path::Path::new(&file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("study")
                .to_string();
            let rest_hint = arg
                .strip_prefix(first_token)
                .unwrap_or("")
                .trim()
                .to_string();
            if let Some(tx) = &self.cmd_tx {
                self.learn_topic = Some(stem.clone());
                let _ = tx.send(AppCommand::EnterLearnModeFile(
                    stem.clone(),
                    file_path.clone(),
                    rest_hint,
                ));
                Ok(format!(
                    "📚 学习模式：{stem}（来源文件 {size_kb}KB）\n正在读取文件并构建知识库…"
                ))
            } else {
                Err("Agent 未就绪".to_string())
            }
        } else {
            // 名称 = 第一个词；其余视作主题提示（可选）
            let mut parts = arg.splitn(2, char::is_whitespace);
            let name = parts.next().unwrap_or("").trim().to_string();
            let topic_hint = parts.next().unwrap_or("").trim().to_string();
            if name.is_empty() {
                return Ok("用法：/learn <名称> [主题提示] 或 /learn <文件路径>".to_string());
            }

            // 查库是否存在 + 进度
            let conn = kb::open_db().map_err(|e| e.to_string())?;
            let exists = kb::store::topic_id(&conn, &name).map_err(|e| e.to_string())?;

            // 发消息给 Agent 进入模式（由 session task 处理）
            if let Some(tx) = &self.cmd_tx {
                self.learn_topic = Some(name.clone());
                let _ = tx.send(AppCommand::EnterLearnMode(name.clone(), topic_hint.clone()));
                Ok(match exists {
                    Some(tid) => {
                        let review_floor = self
                            .current_config
                            .as_ref()
                            .map(|c| c.knowledge.review_floor)
                            .unwrap_or(kb::store::REVIEW_FLOOR_DEFAULT);
                        let st = kb::store::stats(&conn, tid, review_floor)
                            .map_err(|e| e.to_string())?;
                        format!(
                            "📚 学习模式：{name}（已点亮 {}/{} · 平均 {}%）\n正在载入下一个知识点…",
                            st.lit_nodes, st.total_nodes, st.avg_mastery
                        )
                    }
                    None => {
                        format!("📚 学习模式：{name}（新库）\n请告诉我想学的主题，或提供资料路径。")
                    }
                })
            } else {
                Err("Agent 未就绪".to_string())
            }
        }
    }

    /// /stop 命令：退出学习模式并总结
    fn handle_stop_learn(&mut self) -> Result<String, String> {
        if let Some(tx) = &self.cmd_tx {
            self.learn_topic = None;
            let _ = tx.send(AppCommand::StopLearnMode);
            Ok("🏁 已退出学习模式，正在生成学习总结…".to_string())
        } else {
            Err("Agent 未就绪".to_string())
        }
    }

    /// /summary 命令：学习模式中途阶段总结（不退出）
    fn handle_learn_summary(&mut self) -> Result<String, String> {
        if let Some(tx) = &self.cmd_tx {
            if self.learn_topic.is_none() {
                return Ok(
                    "当前不在学习模式中。/summary 仅学习模式可用；/learn <名称> 开始学习。"
                        .to_string(),
                );
            }
            let _ = tx.send(AppCommand::LearnSummary);
            Ok("📊 正在生成阶段学习总结（学习模式保持）…".to_string())
        } else {
            Err("Agent 未就绪".to_string())
        }
    }

    /// 按 TUI 本地命令分发（原 Enter 臂 `match input.as_str()` 的各命令臂）。
    ///
    /// - `cmd`：输入按第一个空格切分出的命令词
    /// - `rest`：命令词之后的参数（可能为空）
    /// - 返回 true = 已按本地命令处理；false = 不是本地命令，由调用方走普通消息兜底
    ///
    /// 臂条件与拆分前逐行等价：/quit /clear /help 等仅精确匹配的命令在
    /// rest 非空时不再视为命令；/note /回忆 等要求「命令 + 空格 + 参数」形态；
    /// /learn /model /config /skill 精确与带参形态同臂处理（与原臂条件一致）。
    pub(super) fn dispatch_local_command(&mut self, cmd: &str, rest: &str) -> bool {
        // 还原完整输入（handle_submit 按第一个空格切分，这里原样拼回），
        // 供 trim_start_matches 链等依赖完整原文的解析逻辑使用
        let full = if rest.is_empty() {
            cmd.to_string()
        } else {
            format!("{cmd} {rest}")
        };
        match cmd {
            "/quit" | "/exit" if rest.is_empty() => {
                self.archive_session();
                self.export_debug();
                self.save_session();
                self.should_quit = true;
                true
            }
            "/clear" if rest.is_empty() => {
                self.save_session();
                self.messages.clear();
                // 渲染缓存同步失效：内容指纹虽防错配，但清屏后旧条目纯占内存
                self.render_cache.clear();
                self.messages.push(Message::system(
                    "已清屏。模型仍记得之前的对话；要开新会话请输入 /new",
                ));
                // 删除会话文件
                let _ = std::fs::remove_file(&self.session_path);
                true
            }
            "/new" if rest.is_empty() => {
                self.start_new_session();
                // 通知 Router 丢弃会话（模型上下文 / 折叠账本 / 学习模式随之重建）；
                // 回执由 Router 经 TUI 出站通道回到新会话的第一条消息。
                match self.channel_inbound_tx.as_ref() {
                    Some(tx) => {
                        let _ = tx.send(InboundMessage::new("tui", "local", "/new"));
                    }
                    None => self.messages.push(Message::system(
                        "🆕 已开始新会话（模拟模式，无远端会话需重置）",
                    )),
                }
                true
            }
            "/thinking" if rest.is_empty() => {
                self.show_thinking = !self.show_thinking;
                let status = if self.show_thinking {
                    "开启"
                } else {
                    "关闭"
                };
                self.messages.push(Message::system(format!(
                    "🤔 思考流展示已{}（/thinking 切换）",
                    status
                )));
                true
            }
            "/help" | "/?" if rest.is_empty() => {
                self.messages.push(Message::system(Self::help_text()));
                true
            }
            "/init" if rest.is_empty() => {
                match crate::init::run_init() {
                    Ok(_) => {
                        self.messages
                            .push(Message::system("✅ 配置已更新，请重启程序生效"));
                    }
                    Err(e) => {
                        self.messages
                            .push(Message::system(format!("⚠ 初始化失败: {e}")));
                    }
                }
                true
            }
            "/version" if rest.is_empty() => {
                // 工具数从注册表实时统计，避免写死数字随版本漂移
                let tool_count = crate::tools::builtin_registry(&crate::core::Config::default()).len();
                self.messages.push(Message::system(format!(
                    "🧬 RHermes v{} · {} 个内置工具",
                    env!("CARGO_PKG_VERSION"),
                    tool_count,
                )));
                true
            }
            "/tools" if rest.is_empty() => {
                self.messages
                    .push(Message::system(crate::tools::tool_policy_text()));
                true
            }
            "/compress" if rest.is_empty() => {
                self.messages
                    .push(Message::system("⏳ 压缩指令已发送（下轮请求会自动触发）"));
                true
            }
            "/bcp" if rest.is_empty() => {
                let status = self
                    .context
                    .as_ref()
                    .map(|context| context.fold_status())
                    .or_else(|| {
                        crate::core::with_global_context_read(|context| context.fold_status())
                    })
                .unwrap_or_else(|| "Context 未初始化（尚未发起会话请求）".into());
                self.messages.push(Message::system(status));
                true
            }
            // 知识库学习模式（非 router 模式下的本地处理）
            "/stop" if rest.is_empty() => {
                match self.handle_stop_learn() {
                    Ok(msg) => {
                        self.messages.push(Message::system(msg));
                    }
                    Err(e) => {
                        self.messages.push(Message::system(format!("⚠ {e}")));
                    }
                }
                true
            }
            "/summary" | "/总结" if rest.is_empty() => {
                match self.handle_learn_summary() {
                    Ok(msg) => {
                        self.messages.push(Message::system(msg));
                    }
                    Err(e) => {
                        self.messages.push(Message::system(format!("⚠ {e}")));
                    }
                }
                true
            }
            "/归档" | "/archive" if rest.is_empty() => {
                self.local_archive();
                true
            }
            // 带参数形态的本地命令
            "/note" | "/笔记" if !rest.is_empty() => {
                self.local_note(&full);
                true
            }
            "/回忆" | "/recall" | "/remember" if !rest.is_empty() => {
                self.local_recall(rest);
                true
            }
            // 其余命令（精确与带参形态同臂处理，与原臂条件等价）
            "/learn" => {
                let arg = full.strip_prefix("/learn").unwrap_or("").trim().to_string();
                match self.handle_learn_command(&arg) {
                    Ok(msg) => {
                        self.messages.push(Message::system(msg));
                    }
                    Err(e) => {
                        self.messages.push(Message::system(format!("⚠ {e}")));
                    }
                }
                true
            }
            "/model" => {
                self.local_model_command(&full);
                true
            }
            "/config" => {
                self.local_config_command(&full);
                true
            }
            "/theme" => {
                self.local_theme_command(&full);
                true
            }
            "/skill" | "/skills" => {
                self.local_skill_command(&full);
                true
            }
            _ => false,
        }
    }

    /// 普通消息兜底（原 `_` 兜底臂逐行保持）：
    /// /plan 前缀包装 → router 模式发 SessionRouter / cmd_tx 发后台任务 / 模拟模式回显。
    ///
    /// 返回 false = 裸 /plan 用法提示（保持输入框与历史不变，对应原 return 语义）。
    pub(super) fn dispatch_plain_message(&mut self, input: &str) -> bool {
        let (is_plan, plan_input) = if let Some(task) = input.strip_prefix("/plan ") {
            (true, task.to_string())
        } else if input == "/plan" {
            self.messages.push(Message::system(
                "用法: /plan <任务描述> — 先输出结构化计划，确认后执行",
            ));
            return false;
        } else {
            (false, input.to_string())
        };

        // 正常消息：发送给 API
        self.messages.push(Message::user(&if is_plan {
            format!(
                "【计划模式】请为以下任务输出一个结构化的执行计划。\n\
                 计划格式：\n\
                 ## 目标\n\
                 ## 涉及文件\n\
                 ## 执行步骤\n\
                 ## 注意事项\n\n\
                 任务描述：{}",
                plan_input
            )
        } else {
            input.to_string()
        }));

        if self.tui_router_mode {
            // TUI 即 channel：进 SessionRouter（与其他通道同一 Agent Loop）
            let content = if is_plan { plan_input } else { input.to_string() };
            if let Some(tx) = &self.channel_inbound_tx {
                let _ = tx.send(InboundMessage::new("tui", "local", content));
                self.running = true;
                self.cancelled_turn = false;
                self.response_start = Some(Instant::now());
                self.stall_warned = false;
                self.streaming_buffer = String::new();
                // 新一轮对话开始 → 回到底部（原滚动位置会让用户看不到新回复）
                self.scroll_offset = 0;
                self.user_scrolled = false;
                self.messages.push(Message::system("⏳ 发送请求中..."));
            } else {
                self.messages.push(Message::system("⚠ 通道未挂接"));
            }
        } else if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(AppCommand::SendMessage(if is_plan {
                plan_input
            } else {
                input.to_string()
            }));
            self.running = true;
            self.cancelled_turn = false;
            self.response_start = Some(Instant::now());
            self.stall_warned = false;
            // 清空旧的计时，显示等待状态
            self.streaming_buffer = String::new();
            self.messages.push(Message::system("⏳ 发送请求中..."));
        } else {
            // 无 API 配置时的模拟模式
            if let Some(dispatcher) = &self.dispatcher {
                // 让用户测试工具调度
                if input.starts_with("/tool ") {
                    let tool_name = input.trim_start_matches("/tool ");
                    if let Some(tool) = dispatcher.registry().get(tool_name) {
                        let tools_info = format!(
                            "工具「{}」: {} (parallel_safe={})",
                            tool.name(),
                            tool.description(),
                            tool.parallel_safe(),
                        );
                        self.messages.push(Message::system(&tools_info));
                    } else {
                        self.messages.push(Message::system(format!(
                            "未知工具。可用: {}",
                            dispatcher.registry().all_names().join(", "),
                        )));
                    }
                } else {
                    let tools = dispatcher.registry().all_names();
                    self.messages.push(Message::assistant(format!(
                        "[模拟模式] 你说: {} \n可用工具: {}",
                        input,
                        tools.join(", "),
                    )));
                }
            }
        }
        true
    }

    /// /model：查看/切换/列出模型（原臂逐行保持；router 模式下白名单命中时已先行转发）
    fn local_model_command(&mut self, full: &str) {
        let rest = full.trim_start_matches("/model ").trim();
        if rest.is_empty() || rest == "/model" {
            let provider_name = self
                .current_config
                .as_ref()
                .and_then(|c| {
                    if c.agent.default_provider.is_empty() {
                        None
                    } else {
                        Some(c.agent.default_provider.as_str())
                    }
                })
                .unwrap_or("deepseek");
            self.messages.push(Message::system(format!(
                "当前模型: {} (provider: {})\n\
                 切换: /model set <模型名称>  ·  列表: /model list",
                self.stats.model, provider_name,
            )));
        } else if let Some(new_model) = rest.strip_prefix("set ") {
            let new_model = new_model.trim();
            if new_model.is_empty() {
                self.messages
                    .push(Message::system("用法: /model set <模型名称>"));
            } else {
                // 更新 config.toml
                match self.set_config_value("api.model", new_model) {
                    Ok(msg) => {
                        self.stats.model = new_model.to_string();
                        // 热切换：通过 cmd_tx 通知后台 task 立即生效
                        if let Some(tx) = &self.cmd_tx {
                            let _ = tx.send(AppCommand::SetModel(new_model.to_string()));
                        }
                        self.messages.push(Message::system(format!(
                            "✅ 模型已切换为: {new_model}（已立即生效）\n{msg}"
                        )));
                    }
                    Err(e) => {
                        self.messages
                            .push(Message::system(format!("⚠ 切换失败: {e}")));
                    }
                }
            }
        } else if rest == "list" {
            // 列出 config.toml 中已配置的 providers 和模型
            let body = if let Some(c) = self.current_config.as_ref() {
                let mut lines = Vec::new();
                for (name, p) in &c.providers {
                    if p.api_key.is_empty() && !matches!(name.as_str(), "ollama" | "lmstudio") {
                        continue;
                    }
                    let model = p.model.clone().unwrap_or_default();
                    if model.is_empty() {
                        lines.push(format!("  · {name}: (使用默认模型)"));
                    } else {
                        lines.push(format!("  · {name}: {model}"));
                    }
                }
                if lines.is_empty() {
                    "(无已配置的 provider)".into()
                } else {
                    lines.join("\n")
                }
            } else {
                "(未加载配置)".into()
            };
            self.messages.push(Message::system(format!(
                "可用模型列表:\n{body}\n切换: /model set <模型名称>"
            )));
        } else {
            self.messages.push(Message::system(
                "用法:\n  /model            — 查看当前模型\n  /model set <名称> — 切换模型（立即生效）\n  /model list       — 列出可用模型"));
        }
    }

    /// /config：查看配置 / 在线修改（原臂逐行保持）
    fn local_config_command(&mut self, full: &str) {
        let rest = full.trim_start_matches("/config ").trim();
        if rest.is_empty() || rest == "/config" {
            let config_path = &self.config_path;
            let cfg = crate::core::Config::load(config_path).unwrap_or_default();
            let has_key = !cfg.api_key.is_empty();
            let key_display = if has_key {
                format!(
                    "sk-...{}",
                    &cfg.api_key[cfg.api_key.len().saturating_sub(4)..]
                )
            } else {
                "未设置".into()
            };
            let raw = std::fs::read_to_string(config_path)
                .unwrap_or_else(|_| "无法读取配置文件".into());
            let info = format!(
                "📁 路径: {}\n\
                 🔑 API Key: {}\n\n\
                 ── config.toml ──\n\
                 {raw}\
                 按 /init 重新配置，或直接编辑 config.toml\n\
                 按 /config set <key> <value> 在线修改配置",
                config_path.display(),
                key_display,
            );
            self.messages.push(Message::system(info));
        } else if let Some(set_cmd) = rest.strip_prefix("set ") {
            let parts: Vec<&str> = set_cmd.splitn(2, ' ').collect();
            if parts.len() < 2 {
                self.messages.push(Message::system(
                    "用法: /config set <key> <value>\n\
                     示例: /config set api.model deepseek-v4-pro\n\
                     /config set request.timeout_secs 120",
                ));
            } else {
                let key = parts[0];
                let value = parts[1];
                match self.set_config_value(key, value) {
                    Ok(msg) => {
                        self.messages.push(Message::system(msg));
                        // 主题变更即时生效（配置已由 set_config_value 保存）
                        if key == "ui.theme" {
                            let outcome = theme::load_in(value, &self.theme_dir);
                            let warning = outcome.warning.clone();
                            let _ = self.apply_theme(outcome.theme, false);
                            if let Some(warning) = warning {
                                self.messages
                                    .push(Message::system(format!("⚠ {warning}")));
                            }
                        }
                    }
                    Err(e) => self
                        .messages
                        .push(Message::system(format!("⚠ 配置修改失败: {e}"))),
                }
            }
        } else {
            self.messages.push(Message::system(
                "支持的子命令:\n  /config       — 查看当前配置\n  /config set <key> <value> — 修改配置项"));
        }
    }

    /// /theme：查看 / 切换 / 管理 TUI 主题（D27）
    ///
    /// 无参数 → 打开选择弹窗（↑↓ 实时预览、Enter 落盘、Esc 回滚）；
    /// 子命令：`list` / `set <name>` / `new <name>` / `reload` / `path` / `syntax`
    fn local_theme_command(&mut self, full: &str) {
        let rest = full.trim_start_matches("/theme").trim();
        if rest.is_empty() {
            self.open_theme_popup();
            return;
        }
        let mut parts = rest.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").trim();
        let arg = parts.next().unwrap_or("").trim();

        match sub {
            "list" => {
                let mut text = String::from("🎨 可用主题:\n");
                for name in theme::BUILTIN_NAMES {
                    let preset = theme::preset(name).expect("内置预设必须存在");
                    let mark = if name == self.theme.name { " ← 当前" } else { "" };
                    text.push_str(&format!(
                        "  • {name}（内置 / {}）{mark}\n",
                        preset.mode.as_str()
                    ));
                }
                let user = theme::list_user_themes(&self.theme_dir);
                if user.is_empty() {
                    text.push_str(&format!(
                        "  （暂无自定义主题；把 .toml 放进 {} 后 /theme reload）",
                        self.theme_dir.display()
                    ));
                } else {
                    for name in user {
                        let mark = if name == self.theme.name { " ← 当前" } else { "" };
                        let path = self.theme_dir.join(format!("{name}.toml"));
                        text.push_str(&format!("  • {name}（{}）{mark}\n", path.display()));
                    }
                }
                self.messages.push(Message::system(text));
            }
            "path" => {
                let _ = std::fs::create_dir_all(&self.theme_dir);
                self.messages.push(Message::system(format!(
                    "📁 主题目录：{}\n新建 .toml 后执行 /theme reload 或 /theme set <名字>",
                    self.theme_dir.display()
                )));
            }
            "reload" => {
                let name = self.theme.name.clone();
                let outcome = theme::load_in(&name, &self.theme_dir);
                let warning = outcome.warning.clone();
                match self.apply_theme(outcome.theme, false) {
                    Ok(()) => {
                        let msg = match warning {
                            Some(w) => format!("⚠ {w}"),
                            None => format!("🎨 已重新加载主题: {name}"),
                        };
                        self.messages.push(Message::system(msg));
                    }
                    Err(e) => self.messages.push(Message::system(format!("⚠ {e}"))),
                }
            }
            "new" => {
                if let Err(e) = theme::validate_name(arg) {
                    self.messages
                        .push(Message::system(format!("⚠ {e}（用法: /theme new <名字>）")));
                    return;
                }
                if theme::is_builtin(arg) {
                    self.messages.push(Message::system(format!(
                        "⚠ `{arg}` 是内置主题保留名，请换一个名字（如 `{arg}-custom`）"
                    )));
                    return;
                }
                let path = self.theme_dir.join(format!("{arg}.toml"));
                if path.exists() {
                    self.messages.push(Message::system(format!(
                        "⚠ 主题文件已存在：{}（直接编辑后用 /theme reload）",
                        path.display()
                    )));
                    return;
                }
                if let Err(e) = std::fs::create_dir_all(&self.theme_dir) {
                    self.messages
                        .push(Message::system(format!("⚠ 创建主题目录失败: {e}")));
                    return;
                }
                let body = theme::scaffold(&self.theme);
                match std::fs::write(&path, body) {
                    Ok(()) => self.messages.push(Message::system(format!(
                        "🎨 已生成主题骨架：{}\n改几行颜色后执行 /theme set {arg}",
                        path.display()
                    ))),
                    Err(e) => self
                        .messages
                        .push(Message::system(format!("⚠ 写入主题文件失败: {e}"))),
                }
            }
            "syntax" => {
                let names = markdown::available_syntax_themes();
                self.messages.push(Message::system(format!(
                    "🖍 可用语法主题（写进主题文件的 syntax = \"...\"）:\n  {}",
                    names.join("\n  ")
                )));
            }
            "set" => {
                if let Err(e) = theme::validate_name(arg) {
                    let hint = self.theme_name_suggestions(arg);
                    self.messages.push(Message::system(if hint.is_empty() {
                        format!("⚠ {e}")
                    } else {
                        format!("⚠ {e}\n相近主题: {hint}")
                    }));
                    return;
                }
                let outcome = theme::load_in(arg, &self.theme_dir);
                if let Some(warning) = outcome.warning {
                    self.messages
                        .push(Message::system(format!("⚠ {warning}（主题未切换）")));
                    return;
                }
                match self.apply_theme(outcome.theme, true) {
                    Ok(()) => self
                        .messages
                        .push(Message::system(format!("🎨 已切换主题: {arg}"))),
                    Err(e) => self
                        .messages
                        .push(Message::system(format!("⚠ {e}"))),
                }
            }
            other => {
                let hint = self.theme_name_suggestions(other);
                self.messages.push(Message::system(format!(
                    "未知子命令: /theme {other}\n\
                     用法: /theme            打开主题选择弹窗\n\
                     /theme list              列出可用主题\n\
                     /theme set <名字>        切换并保存\n\
                     /theme new <名字>        生成自定义主题骨架\n\
                     /theme reload            重新读取当前主题文件\n\
                     /theme path              显示主题目录\n\
                     /theme syntax            列出语法高亮主题{}",
                    if hint.is_empty() {
                        String::new()
                    } else {
                        format!("\n相近主题: {hint}")
                    }
                )));
            }
        }
    }

    /// 相近主题名提示（`/theme set` 打错时给建议）
    fn theme_name_suggestions(&self, input: &str) -> String {
        let needle = input.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return String::new();
        }
        let mut candidates: Vec<String> = theme::BUILTIN_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect();
        candidates.extend(theme::list_user_themes(&self.theme_dir));
        candidates
            .into_iter()
            .filter(|name| {
                let lower = name.to_ascii_lowercase();
                lower.starts_with(&needle) || lower.contains(&needle)
            })
            .take(3)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// 打开主题选择弹窗：内置 + 自定义，选中当前项
    fn open_theme_popup(&mut self) {
        let mut items: Vec<SelectionItem> = theme::BUILTIN_NAMES
            .iter()
            .map(|name| {
                let hint = if *name == self.theme.name {
                    "内置 · 当前"
                } else {
                    "内置"
                };
                SelectionItem::new(*name, hint)
            })
            .collect();
        for name in theme::list_user_themes(&self.theme_dir) {
            let hint = if name == self.theme.name {
                "自定义 · 当前"
            } else {
                "自定义"
            };
            items.push(SelectionItem::new(name, hint));
        }
        let selected = items
            .iter()
            .position(|item| item.label == self.theme.name)
            .unwrap_or(0);
        let mut popup = SelectionPopup::new("选择主题", items);
        popup.select_index(selected);
        self.theme_before_popup = Some(self.theme.clone());
        self.selection = Some(popup);
        self.selection_kind = SelectionKind::Theme;
        self.input_mode = InputMode::Selection;
    }

    /// 主题弹窗的实时预览：只改内存，不落盘
    pub(super) fn preview_theme_selection(&mut self) {
        if self.selection_kind != SelectionKind::Theme {
            return;
        }
        let Some(name) = self
            .selection
            .as_ref()
            .and_then(|popup| popup.selected_item())
            .map(|item| item.label.clone())
        else {
            return;
        };
        let outcome = theme::load_in(&name, &self.theme_dir);
        let _ = self.apply_theme(outcome.theme, false);
    }

    /// /skill /skills：无参数显示技能列表；带参数解析 8 个子命令
    /// list/create/optimize|suggest/search/edit|update|patch/delete/pin/unpin（原两臂逐行保持）
    fn local_skill_command(&mut self, full: &str) {
        if full == "/skill" || full == "/skills" {
            let skill_list = self
                .skill_engine
                .as_ref()
                .map(|se| {
                    se.lock()
                        .map(|engine| {
                            let skills = engine.list();
                            if skills.is_empty() {
                                "暂无技能。使用 /skill create <名称> 创建新技能。".into()
                            } else {
                                let mut out = format!("可用技能 ({}):", skills.len());
                                for s in &skills {
                                    out.push_str(&format!(
                                        "\n  {} ({}) · 使用 {} 次 · 成功率 {:.0}%",
                                        s.name,
                                        s.model.as_deref().unwrap_or("flash"),
                                        s.use_count,
                                        s.success_rate() * 100.0,
                                    ));
                                }
                                out
                            }
                        })
                        .unwrap_or_else(|e| format!("技能引擎错误: {e}"))
                })
                .unwrap_or_else(|| "技能系统未初始化".into());
            self.messages.push(Message::system(skill_list));
            return;
        }
        let rest = full
            .trim_start_matches("/skill ")
            .trim_start_matches("/skills ");
        let parts: Vec<&str> = rest.splitn(2, ' ').collect();
        let action = parts[0];
        let arg = parts.get(1).copied().unwrap_or("");
        match action {
            "list" => {
                // 复用上面的展示逻辑
                let list = self
                    .skill_engine
                    .as_ref()
                    .map(|se| {
                        se.lock()
                            .map(|engine| {
                                let skills = engine.list();
                                if skills.is_empty() {
                                    "暂无技能".into()
                                } else {
                                    let mut out = format!("技能列表 ({}):", skills.len());
                                    for s in &skills {
                                        out.push_str(&format!(
                                            "\n  {} · {}次 · {:.0}%",
                                            s.name,
                                            s.use_count,
                                            s.success_rate() * 100.0,
                                        ));
                                    }
                                    out
                                }
                            })
                            .unwrap_or_else(|e| format!("错误: {e}"))
                    })
                    .unwrap_or_else(|| "技能系统未初始化".into());
                self.messages.push(Message::system(list));
            }
            "create" if !arg.is_empty() => {
                let name = arg.to_string();
                if let Some(ref se) = self.skill_engine {
                    if let Ok(mut engine) = se.lock() {
                        let default_body = format!(
                            "---\nname: {name}\ndescription: 新技能\nallowed_tools:\n  - read_file\n  - search_content\nrun_as: subagent\n---\n\n# {name}\n\n请描述此技能的功能"
                        );
                        match engine.create(&name, &default_body, &"rhermes", crate::agent::RunAs::Subagent) {
                            Ok(_) => self.messages.push(Message::system(
                                format!("✅ 技能「{name}」已创建。编辑 skills/{name}.md 来定义内容。"))),
                            Err(e) => self.messages.push(Message::system(
                                format!("⚠ 创建失败: {e}"))),
                        }
                    }
                } else {
                    self.messages.push(Message::system("⚠ 技能系统未初始化"));
                }
            }
            "optimize" | "suggest" => {
                let suggestions = self
                    .skill_engine
                    .as_ref()
                    .map(|se| {
                        se.lock()
                            .map(|engine| engine.suggest_optimizations().join("\n"))
                            .unwrap_or_else(|e| format!("错误: {e}"))
                    })
                    .unwrap_or_else(|| "技能系统未初始化".into());
                self.messages.push(Message::system(format!(
                    "📊 进化建议:\n{}",
                    suggestions
                )));
            }
            "search" if !arg.is_empty() => {
                let query = arg;
                if let Some(ref se) = self.skill_engine {
                    if let Ok(engine) = se.lock() {
                        let results = engine.search(query);
                        if results.is_empty() {
                            self.messages.push(Message::system(format!(
                                "未找到与「{query}」相关的技能"
                            )));
                        } else {
                            let mut out = format!("搜索结果 ({}):", results.len());
                            for s in &results {
                                out.push_str(&format!(
                                    "\n  {} · {:.0}%",
                                    s.name,
                                    s.success_rate() * 100.0
                                ));
                            }
                            self.messages.push(Message::system(out));
                        }
                    }
                }
            }
            "edit" | "update" | "patch" if !arg.is_empty() => {
                let parts: Vec<&str> = arg.splitn(2, ' ').collect();
                let target_name = parts[0];
                // 剩余作为新的 body 内容
                let new_body = parts.get(1).copied().unwrap_or("");
                if new_body.is_empty() {
                    self.messages.push(Message::system(
                        "用法: /skill edit <名称> <新的正文内容>",
                    ));
                } else if let Some(ref se) = self.skill_engine {
                    if let Ok(mut engine) = se.lock() {
                        match engine.update_skill(
                            target_name,
                            None,
                            Some(new_body),
                            None,
                            None,
                        ) {
                            Ok(_) => self.messages.push(Message::system(format!(
                                "✅ 技能「{target_name}」已更新（补丁进化）"
                            ))),
                            Err(e) => self
                                .messages
                                .push(Message::system(format!("⚠ 更新失败: {e}"))),
                        }
                    }
                }
            }
            "delete" if !arg.is_empty() => {
                let name = arg;
                if let Some(ref se) = self.skill_engine {
                    if let Ok(mut engine) = se.lock() {
                        match engine.delete(name) {
                            Ok(true) => self.messages.push(Message::system(
                                format!("🗑 技能「{name}」已删除"),
                            )),
                            Ok(false) => self.messages.push(Message::system(
                                format!("⚠ 技能「{name}」不存在"),
                            )),
                            Err(e) => self
                                .messages
                                .push(Message::system(format!("⚠ 删除失败: {e}"))),
                        }
                    }
                }
            }
            "pin" if !arg.is_empty() => {
                let name = arg;
                if let Some(ref se) = self.skill_engine {
                    if let Ok(mut engine) = se.lock() {
                        let pinned = engine.is_pinned(&name);
                        if pinned {
                            self.messages.push(Message::system(format!(
                                "📌 技能「{name}」已被钉住"
                            )));
                        } else {
                            match engine.set_pinned(&name, true) {
                                Ok(()) => self.messages.push(Message::system(
                                    format!("📌 技能「{name}」已钉住，curator 将跳过此技能"))),
                                Err(e) => self.messages.push(Message::system(
                                    format!("⚠ 钉住失败: {e}"))),
                            }
                        }
                    }
                }
            }
            "unpin" if !arg.is_empty() => {
                let name = arg;
                if let Some(ref se) = self.skill_engine {
                    if let Ok(mut engine) = se.lock() {
                        match engine.set_pinned(&name, false) {
                            Ok(()) => self.messages.push(Message::system(format!(
                                "📌 技能「{name}」已取消钉住"
                            ))),
                            Err(e) => self.messages.push(Message::system(format!(
                                "⚠ 取消钉住失败: {e}"
                            ))),
                        }
                    }
                }
            }
            _ => {
                self.messages.push(Message::system(
                    "用法:\n  /skill list            — 列出所有技能\n  /skill create <名称>  — 创建新技能\n  /skill search <关键词> — 搜索技能\n  /skill delete <名称>  — 删除技能"));
            }
        }
    }

    /// /note <内容> /笔记 <内容>：记录关键笔记到 MEMORY.md（原臂逐行保持）
    fn local_note(&mut self, full: &str) {
        let note = full
            .trim_start_matches("/note ")
            .trim_start_matches("/笔记 ")
            .trim();
        if note.is_empty() {
            self.messages
                .push(Message::system("用法: /note <内容>  — 记录一条笔记到 MEMORY.md"));
        } else {
            // TUI 本地会话的记忆作用域：旧全局文件存在时继续写它，否则写 scopes/tui-local
            let (_, md_path) = crate::agent::resolve_memory_files(
                &self.memories_dir,
                crate::agent::TUI_SCOPE,
            );
            if let Some(dir) = md_path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M");
            let entry = format!("§ [{}] {}", now, note);
            let mut content = crate::tools::memory_read_all(&md_path);
            content.push_str(&entry);
            content =
                crate::tools::memory_truncate_by_section(&content, self.max_memory_md_chars);
            let _ = crate::tools::memory_atomic_write(&md_path, &content);
            self.messages
                .push(Message::system("📝 笔记已保存到 MEMORY.md"));
        }
    }

    /// /回忆 /recall /remember <关键词>：跨会话记忆搜索
    ///
    /// 只接收**参数部分**（命令名已在分发处剥离），避免把 `/recall` 当成检索关键词。
    fn local_recall(&mut self, rest: &str) {
        let query = rest.trim();
        if query.is_empty() {
            self.messages.push(Message::system("用法: /回忆 <关键词>"));
        } else if let Some(ref mem) = self.memory {
            if let Ok(mem_lock) = mem.lock() {
                match mem_lock.search_scoped(crate::agent::TUI_SCOPE, query, 10) {
                    Ok(results) if results.is_empty() => {
                        self.messages.push(Message::system(format!(
                            "未找到与「{}」相关的记忆",
                            query
                        )));
                    }
                    Ok(results) => {
                        self.messages.push(Message::system(format!(
                            "找到 {} 条相关记忆:",
                            results.len()
                        )));
                        for entry in &results {
                            self.messages.push(Message::system(format!(
                                "  [{:.9}] {}",
                                entry.memory_type.as_str(),
                                entry.content.lines().next().unwrap_or(""),
                            )));
                        }
                    }
                    Err(e) => {
                        self.messages
                            .push(Message::system(format!("搜索失败: {e}")));
                    }
                }
            }
        } else {
            self.messages.push(Message::system("记忆系统未初始化"));
        }
    }

    /// /归档 /archive：当前对话摘要存入长期记忆（原臂逐行保持）
    fn local_archive(&mut self) {
        let text: String = self
            .messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| {
                format!(
                    "{}: {}",
                    match m.role {
                        Role::User => "用户",
                        Role::Assistant => "AI",
                        Role::System => "系统",
                    },
                    m.content
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            self.messages.push(Message::system("没有可归档的对话内容"));
        } else if let Some(ref mem) = self.memory {
            if let Ok(mut mem_lock) = mem.lock() {
                let preview: String = text.chars().take(500).collect();
                let summary = format!("【会话摘要】\n{}", preview);
                match mem_lock.remember_scoped(
                    &summary,
                    &["归档", "会话"],
                    "rhermes",
                    crate::agent::TUI_SCOPE,
                ) {
                    Ok(_) => {
                        self.messages
                            .push(Message::system("✅ 当前对话已归档到长期记忆"));
                    }
                    Err(e) => {
                        self.messages
                            .push(Message::system(format!("归档失败: {e}")));
                    }
                }
            }
        } else {
            self.messages.push(Message::system("记忆系统未初始化"));
        }
    }

    /// 生成 /help 文本（P1 重写：快捷键与实际键位一致 + 命令清单由统一注册表生成）
    pub(super) fn help_text() -> String {
        let mut text = String::from(
            "快捷键:
  Enter         — 提交输入
  Shift+Enter / Ctrl+J — 换行（多行输入）
  ↑ / ↓         — 有命令建议时选择建议；多行时先在行间移动光标（首行↑/末行↓才浏览历史）
  Tab           — 命令补全 / 循环切换建议
  PageUp/PgDn   — 滚动对话（每次 10 行）
  ←→ / Home/End — 移动光标（按字符）
  Ctrl+T        — 打开完整会话记录（含完整工具输出）
  Ctrl+C        — 取消运行中的任务（空闲时不退出）
  Ctrl+Q        — 退出程序（普通模式）
  Esc           — 关闭弹窗 / 取消选择",
        );
        for (label, source) in [
            (
                "本地命令（TUI 直接处理）",
                command_registry::CommandSource::Local,
            ),
            (
                "Router 命令（router 模式下转发 SessionRouter）",
                command_registry::CommandSource::Router,
            ),
        ] {
            text.push_str(&format!("\n\n{label}:\n"));
            for entry in command_registry::commands() {
                if entry.source != source {
                    continue;
                }
                let aliases = if entry.aliases.is_empty() {
                    String::new()
                } else {
                    format!("（别名: {}）", entry.aliases.join(" "))
                };
                text.push_str(&format!(
                    "  {} — {}{}\n",
                    entry.name, entry.description, aliases
                ));
            }
        }
        // P3：选择弹窗提示
        text.push_str("\n\n提示:\n  /model use（不带参数）— 弹窗选择提供商");
        // 1.9：工具按关键词下发，机制要在 /help 里说清楚
        text.push_str(
            "\n\n工具下发:\n  常驻工具每轮都下发，其余按消息关键词启用；/tools 查看完整规则",
        );
        // 去掉末尾多余换行
        while text.ends_with('\n') {
            text.pop();
        }
        text
    }

    /// 取思考流尾部 ≤max_lines 行（流式预览用；None = 无有效内容）
    pub(super) fn thinking_tail(buffer: &str, max_lines: usize) -> Option<String> {
        let lines: Vec<&str> = buffer.lines().collect();
        if lines.is_empty() {
            return None;
        }
        let start = lines.len().saturating_sub(max_lines);
        Some(lines[start..].join("\n"))
    }

    /// Set a config value by dotted key path (e.g. "api.model" -> deepseek-v4-pro)
    pub(super) fn set_config_value(&self, key: &str, value: &str) -> Result<String, String> {
        let config_path = &self.config_path;
        let mut cfg =
            crate::core::Config::load(config_path).map_err(|e| format!("加载配置失败: {e}"))?;

        match key {
            "api.model" => {
                cfg.api.model = value.to_string();
                // 同步到当前激活的 provider
                let provider_name = if cfg.agent.default_provider.is_empty() {
                    "deepseek"
                } else {
                    &cfg.agent.default_provider
                };
                if let Some(p) = cfg.providers.get_mut(provider_name) {
                    p.model = Some(value.to_string());
                }
            }
            "api.base_url" => cfg.api.base_url = value.to_string(),
            "request.timeout_secs" => {
                cfg.request.timeout_secs =
                    value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "request.max_retries" => {
                cfg.request.max_retries =
                    value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "memory.max_memory_md_chars" => {
                cfg.memory.max_memory_md_chars =
                    value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "memory.user_profile_enabled" => {
                cfg.memory.user_profile_enabled = value
                    .parse()
                    .map_err(|_| format!("无效的布尔值: {value}，请输入 true 或 false"))?;
            }
            "display.tool_result_max_chars" => {
                cfg.display.tool_result_max_chars =
                    value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "ui.theme" => {
                theme::validate_name(value)
                    .map_err(|e| format!("{e}（示例: /config set ui.theme nord）"))?;
                // 只改一个键，走定向改写以保留用户注释（不走整份 save）
                theme::persist_selection(config_path, value)?;
                return Ok(format!(
                    "✅ 已更新 ui.theme = {value}\n配置已保存到 {}\n主题已即时生效",
                    config_path.display()
                ));
            }
            "agent.max_rounds" => {
                cfg.agent.max_rounds = value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "agent.compression_ratio" => {
                cfg.agent.compression_ratio =
                    value.parse().map_err(|_| format!("无效的数字: {value}"))?;
            }
            "debug.enabled" => {
                cfg.debug.enabled = value
                    .parse()
                    .map_err(|_| format!("无效的布尔值: {value}，请输入 true 或 false"))?;
            }
            _ => {
                return Err(format!(
                    "不支持的配置项: {key}\n支持的项: api.model, api.base_url, request.timeout_secs, request.max_retries, memory.max_memory_md_chars, memory.user_profile_enabled, display.tool_result_max_chars, agent.max_rounds, agent.compression_ratio, debug.enabled"
                ));
            }
        }

        cfg.save(config_path)
            .map_err(|e| format!("保存配置失败: {e}"))?;

        Ok(format!(
            "✅ 已更新 {key} = {value}\n配置已保存到 {}\n重启程序后生效（部分配置支持热重载）",
            config_path.display()
        ))
    }
}
