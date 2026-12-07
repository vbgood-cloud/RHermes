//! ACP 会话级 MCP Server 接入 (D26 P1 / S1)
//!
//! `session/new` 请求可下发 `mcpServers`（协议 `McpServer` 枚举：Http/Sse/Stdio）。
//! 本模块把其中 **Stdio 传输**（协议规定所有 Agent 必须支持）转换为会话内可用的
//! 工具，全部复用现有 MCP 栈，不重写协议帧：
//!
//! - ACP stdio 配置（command/args/env）→ [`McpServerConfig`]（stdio 形态）
//!   → [`McpAdapter::connect`]（initialize 握手 + tools/list + 通知后台 task）
//!   → [`McpRemoteTool`] 包装（`mcp__{server}__{tool}`，execute 转发 `tools/call`，
//!   失败自动重连一次）
//! - Http / Sse 传输暂不支持（Agent 能力未声明 mcp_capabilities.http/sse）：
//!   `tracing::warn` + 跳过，不阻断建会话
//!
//! 生命周期：接入成功的适配器收进 [`SessionMcp`]，由 `AcpSession` 持有——
//! ACP 连接结束时统一 `shutdown_all()`（复用现有 `McpAdapter::shutdown`）；
//! 兜底：`SessionMcp::drop` 在仍有 tokio 运行时的情况下派生后台任务收尾，
//! 进程退出路径则由 `McpTransport::Drop` 同步 kill stdio 子进程，不泄漏孤儿进程。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::schema::{McpServer, McpServerStdio};

use crate::core::McpServerConfig;
use crate::mcp::{McpAdapter, McpRemoteTool};
use crate::tools::ToolRegistry;

/// 单个 server 接入超时：卡死的 server 不阻断建会话
/// （`McpTransport::send_request` 内部超时 120s，这里收紧到 60s）
const ATTACH_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// 会话级 MCP 适配器集合
// ---------------------------------------------------------------------------

/// 会话级 MCP 适配器集合（挂在 `AcpSession` 上，连接随会话存活）
#[derive(Default)]
pub struct SessionMcp {
    /// 接入成功的适配器（与注册表中的 `McpRemoteTool` 共享同一 Arc）
    adapters: Vec<Arc<McpAdapter>>,
    /// 模型可见性桥接用：`- mcp__server__tool: 描述` 行
    tool_briefs: Vec<String>,
}

impl SessionMcp {
    /// 会话级工具清单行（供易失注记告知模型）
    pub fn tool_briefs(&self) -> &[String] {
        &self.tool_briefs
    }

    /// 关闭所有 MCP 连接（复用现有 `McpAdapter::shutdown`；ACP 连接结束时调用）
    pub async fn shutdown_all(&self) {
        for adapter in &self.adapters {
            if let Err(e) = adapter.shutdown().await {
                tracing::warn!("MCP [{}] 会话级连接关闭失败: {e}", adapter.server_name());
            }
        }
    }
}

impl Drop for SessionMcp {
    fn drop(&mut self) {
        // 兜底收尾：会话对象未经 shutdown_all 直接丢弃时（P0 无 session/unload
        // 协议，正常路径只有进程退出会走到这里），若仍有 tokio 运行时则派生
        // 后台任务做异步 shutdown；无运行时（进程退出阶段）则依赖
        // McpTransport::Drop 的同步 start_kill 处理 stdio 子进程。
        if self.adapters.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let adapters = self.adapters.clone();
            handle.spawn(async move {
                for adapter in adapters {
                    let _ = adapter.shutdown().await;
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------
// 接入入口
// ---------------------------------------------------------------------------

/// 把 `session/new` 下发的 mcpServers 逐个接入会话注册表
///
/// 返回更新后的注册表 + 会话级适配器集合（调用方挂到 `AcpSession` 上）。
/// 单个 server 失败只 `tracing::warn` + 跳过，不阻断建会话；
/// `mcp_servers` 为空数组时直接原样返回注册表，行为与现状完全一致。
pub async fn attach_mcp_servers(
    servers: &[McpServer],
    mut registry: ToolRegistry,
) -> (ToolRegistry, SessionMcp) {
    let mut attached = SessionMcp::default();
    for server in servers {
        match server {
            // stdio：协议规定必须支持 → 接入
            McpServer::Stdio(stdio) => match attach_stdio_server(stdio, &mut registry).await {
                Ok((adapter, briefs)) => {
                    attached.adapters.push(adapter);
                    attached.tool_briefs.extend(briefs);
                }
                Err(e) => {
                    tracing::warn!("ACP 会话 MCP [{}] 接入失败，跳过: {e}", stdio.name);
                }
            },
            // http / sse：暂不支持（Agent 能力未声明 mcp_capabilities）→ warn + 跳过
            McpServer::Http(h) => tracing::warn!(
                "ACP 会话 MCP [{}] 为 http 传输，暂不支持（当前仅支持 stdio），跳过",
                h.name
            ),
            McpServer::Sse(s) => tracing::warn!(
                "ACP 会话 MCP [{}] 为 sse 传输，暂不支持（当前仅支持 stdio），跳过",
                s.name
            ),
            // Acp 变体仅在 unstable_mcp_over_acp feature 下存在；enum 标记
            // #[non_exhaustive]，必须保留通配臂
            _ => {}
        }
    }
    (registry, attached)
}

/// 接入单个 stdio server：连接 + tools/list + 工具包装进注册表
///
/// 返回 (适配器, 工具清单行)；失败返回 Err(String)。
async fn attach_stdio_server(
    stdio: &McpServerStdio,
    registry: &mut ToolRegistry,
) -> Result<(Arc<McpAdapter>, Vec<String>), String> {
    let name = stdio.name.clone();
    // ACP stdio 配置 → 现有配置驱动的 stdio 形态（command/args/env 一一对应；
    // env 为「在继承环境之上追加」语义，与 spawn_stdio 的 envs() 行为一致）
    let config = McpServerConfig {
        command: Some(stdio.command.to_string_lossy().to_string()),
        args: stdio.args.clone(),
        env: stdio
            .env
            .iter()
            .map(|e| (e.name.clone(), e.value.clone()))
            .collect(),
        url: None,
        message_url: None,
        headers: HashMap::new(),
        server_type: "stdio".into(),
        // ACP 下发无并行配置：安全缺省 = 串行（与 config 驱动的 serde 缺省一致）
        parallel_safe: false,
        tool_parallel_safe: HashMap::new(),
    };

    // 超时包裹：单个 server 卡死最多拖 60s，之后 warn + 跳过
    let adapter =
        tokio::time::timeout(ATTACH_TIMEOUT, McpAdapter::connect(name.clone(), &config))
            .await
            .map_err(|_| format!("连接超时（{}s）", ATTACH_TIMEOUT.as_secs()))?
            .map_err(|e| e.to_string())?;
    let adapter = Arc::new(adapter);

    let parallel_safe = adapter.parallel_safe();
    let per_tool: HashMap<String, bool> = HashMap::new();
    let mut briefs = Vec::new();
    for info in adapter.tools() {
        let remote = McpRemoteTool::new(
            &name,
            &info.original_name,
            info.description.clone(),
            info.input_schema.clone(),
            Arc::clone(&adapter),
            parallel_safe,
            &per_tool,
        );
        // 同名覆盖语义与会话注册表一致：与进程级配置驱动的 mcp__ 工具或
        // 同名 server 重复时，以后注册的本会话工具为准
        let taken = std::mem::take(registry);
        *registry = taken.register(remote);
        briefs.push(format!(
            "- mcp__{}__{}: {}",
            name,
            info.original_name,
            if info.description.is_empty() {
                "(无描述)"
            } else {
                info.description.as_str()
            }
        ));
    }

    // resources → 两个工具（resources/list 成功才注册；不支持则静默跳过）
    let resource_source: Arc<dyn crate::mcp::McpResourceSource> = adapter.clone();
    if crate::mcp::register_resource_tools(registry, &name, resource_source).await {
        briefs.push(format!(
            "- mcp__{name}__list_resources: 列出该 Server 暴露的资源（只读）"
        ));
        briefs.push(format!(
            "- mcp__{name}__read_resource: 读取资源内容（参数 uri，URI 来自 list_resources）"
        ));
    }

    tracing::info!(
        "ACP 会话 MCP [{}] 已接入 {} 个工具 (command={})",
        name,
        briefs.len(),
        config.command.as_deref().unwrap_or("?")
    );
    Ok((adapter, briefs))
}
