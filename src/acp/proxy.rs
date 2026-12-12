//! fs/terminal 代理工具 + 权限闸门 (D26 P1，D1/D2 决策落地)
//!
//! 客户端声明 fs/terminal 能力时，文件与命令类工具**代理给编辑器执行**
//! （编辑器可展示 diff、应用更改、内置终端可见）；未声明能力时回退内置实现。
//!
//! 权限闸门（D2 标准分级）：写文件与执行命令必须经 `session/request_permission`
//! 征得用户同意；读类静默放行；`allow_always` 按会话记忆（协议规定记忆是
//! Agent 的责任）。回退的内置写/命令路径同样被 `GatedTool` 包装闸门化。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::schema::{
    CreateTerminalRequest, PermissionOption, PermissionOptionId, PermissionOptionKind,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind, WaitForTerminalExitRequest,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::Client;
use async_trait::async_trait;
use serde_json::Value;

use crate::tools::{ParamDef, ParamType, Tool, ToolError, ToolRegistry};

type Conn = ConnectionTo<Client>;

// ---------------------------------------------------------------------------
// 权限闸门
// ---------------------------------------------------------------------------

/// 每会话权限闸门：标准分级 + allow_always 会话记忆
pub struct PermissionGate {
    conn: Conn,
    session_id: String,
    /// allow_always 记忆（工具名级）
    allowed: Mutex<HashSet<String>>,
}

impl PermissionGate {
    pub fn new(conn: Conn, session_id: String) -> Self {
        Self {
            conn,
            session_id,
            allowed: Mutex::new(HashSet::new()),
        }
    }

    /// 请求用户授权。`detail` 为给用户看的操作摘要。
    /// 返回 Err = 用户拒绝/取消（调用方把错误回给模型）。
    pub async fn check(&self, tool_name: &str, detail: &str) -> Result<(), ToolError> {
        // 已记忆 allow_always → 直接放行
        if self
            .allowed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(tool_name)
        {
            return Ok(());
        }

        let options = vec![
            PermissionOption::new(
                PermissionOptionId::new("allow_once"),
                "允许一次",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                PermissionOptionId::new("allow_always"),
                "本次会话始终允许",
                PermissionOptionKind::AllowAlways,
            ),
            PermissionOption::new(
                PermissionOptionId::new("reject_once"),
                "拒绝",
                PermissionOptionKind::RejectOnce,
            ),
        ];
        let fields = ToolCallUpdateFields::new()
            .title(format!("{tool_name}: {detail}"))
            .kind(ToolKind::Edit);
        let req = RequestPermissionRequest::new(
            self.session_id.clone(),
            ToolCallUpdate::new(format!("perm-{tool_name}"), fields),
            options,
        );
        let resp: RequestPermissionResponse = self
            .conn
            .send_request(req)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("权限请求失败: {e}")))?;

        match resp.outcome {
            RequestPermissionOutcome::Cancelled => Err(ToolError::ExecutionFailed(
                "用户取消了本次操作（会话已取消）".into(),
            )),
            RequestPermissionOutcome::Selected(sel) => {
                match sel.option_id.0.as_ref() {
                    "allow_once" => Ok(()),
                    "allow_always" => {
                        self.allowed
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(tool_name.to_string());
                        Ok(())
                    }
                    _ => Err(ToolError::ExecutionFailed(
                        "用户拒绝了此操作；请换一种方式或先与用户确认意图".into(),
                    )),
                }
            }
            _ => Err(ToolError::ExecutionFailed("未知权限应答".into())),
        }
    }
}

// ---------------------------------------------------------------------------
// 闸门包装器（套在回退的内置写/命令工具上）
// ---------------------------------------------------------------------------

/// 给内置工具套权限闸门（代理工具内部自带闸门，不需要这层）
struct GatedTool {
    inner: Arc<dyn Tool>,
    gate: Arc<PermissionGate>,
    /// 给用户看的参数摘要字段名
    summary_key: &'static str,
}

#[async_trait]
impl Tool for GatedTool {
    fn name(&self) -> String {
        self.inner.name()
    }
    fn description(&self) -> String {
        self.inner.description()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        self.inner.parameters()
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let detail = args
            .get(self.summary_key)
            .and_then(|v| v.as_str())
            .unwrap_or("(无摘要)")
            .to_string();
        self.gate.check(&self.inner.name(), &detail).await?;
        self.inner.execute(args).await
    }
}

// ---------------------------------------------------------------------------
// fs / terminal 代理工具
// ---------------------------------------------------------------------------

/// 工具参数宽容取值：先 `path` 后 `file_path`
fn arg_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

/// 相对路径 → 绝对（以当前会话工作区为基准）；ACP 路径必须绝对
fn absolutize(p: &str) -> String {
    let path = std::path::Path::new(p);
    if path.is_absolute() {
        p.to_string()
    } else {
        let cwd = crate::tools::current_workspace()
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        cwd.join(path).to_string_lossy().to_string()
    }
}

/// `read_file` 代理：fs/read_text_file（支持行号窗口映射）
pub struct FsReadProxy {
    conn: Conn,
    session_id: String,
}

impl FsReadProxy {
    pub fn new(conn: Conn, session_id: String) -> Self {
        Self { conn, session_id }
    }
}

#[async_trait]
impl Tool for FsReadProxy {
    fn name(&self) -> String {
        "read_file".into()
    }
    fn description(&self) -> String {
        "读取文件内容（由编辑器客户端代理执行，行号 1-based；大文件受客户端限制）".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("path", ParamType::String, "文件路径（绝对或相对会话工作目录）"),
            ParamDef::optional("offset", ParamType::Integer, "起始行号（1-based，可选）"),
            ParamDef::optional("limit", ParamType::Integer, "最多读取行数（可选）"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let path = arg_str(&args, &["path", "file_path"])
            .ok_or_else(|| ToolError::MissingParam("path".into()))?;
        let req = agent_client_protocol::v1::schema::ReadTextFileRequest::new(
            self.session_id.clone(),
            absolutize(&path),
        );
        let req = match args.get("offset").and_then(|v| v.as_u64()) {
            Some(l) if l >= 1 => req.line(l as u32),
            _ => req,
        };
        let req = match args.get("limit").and_then(|v| v.as_u64()) {
            Some(l) => req.limit(l as u32),
            _ => req,
        };
        let resp = self
            .conn
            .send_request(req)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("客户端读文件失败: {e}")))?;
        Ok(resp.content)
    }
}

/// `write_file` 代理：权限闸门 + fs/write_text_file（编辑器展示 diff）
pub struct FsWriteProxy {
    conn: Conn,
    session_id: String,
    gate: Arc<PermissionGate>,
}

impl FsWriteProxy {
    pub fn new(conn: Conn, session_id: String, gate: Arc<PermissionGate>) -> Self {
        Self { conn, session_id, gate }
    }
}

#[async_trait]
impl Tool for FsWriteProxy {
    fn name(&self) -> String {
        "write_file".into()
    }
    fn description(&self) -> String {
        "写入文件（由编辑器客户端代理执行——内容会以 diff 形式呈现给用户确认）".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("path", ParamType::String, "文件路径（绝对或相对会话工作目录）"),
            ParamDef::required("content", ParamType::String, "完整文件内容"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let path = arg_str(&args, &["path", "file_path"])
            .ok_or_else(|| ToolError::MissingParam("path".into()))?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::MissingParam("content".into()))?
            .to_string();
        let abs = absolutize(&path);
        self.gate
            .check("write_file", &format!("写入 {abs}（{} 字节）", content.len()))
            .await?;
        let req = agent_client_protocol::v1::schema::WriteTextFileRequest::new(
            self.session_id.clone(),
            abs.clone(),
            content,
        );
        self.conn
            .send_request(req)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("客户端写文件失败: {e}")))?;
        Ok(format!("已写入 {abs}（经编辑器客户端，diff 已呈现）"))
    }
}

/// `run_command` 代理：权限闸门 + terminal/create → wait_for_exit
pub struct TermProxy {
    conn: Conn,
    session_id: String,
    gate: Arc<PermissionGate>,
    cwd: std::path::PathBuf,
}

impl TermProxy {
    pub fn new(conn: Conn, session_id: String, gate: Arc<PermissionGate>, cwd: std::path::PathBuf) -> Self {
        Self { conn, session_id, gate, cwd }
    }
}

#[async_trait]
impl Tool for TermProxy {
    fn name(&self) -> String {
        "run_command".into()
    }
    fn description(&self) -> String {
        "执行 shell 命令（由编辑器客户端的内置终端代理执行，用户可见）".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::required(
            "command",
            ParamType::String,
            "要执行的命令（客户端终端内运行）",
        )]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let command = arg_str(&args, &["command", "cmd"])
            .ok_or_else(|| ToolError::MissingParam("command".into()))?;
        // 与内置 run_command 共用同一套校验：危险模式 / 命令链 / 受保护文件 / 白名单
        crate::tools::check_command_security(&command).map_err(ToolError::ExecutionFailed)?;
        self.gate
            .check("run_command", &format!("`{command}`（工作目录 {}）", self.cwd.display()))
            .await?;
        let create = CreateTerminalRequest::new(self.session_id.clone(), command)
            .cwd(self.cwd.clone())
            .output_byte_limit(64 * 1024);
        let created = self
            .conn
            .send_request(create)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("客户端创建终端失败: {e}")))?;
        let tid = created.terminal_id.clone();
        let wait = WaitForTerminalExitRequest::new(self.session_id.clone(), tid.clone());
        let _exited = self
            .conn
            .send_request(wait)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("等待终端退出失败: {e}")))?;
        // 退出后取回完整输出（含 exit_status）
        let out_req = agent_client_protocol::v1::schema::TerminalOutputRequest::new(
            self.session_id.clone(),
            tid,
        );
        let out = self
            .conn
            .send_request(out_req)
            .block_task()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("读取终端输出失败: {e}")))?;
        let code = out
            .exit_status
            .as_ref()
            .and_then(|s| s.exit_code)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        Ok(format!("exit_code: {code}\n\n{}", out.output))
    }
}

// ---------------------------------------------------------------------------
// 每会话注册表装配
// ---------------------------------------------------------------------------

/// 客户端能力快照（initialize 时捕获，new_session 时消费）
#[derive(Clone, Copy, Default, Debug)]
pub struct ClientCaps {
    pub fs_read: bool,
    pub fs_write: bool,
    pub terminal: bool,
}

/// 以基础注册表为底，按客户端能力把文件/命令工具替换为代理变体，
/// 并给回退的内置写/命令工具套权限闸门（D1/D2）
pub fn build_session_registry(
    base: &ToolRegistry,
    caps: ClientCaps,
    conn: Conn,
    session_id: String,
    gate: Arc<PermissionGate>,
    cwd: &std::path::Path,
) -> ToolRegistry {
    // 以进程级注册表为回退链：本会话只覆盖 fs/terminal 代理工具，
    // 其余工具（含 MCP 远程工具）实时取 base —— MCP 工具列表热刷新
    // （base 上 upsert/remove）对本会话无需重建即可生效。
    let registry = ToolRegistry::with_fallback(base);

    if caps.fs_read && base.get("read_file").is_some() {
        registry.upsert(Arc::new(FsReadProxy::new(
            conn.clone(),
            session_id.clone(),
        )));
    }

    if let Some(inner) = base.get("write_file") {
        let replacement: Arc<dyn Tool> = if caps.fs_write {
            Arc::new(FsWriteProxy::new(
                conn.clone(),
                session_id.clone(),
                Arc::clone(&gate),
            ))
        } else {
            Arc::new(GatedTool {
                inner,
                gate: Arc::clone(&gate),
                summary_key: "path",
            })
        };
        registry.upsert(replacement);
    }

    if let Some(inner) = base.get("run_command") {
        let replacement: Arc<dyn Tool> = if caps.terminal {
            Arc::new(TermProxy::new(
                conn.clone(),
                session_id.clone(),
                Arc::clone(&gate),
                cwd.to_path_buf(),
            ))
        } else {
            Arc::new(GatedTool {
                inner,
                gate: Arc::clone(&gate),
                summary_key: "command",
            })
        };
        registry.upsert(replacement);
    }

    registry
}
