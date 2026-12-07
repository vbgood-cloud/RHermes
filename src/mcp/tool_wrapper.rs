//! MCP 远程工具的 Tool trait 适配器

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::tools::{ParamDef, ParamType, Tool, ToolError, ToolRegistry, get_string_arg};

use super::adapter::{McpAdapter, McpResourceInfo, McpResourceSource};

/// MCP 远程工具的 Tool trait 适配器
pub struct McpRemoteTool {
    full_name: String,
    description: String,
    parameters: Vec<ParamDef>,
    parallel_safe: bool,
    original_name: String,
    adapter: Arc<McpAdapter>,
}

impl McpRemoteTool {
    pub fn new(
        server_name: &str,
        original_name: &str,
        description: String,
        input_schema: Value,
        adapter: Arc<McpAdapter>,
        server_parallel_safe: bool,
        tool_parallel_config: &HashMap<String, bool>,
    ) -> Self {
        let full_name = format!("mcp__{}__{}", server_name, original_name);
        let parameters = Self::parse_params(&input_schema);
        // per-tool 配置优先，fallback 到 Server 级别
        let parallel_safe = tool_parallel_config
            .get(original_name)
            .copied()
            .unwrap_or(server_parallel_safe);
        Self {
            full_name,
            description,
            parameters,
            parallel_safe,
            original_name: original_name.to_string(),
            adapter,
        }
    }

    fn parse_params(schema: &Value) -> Vec<ParamDef> {
        let properties = match schema.get("properties").and_then(|p| p.as_object()) {
            Some(obj) => obj,
            None => return Vec::new(),
        };
        let required: Vec<String> = schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        properties
            .iter()
            .map(|(name, prop_schema)| {
                let type_str = prop_schema
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("string");
                let desc = prop_schema
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("");
                let param_type = match type_str {
                    "integer" => ParamType::Integer,
                    "number" => ParamType::Float,
                    "boolean" => ParamType::Boolean,
                    "array" => ParamType::Array,
                    "object" => ParamType::Object,
                    _ => ParamType::String,
                };
                let is_required = required.iter().any(|r| r == name);
                if is_required {
                    ParamDef::required(name.as_str(), param_type, desc)
                } else {
                    ParamDef::optional(name.as_str(), param_type, desc)
                }
            })
            .collect()
    }
}

#[async_trait]
impl Tool for McpRemoteTool {
    fn name(&self) -> String {
        self.full_name.clone()
    }
    fn description(&self) -> String {
        self.description.clone()
    }
    fn parallel_safe(&self) -> bool {
        self.parallel_safe
    }
    fn parameters(&self) -> Vec<ParamDef> {
        self.parameters.clone()
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        tracing::info!(
            "MCP 工具调用: {} (server={})",
            self.full_name,
            self.adapter.server_name()
        );
        match self.adapter.call_tool(&self.original_name, args).await {
            Ok(result) => Ok(result),
            Err(e) => {
                tracing::warn!("MCP 工具调用失败: {} — {}", self.full_name, e);
                Err(ToolError::ExecutionFailed(format!("MCP 工具调用失败: {e}")))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// MCP resources 包装为工具（每 Server 两个：list_resources / read_resource）
// ---------------------------------------------------------------------------

/// 资源工具在 Server 内的固定短名（完整名为 `mcp__{server}__{短名}`）
pub const RESOURCE_LIST_SHORT: &str = "list_resources";
pub const RESOURCE_READ_SHORT: &str = "read_resource";

/// 把资源列表格式化为可读文本（空列表给出明确提示）
pub fn format_resources_list(resources: &[McpResourceInfo]) -> String {
    if resources.is_empty() {
        return "（该 MCP Server 当前未暴露任何资源）".to_string();
    }
    let mut out = format!("共 {} 个资源：\n", resources.len());
    for r in resources {
        let mut line = format!("- {}", r.uri);
        if !r.name.is_empty() {
            line.push_str(&format!("（{}）", r.name));
        }
        if let Some(mime) = &r.mime_type {
            line.push_str(&format!(" [{mime}]"));
        }
        if !r.description.is_empty() {
            line.push_str(&format!(": {}", r.description));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// resources/list 工具：列出 Server 暴露的资源
pub struct McpListResourcesTool {
    full_name: String,
    description: String,
    source: Arc<dyn McpResourceSource>,
}

impl McpListResourcesTool {
    pub fn new(
        server: &str,
        source: Arc<dyn McpResourceSource>,
        resources: &[McpResourceInfo],
    ) -> Self {
        let mut description = format!(
            "列出 MCP Server「{server}」暴露的资源（resources/list）。资源是服务器提供的只读数据项（文件、记录等）。"
        );
        if resources.is_empty() {
            description.push_str("当前服务器未报告资源，调用后可能为空。");
        } else {
            let uris: Vec<&str> = resources
                .iter()
                .take(10)
                .map(|r| r.uri.as_str())
                .collect();
            description.push_str(&format!(
                "当前 {} 个资源，例如: {}",
                resources.len(),
                uris.join(", ")
            ));
        }
        Self {
            full_name: format!("mcp__{server}__{RESOURCE_LIST_SHORT}"),
            description,
            source,
        }
    }
}

#[async_trait]
impl Tool for McpListResourcesTool {
    fn name(&self) -> String {
        self.full_name.clone()
    }
    fn description(&self) -> String {
        self.description.clone()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        Vec::new()
    }
    async fn execute(&self, _args: Value) -> Result<String, ToolError> {
        match self.source.list_resources().await {
            Ok(resources) => Ok(format_resources_list(&resources)),
            Err(e) => Err(ToolError::ExecutionFailed(format!(
                "MCP 资源列表获取失败: {e}"
            ))),
        }
    }
}

/// resources/read 工具：读取指定 URI 的资源内容
pub struct McpReadResourceTool {
    full_name: String,
    description: String,
    source: Arc<dyn McpResourceSource>,
}

impl McpReadResourceTool {
    pub fn new(
        server: &str,
        source: Arc<dyn McpResourceSource>,
        resources: &[McpResourceInfo],
    ) -> Self {
        let mut description = format!(
            "读取 MCP Server「{server}」的资源内容（resources/read）。参数 uri 必须是该服务器暴露的资源地址，可先用 mcp__{server}__{RESOURCE_LIST_SHORT} 查看可用 URI。"
        );
        if !resources.is_empty() {
            let uris: Vec<&str> = resources
                .iter()
                .take(5)
                .map(|r| r.uri.as_str())
                .collect();
            description.push_str(&format!("可用 URI 示例: {}", uris.join(", ")));
        }
        Self {
            full_name: format!("mcp__{server}__{RESOURCE_READ_SHORT}"),
            description,
            source,
        }
    }
}

#[async_trait]
impl Tool for McpReadResourceTool {
    fn name(&self) -> String {
        self.full_name.clone()
    }
    fn description(&self) -> String {
        self.description.clone()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::required(
            "uri",
            ParamType::String,
            "资源 URI（来自 list_resources）",
        )]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let uri = get_string_arg(&args, "uri")?;
        self.source
            .read_resource(&uri)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("MCP 资源读取失败: {e}")))
    }
}

/// 为 `server` 注册两个资源工具（resources/list 成功才注册）
///
/// 返回是否注册成功。`resources/list` 报错视为 Server 不支持 resources，
/// 只记 debug 日志、静默跳过；与 Server 已有同名工具冲突时也跳过（不覆盖）。
pub async fn register_resource_tools(
    registry: &ToolRegistry,
    server: &str,
    source: Arc<dyn McpResourceSource>,
) -> bool {
    let list_name = format!("mcp__{server}__{RESOURCE_LIST_SHORT}");
    let read_name = format!("mcp__{server}__{RESOURCE_READ_SHORT}");
    if registry.get(&list_name).is_some() || registry.get(&read_name).is_some() {
        tracing::warn!(
            "MCP [{}] 已存在同名工具，跳过资源工具注册（避免覆盖 Server 自有工具）",
            server
        );
        return false;
    }
    // resources/list 探测限时 10s：卡死的 Server 不应拖慢启动/建会话
    let probe = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        source.list_resources(),
    )
    .await;
    match probe {
        Ok(Ok(resources)) => {
            let n = resources.len();
            registry.upsert(Arc::new(McpListResourcesTool::new(
                server,
                Arc::clone(&source),
                &resources,
            )));
            registry.upsert(Arc::new(McpReadResourceTool::new(server, source, &resources)));
            tracing::info!("MCP [{}] 资源工具已注册（当前 {} 个资源）", server, n);
            true
        }
        Ok(Err(e)) => {
            tracing::debug!("MCP [{}] resources/list 不可用，跳过资源工具: {}", server, e);
            false
        }
        Err(_) => {
            tracing::debug!("MCP [{}] resources/list 探测超时（10s），跳过资源工具", server);
            false
        }
    }
}

// ---------------------------------------------------------------------------
// 工具列表热同步（notifications/tools/list_changed → ToolRegistry）
// ---------------------------------------------------------------------------

/// 计算工具列表变更：返回 (待删除完整名, 待新增短名)
///
/// 纯函数，便于单测；完整名格式 `mcp__{server}__{short}`。
pub fn plan_tool_sync(
    server: &str,
    old_names: &[String],
    new_names: &[String],
) -> (Vec<String>, Vec<String>) {
    let prefix = format!("mcp__{server}__");
    let old_set: HashSet<&str> = old_names.iter().map(String::as_str).collect();
    let new_set: HashSet<&str> = new_names.iter().map(String::as_str).collect();
    let mut remove: Vec<String> = old_names
        .iter()
        .filter(|n| !new_set.contains(n.as_str()))
        .map(|n| format!("{prefix}{n}"))
        .collect();
    let mut add: Vec<String> = new_names
        .iter()
        .filter(|n| !old_set.contains(n.as_str()))
        .cloned()
        .collect();
    remove.sort();
    add.sort();
    (remove, add)
}

/// 收集注册表中属于 `server` 的工具短名（排除资源工具本身，避免热同步误删）
pub fn server_tool_short_names(registry: &ToolRegistry, server: &str) -> Vec<String> {
    let prefix = format!("mcp__{server}__");
    registry
        .all_names()
        .into_iter()
        .filter_map(|name| name.strip_prefix(&prefix).map(str::to_string))
        .filter(|short| short != RESOURCE_LIST_SHORT && short != RESOURCE_READ_SHORT)
        .collect()
}

/// 把 Server 的最新工具快照同步进注册表（删除已消失的、新增/刷新其余）
///
/// 返回 (删除数, 新增数)。
pub fn sync_server_tools(
    registry: &ToolRegistry,
    server: &str,
    adapter: &Arc<McpAdapter>,
    tools: &[super::adapter::McpToolInfo],
    parallel_safe: bool,
    tool_parallel_config: &HashMap<String, bool>,
) -> (usize, usize) {
    let old_names = server_tool_short_names(registry, server);
    let new_names: Vec<String> = tools.iter().map(|t| t.original_name.clone()).collect();
    let (remove, add) = plan_tool_sync(server, &old_names, &new_names);

    for name in &remove {
        registry.remove(name);
    }
    // 新增与既有工具一并 upsert：描述/参数 schema 也可能变化
    for info in tools {
        registry.upsert(Arc::new(McpRemoteTool::new(
            server,
            &info.original_name,
            info.description.clone(),
            info.input_schema.clone(),
            Arc::clone(adapter),
            parallel_safe,
            tool_parallel_config,
        )));
    }
    tracing::info!(
        "MCP [{}] 工具注册表热同步: -{} +{}（当前 {} 个工具）",
        server,
        remove.len(),
        add.len(),
        tools.len()
    );
    (remove.len(), add.len())
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::transport::McpError;

    #[test]
    fn test_parse_params_from_schema() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "搜索关键词"},
                "limit": {"type": "integer", "description": "最大结果数"}
            },
            "required": ["query"]
        });
        let params = McpRemoteTool::parse_params(&schema);
        assert_eq!(params.len(), 2);
        assert!(params.iter().any(|p| p.name == "query" && p.required));
        assert!(params.iter().any(|p| p.name == "limit" && !p.required));
    }

    #[test]
    fn test_parse_empty_schema() {
        let schema = serde_json::json!({"type": "object"});
        let params = McpRemoteTool::parse_params(&schema);
        assert!(params.is_empty());
    }

    // ---- resources 工具 ----

    struct StubSource {
        resources: Vec<McpResourceInfo>,
        content: Result<String, String>,
    }

    #[async_trait]
    impl McpResourceSource for StubSource {
        async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, McpError> {
            Ok(self.resources.clone())
        }
        async fn read_resource(&self, uri: &str) -> Result<String, McpError> {
            match &self.content {
                Ok(c) => Ok(format!("{c}@{uri}")),
                Err(e) => Err(McpError::Transport(e.clone())),
            }
        }
    }

    fn sample_resource(uri: &str, mime: Option<&str>) -> McpResourceInfo {
        McpResourceInfo {
            uri: uri.to_string(),
            name: "示例".to_string(),
            description: "示例资源".to_string(),
            mime_type: mime.map(String::from),
        }
    }

    #[test]
    fn test_format_resources_list_empty() {
        let text = format_resources_list(&[]);
        assert!(text.contains("未暴露任何资源"));
    }

    #[test]
    fn test_format_resources_list_items() {
        let list = vec![
            sample_resource("file:///a.txt", Some("text/plain")),
            sample_resource("db://rows", None),
        ];
        let text = format_resources_list(&list);
        assert!(text.contains("共 2 个资源"));
        assert!(text.contains("file:///a.txt"));
        assert!(text.contains("text/plain"));
        assert!(text.contains("db://rows"));
        assert!(text.contains("示例资源"));
    }

    #[test]
    fn test_list_resources_tool_metadata() {
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: vec![sample_resource("file:///a.txt", None)],
            content: Ok("x".into()),
        });
        let tool = McpListResourcesTool::new(
            "srv",
            source,
            &[sample_resource("file:///a.txt", None)],
        );
        assert_eq!(tool.name(), "mcp__srv__list_resources");
        assert!(tool.parameters().is_empty());
        assert!(tool.parallel_safe());
        assert!(tool.description().contains("file:///a.txt"));
    }

    #[tokio::test]
    async fn test_list_resources_tool_execute() {
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: vec![sample_resource("file:///a.txt", Some("text/plain"))],
            content: Ok("x".into()),
        });
        let tool = McpListResourcesTool::new(
            "srv",
            source,
            &[sample_resource("file:///a.txt", Some("text/plain"))],
        );
        let out = tool.execute(serde_json::json!({})).await.unwrap();
        assert!(out.contains("file:///a.txt"));
    }

    #[test]
    fn test_read_resource_tool_metadata() {
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: Vec::new(),
            content: Ok("x".into()),
        });
        let tool = McpReadResourceTool::new("srv", source, &[]);
        assert_eq!(tool.name(), "mcp__srv__read_resource");
        let params = tool.parameters();
        assert!(params.iter().any(|p| p.name == "uri" && p.required));
    }

    #[tokio::test]
    async fn test_read_resource_tool_execute_success() {
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: Vec::new(),
            content: Ok("内容".into()),
        });
        let tool = McpReadResourceTool::new("srv", source, &[]);
        let out = tool
            .execute(serde_json::json!({"uri": "file:///a.txt"}))
            .await
            .unwrap();
        assert_eq!(out, "内容@file:///a.txt");
    }

    #[tokio::test]
    async fn test_read_resource_tool_missing_uri_and_failure() {
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: Vec::new(),
            content: Err("server down".into()),
        });
        let tool = McpReadResourceTool::new("srv", source, &[]);
        assert!(tool.execute(serde_json::json!({})).await.is_err());
        assert!(
            tool.execute(serde_json::json!({"uri": "x"}))
                .await
                .is_err()
        );
    }

    struct NamedTool(&'static str);

    #[async_trait]
    impl Tool for NamedTool {
        fn name(&self) -> String {
            self.0.to_string()
        }
        fn description(&self) -> String {
            "named".into()
        }
        fn parallel_safe(&self) -> bool {
            true
        }
        fn parameters(&self) -> Vec<ParamDef> {
            Vec::new()
        }
        async fn execute(&self, _args: Value) -> Result<String, ToolError> {
            Ok(String::new())
        }
    }

    #[tokio::test]
    async fn test_register_resource_tools_ok_and_unsupported() {
        let registry = ToolRegistry::new();
        let ok_source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: vec![sample_resource("file:///a.txt", None)],
            content: Ok("x".into()),
        });
        assert!(register_resource_tools(&registry, "srv", ok_source).await);
        assert!(registry.get("mcp__srv__list_resources").is_some());
        assert!(registry.get("mcp__srv__read_resource").is_some());

        let other = ToolRegistry::new();
        // 明确返回错误的 source：验证 resources/list 不支持时静默跳过
        struct FailingSource;
        #[async_trait]
        impl McpResourceSource for FailingSource {
            async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, McpError> {
                Err(McpError::Transport("unsupported".into()))
            }
            async fn read_resource(&self, _uri: &str) -> Result<String, McpError> {
                Err(McpError::Transport("unsupported".into()))
            }
        }
        assert!(!register_resource_tools(&other, "srv", Arc::new(FailingSource)).await);
        assert!(other.get("mcp__srv__list_resources").is_none());
    }

    #[tokio::test]
    async fn test_register_resource_tools_skips_on_name_conflict() {
        let registry = ToolRegistry::new().register(NamedTool("mcp__srv__list_resources"));
        let source: Arc<dyn McpResourceSource> = Arc::new(StubSource {
            resources: Vec::new(),
            content: Ok("x".into()),
        });
        assert!(!register_resource_tools(&registry, "srv", source).await);
        // 原工具体保留，未被资源工具覆盖
        assert_eq!(
            registry.get("mcp__srv__list_resources").unwrap().name(),
            "mcp__srv__list_resources"
        );
        assert!(registry.get("mcp__srv__read_resource").is_none());
    }

    #[test]
    fn test_plan_tool_sync_add_remove_keep() {
        let old = vec!["a".to_string(), "b".to_string()];
        let new = vec!["b".to_string(), "c".to_string()];
        let (remove, add) = plan_tool_sync("srv", &old, &new);
        assert_eq!(remove, vec!["mcp__srv__a"]);
        assert_eq!(add, vec!["c"]);
    }

    #[test]
    fn test_server_tool_short_names_excludes_resource_tools() {
        let registry = ToolRegistry::new()
            .register(NamedTool("mcp__srv__alpha"))
            .register(NamedTool("mcp__srv__list_resources"))
            .register(NamedTool("mcp__srv__read_resource"))
            .register(NamedTool("mcp__other__beta"));
        let mut names = server_tool_short_names(&registry, "srv");
        names.sort();
        assert_eq!(names, vec!["alpha"]);
    }
}
