//! rhermes-gui — RHermes 图形客户端（独立程序）
//!
//! 定位（方案 A：独立客户端 + gateway gui 通道）：
//! - 薄客户端：只负责「开一个原生观感的窗口 + 托管聊天页面」，大脑在 gateway 进程
//! - 与 rhermes.exe 同目录部署（e:\ai\new\），但互不干扰：
//!   - 不读写 `home/`（不触碰 gateway 的会话/记忆/技能数据）
//!   - 自带独立配置 `gui.toml`（backend 地址 + 访问令牌 + 本机端口）
//! - 页面通过 WebSocket 直连 gateway 的 gui 通道（ws://127.0.0.1:8790/ws）
//! - 本地 HTTP 只做两件事：托管内嵌单文件页面 + 暴露 /gui-config 供页面取连接参数
//!
//! 启动流程：
//! 1. 读 gui.toml（无则生成默认模板）
//! 2. 探测 gateway gui 通道是否在线（WS 握手探测）
//! 3. 启动本机 HTTP 服务（默认 127.0.0.1:8791）
//! 4. 自动打开 Edge/Chrome --app 窗口（无边框，观感如原生应用）
//!
//! 子命令：
//! - （无）启动图形客户端
//! - `check` 只做健康检查并打印结果（供脚本/排查用）

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 配置（gui.toml，与 rhermes-gui.exe 同目录）
// ---------------------------------------------------------------------------

/// 客户端配置
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuiClientConfig {
    /// gateway gui 通道地址（不含 /ws 路径）
    backend_ws: String,
    /// 访问令牌（与 gateway 同目录 .env 的 GUI_TOKEN 一致；空 = 不校验）
    token: String,
    /// 本机 HTTP 服务端口（页面托管）
    http_port: u16,
    /// 启动时自动打开浏览器窗口
    auto_open_browser: bool,
}

impl Default for GuiClientConfig {
    fn default() -> Self {
        Self {
            backend_ws: "ws://127.0.0.1:8790".into(),
            token: String::new(),
            http_port: 8791,
            auto_open_browser: true,
        }
    }
}

/// 读取 gui.toml；不存在时生成默认模板并返回默认值
fn load_config(config_path: &PathBuf) -> Result<GuiClientConfig, String> {
    match std::fs::read_to_string(config_path) {
        Ok(content) => toml::from_str(&content).map_err(|e| format!("gui.toml 解析失败: {e}")),
        Err(_) => {
            let cfg = GuiClientConfig::default();
            let template = format!(
                "# rhermes-gui 客户端配置（与 rhermes-gui.exe 同目录）\n\
                 # gateway 的 gui 通道地址（rhermes config.toml [channels.gui] 决定）\n\
                 backend_ws = \"ws://127.0.0.1:8790\"\n\
                 # 访问令牌：与 gateway 同目录 .env 的 GUI_TOKEN 保持一致（空 = 不校验）\n\
                 token = \"\"\n\
                 # 本机页面服务端口\n\
                 http_port = 8791\n\
                 # 启动时自动打开浏览器窗口\n\
                 auto_open_browser = true\n"
            );
            if std::fs::write(config_path, &template).is_ok() {
                println!("📝 已生成默认配置: {}", config_path.display());
            }
            Ok(cfg)
        }
    }
}

// ---------------------------------------------------------------------------
// 健康检查：TCP 探测 gateway gui 端口（避免真 WS 握手的协议细节）
// ---------------------------------------------------------------------------

/// 探测 backend 是否可连（1.5s 超时）
async fn backend_alive(backend_ws: &str) -> bool {
    let host_port = backend_ws
        .trim_start_matches("ws://")
        .trim_start_matches("wss://")
        .trim_end_matches('/')
        .to_string();
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.to_string()),
        None => return false,
    };
    let addr = format!("{host}:{port}");
    match tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    {
        Ok(Ok(_)) => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() {
    // 初始化日志（人类可读紧凑格式，避免 env-filter 未设置时全 WARN 噪音）
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .compact()
        .init();

    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");

    // exe 同目录（可移动模式：gui.toml 与 rhermes-gui.exe 放一起）
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let config_path = exe_dir.join("gui.toml");

    match cmd {
        "check" => {
            let cfg = match load_config(&config_path) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("❌ {e}");
                    std::process::exit(1);
                }
            };
            let alive = backend_alive(&cfg.backend_ws).await;
            if alive {
                println!("✅ gateway GUI 通道在线: {}", cfg.backend_ws);
            } else {
                println!("❌ gateway GUI 通道不可达: {}", cfg.backend_ws);
                println!(
                    "   请先启动: rhermes gateway start（并确认 config.toml [channels.gui] enabled = true）"
                );
                std::process::exit(2);
            }
        }
        "" => {
            if let Err(e) = run_app(config_path).await {
                eprintln!("❌ rhermes-gui: {e}");
                std::process::exit(1);
            }
        }
        other => {
            eprintln!("未知子命令: {other}\n用法: rhermes-gui [check]");
            std::process::exit(1);
        }
    }
}

/// 主流程：加载配置 → 启动页面服务 → （可选）开浏览器窗口
async fn run_app(config_path: PathBuf) -> Result<(), String> {
    let cfg = load_config(&config_path)?;
    let alive = backend_alive(&cfg.backend_ws).await;

    println!("╔══════════════════════════════════════════╗");
    println!("║        RHermes GUI 图形客户端            ║");
    println!("╚══════════════════════════════════════════╝");
    println!(
        "  后端: {} [{}]",
        cfg.backend_ws,
        if alive { "在线 ✅" } else { "离线 ❌" }
    );
    println!("  页面: http://127.0.0.1:{}", cfg.http_port);
    if !alive {
        println!();
        println!("  ⚠ gateway 未运行。页面会显示「未连接」状态。");
        println!("    启动方式: 同目录执行 rhermes gateway start");
        println!("    （或在页面内点击「启动后端」按钮一键拉起）");
    }
    println!();

    // 页面连接参数（HTTP /gui-config 返回；token 不回传明文，只回传是否启用）
    let client_cfg = serde_json::json!({
        "backend_ws": cfg.backend_ws,
        "token_required": !cfg.token.is_empty(),
        "backend_alive": alive,
    });
    let cfg_json = client_cfg.to_string();

    let port = cfg.http_port;
    let backend_ws = cfg.backend_ws.clone();
    let exe_dir_clone = exe_dir_of(&config_path);

    // HTTP 路由：/ 页面，/gui-config 连接参数，/start-backend 一键拉起 gateway
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route(
            "/",
            get(|| async { axum::response::Html(rhermes::channel::gui::GUI_PAGE_HTML) }),
        )
        .route(
            "/gui-config",
            get(move || {
                let body = cfg_json.clone();
                async move {
                    axum::Json(serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default())
                }
            }),
        )
        .route(
            "/start-backend",
            post(move || async move { start_gateway(&exe_dir_clone, &backend_ws).await }),
        );

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("端口 {port} 绑定失败: {e}（被占用？可在 gui.toml 改 http_port）"))?;

    // 自动开浏览器窗口（先起服务再开窗，避免竞态）
    if cfg.auto_open_browser {
        let url = format!("http://127.0.0.1:{port}");
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            open_app_window(&url);
        });
    }

    println!("🚀 rhermes-gui 已就绪，浏览器窗口即将打开（Ctrl+C 退出）");
    axum::serve(listener, app)
        .await
        .map_err(|e| format!("HTTP 服务错误: {e}"))
}

fn exe_dir_of(config_path: &PathBuf) -> PathBuf {
    config_path
        .parent()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 一键拉起同目录 rhermes.exe gateway start（DETACHED，不阻塞本进程）
async fn start_gateway(
    exe_dir: &std::path::Path,
    backend_ws: &str,
) -> axum::Json<serde_json::Value> {
    if backend_alive(backend_ws).await {
        return axum::Json(serde_json::json!({"ok": true, "message": "gateway 已在线"}));
    }
    let rhermes = exe_dir.join("rhermes.exe");
    if !rhermes.exists() {
        return axum::Json(serde_json::json!({
            "ok": false,
            "message": format!("未找到 {}", rhermes.display()),
        }));
    }
    // 生成 start 命令脚本后台执行（gateway start 是前台进程，需脱离本进程生命周期）
    let bat = exe_dir.join("gui-start-gateway.bat");
    let bat_content = format!(
        "@echo off\r\nstart \"RHermes Gateway\" /D \"{}\" \"{}\" gateway start\r\n",
        exe_dir.display(),
        rhermes.display(),
    );
    if std::fs::write(&bat, bat_content).is_err() {
        return axum::Json(serde_json::json!({"ok": false, "message": "写启动脚本失败"}));
    }
    match std::process::Command::new("cmd")
        .args(["/C", &bat.display().to_string()])
        .spawn()
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&bat); // 用完即删
            axum::Json(serde_json::json!({
                "ok": true,
                "message": "gateway 启动中…请等几秒后页面会自动重连",
            }))
        }
        Err(e) => axum::Json(serde_json::json!({"ok": false, "message": format!("拉起失败: {e}")})),
    }
}

/// 打开 Edge/Chrome --app 窗口（无边框，观感如原生应用）
fn open_app_window(url: &str) {
    // 依序探测 Edge / Chrome
    let candidates: Vec<PathBuf> = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();

    for exe in candidates {
        if exe.exists() {
            match std::process::Command::new(&exe)
                .arg("--app")
                .arg(format!("--window-size=1100,760"))
                .arg(url)
                .spawn()
            {
                Ok(_) => {
                    tracing::info!("已打开应用窗口: {}", exe.display());
                    return;
                }
                Err(e) => tracing::warn!("启动 {} 失败: {e}", exe.display()),
            }
        }
    }

    // 兜底：系统默认浏览器
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    tracing::info!("未找到 Edge/Chrome，已用系统默认浏览器打开");
}
