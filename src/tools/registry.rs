//! RHermes 工具系统
//!
//! 工具注册表 + 元数据模型 + 内置工具实现。
//!
//! 每个工具有 `parallel_safe` 标志：
//! - `true`  → 可与其他 parallel_safe 工具并行执行（读文件、搜索）
//! - `false` → 必须串行执行（写文件、执行命令）

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use serde_json::Value;

// ---------------------------------------------------------------------------
// 参数类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ParamType {
    String,
    Integer,
    Float,
    Boolean,
    Array,
    Object,
}

impl std::fmt::Display for ParamType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::String => write!(f, "string"),
            Self::Integer => write!(f, "integer"),
            Self::Float => write!(f, "float"),
            Self::Boolean => write!(f, "boolean"),
            Self::Array => write!(f, "array"),
            Self::Object => write!(f, "object"),
        }
    }
}

// ---------------------------------------------------------------------------
// 参数定义
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamDef {
    pub name: String,
    pub param_type: ParamType,
    pub description: String,
    pub required: bool,
}

impl ParamDef {
    pub fn new(name: &str, param_type: ParamType, description: &str, required: bool) -> Self {
        Self {
            name: name.to_string(),
            param_type,
            description: description.to_string(),
            required,
        }
    }

    pub fn required(name: &str, param_type: ParamType, description: &str) -> Self {
        Self::new(name, param_type, description, true)
    }

    pub fn optional(name: &str, param_type: ParamType, description: &str) -> Self {
        Self::new(name, param_type, description, false)
    }
}

// ---------------------------------------------------------------------------
// 工具调用
// ---------------------------------------------------------------------------

/// 来自 API 的 tool_call 请求
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// 工具执行结果
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub success: bool,
    pub output: String,
    pub duration_ms: u64,
}

impl ToolResult {
    pub fn success(call_id: String, name: String, output: String, duration_ms: u64) -> Self {
        Self {
            call_id,
            name,
            success: true,
            output,
            duration_ms,
        }
    }

    pub fn error(call_id: String, name: String, error: String) -> Self {
        Self {
            call_id,
            name,
            success: false,
            output: error,
            duration_ms: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// 工具特征
// ---------------------------------------------------------------------------

/// 所有工具必须实现的特征
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    /// 工具名称（用于 API tool_calls 匹配）
    fn name(&self) -> String;

    /// 工具描述（用于模型理解何时调用）
    fn description(&self) -> String;

    /// 是否可并行执行
    fn parallel_safe(&self) -> bool;

    /// 参数定义列表
    fn parameters(&self) -> Vec<ParamDef>;

    /// 执行工具调用
    async fn execute(&self, args: Value) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// 工具错误
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum ToolError {
    MissingParam(String),
    InvalidParam(String),
    ExecutionFailed(String),
    Io(std::io::Error),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingParam(p) => write!(f, "缺少必需参数: {p}"),
            Self::InvalidParam(p) => write!(f, "参数无效: {p}"),
            Self::ExecutionFailed(e) => write!(f, "执行失败: {e}"),
            Self::Io(e) => write!(f, "IO 错误: {e}"),
        }
    }
}

impl From<std::io::Error> for ToolError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl std::error::Error for ToolError {}

// ---------------------------------------------------------------------------
// 工具注册表
// ---------------------------------------------------------------------------

/// 全局工具注册表
///
/// 内部用 `RwLock` 持有工具表：启动期注册完成后仍可通过 [`ToolRegistry::upsert`]
/// / [`ToolRegistry::remove`] 热更新（MCP `tools/list_changed` 依赖此能力），
/// 且所有克隆共享同一份工具表（注册表克隆是句柄，不是快照）。
///
/// `fallback` 支持"覆盖 + 回退"的层级注册表（ACP 每会话注册表以进程级
/// 注册表为底，只覆盖 fs/terminal 代理工具）；查找时自身优先，未命中再查
/// 回退表，因此底层注册表的热更新对本会话即时可见。
#[derive(Clone)]
pub struct ToolRegistry {
    tools: Arc<RwLock<HashMap<String, Arc<dyn Tool>>>>,
    fallback: Option<Arc<ToolRegistry>>,
}

impl ToolRegistry {
    /// 创建空的注册表
    pub fn new() -> Self {
        Self {
            tools: Arc::new(RwLock::new(HashMap::new())),
            fallback: None,
        }
    }

    /// 创建以 `base` 为回退表的注册表
    ///
    /// 自身只放覆盖项（如会话级代理工具），其余查找落到 `base`；
    /// `base` 后续的热更新（`upsert`/`remove`）对派生注册表即时可见。
    pub fn with_fallback(base: &ToolRegistry) -> Self {
        Self {
            tools: Arc::new(RwLock::new(HashMap::new())),
            fallback: Some(Arc::new(base.clone())),
        }
    }

    /// 注册一个工具
    pub fn register<T: Tool + 'static>(self, tool: T) -> Self {
        self.upsert(Arc::new(tool));
        self
    }

    /// 批量注册工具
    pub fn register_all(self, tools: Vec<Arc<dyn Tool>>) -> Self {
        {
            let mut map = self.tools.write().unwrap();
            for tool in tools {
                map.insert(tool.name(), tool);
            }
        }
        self
    }

    /// 插入或替换工具（热更新入口；所有克隆共享同一份工具表）
    pub fn upsert(&self, tool: Arc<dyn Tool>) {
        self.tools.write().unwrap().insert(tool.name(), tool);
    }

    /// 移除自身工具表中的一个工具（不影响回退表）
    ///
    /// 返回是否确实移除了；回退表中的同名工具会重新可见。
    pub fn remove(&self, name: &str) -> bool {
        self.tools.write().unwrap().remove(name).is_some()
    }

    /// 自身工具表是否包含该名称（不含回退表）
    pub fn contains_local(&self, name: &str) -> bool {
        self.tools.read().unwrap().contains_key(name)
    }

    /// 根据名称获取工具（自身优先，未命中查回退表）
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if let Some(tool) = self.tools.read().unwrap().get(name) {
            return Some(Arc::clone(tool));
        }
        self.fallback.as_ref().and_then(|f| f.get(name))
    }

    /// 获取所有可并行工具的名称（合并回退表）
    pub fn parallel_safe_names(&self) -> Vec<String> {
        self.all_entries()
            .into_iter()
            .filter(|(_, t)| t.parallel_safe())
            .map(|(name, _)| name)
            .collect()
    }

    /// 获取所有工具的名称（合并回退表）
    pub fn all_names(&self) -> Vec<String> {
        self.all_entries().into_iter().map(|(name, _)| name).collect()
    }

    /// 工具数量（合并回退表）
    pub fn len(&self) -> usize {
        self.all_entries().len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 获取所有工具的（名称, 工具）对（自身优先，回退表去重）
    pub fn all_entries(&self) -> Vec<(String, Arc<dyn Tool>)> {
        let own: Vec<(String, Arc<dyn Tool>)> = {
            let map = self.tools.read().unwrap();
            map.iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        let Some(fallback) = &self.fallback else {
            return own;
        };
        let own_names: HashSet<String> = own.iter().map(|(name, _)| name.clone()).collect();
        let mut merged = own;
        for (name, tool) in fallback.all_entries() {
            if !own_names.contains(&name) {
                merged.push((name, tool));
            }
        }
        merged
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// 辅助函数：从 JSON Value 提取字符串参数
// ---------------------------------------------------------------------------

pub fn get_string_arg(args: &Value, name: &str) -> Result<String, ToolError> {
    args.get(name)
        .and_then(|v| v.as_str())
        .map(String::from)
        .ok_or_else(|| ToolError::MissingParam(name.into()))
}

pub fn get_optional_string(args: &Value, name: &str) -> Option<String> {
    args.get(name).and_then(|v| v.as_str()).map(String::from)
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个测试用的模拟工具
    struct MockTool {
        name: String,
        safe: bool,
    }

    #[async_trait::async_trait]
    impl Tool for MockTool {
        fn name(&self) -> String {
            self.name.clone()
        }
        fn description(&self) -> String {
            "A mock tool for testing".into()
        }
        fn parallel_safe(&self) -> bool {
            self.safe
        }
        fn parameters(&self) -> Vec<ParamDef> {
            vec![ParamDef::required("input", ParamType::String, "test input")]
        }
        async fn execute(&self, args: Value) -> Result<String, ToolError> {
            let input = get_string_arg(&args, "input")?;
            Ok(format!("mock: {input}"))
        }
    }

    #[tokio::test]
    async fn test_tool_registry_register_and_get() {
        let registry = ToolRegistry::new()
            .register(MockTool {
                name: "mock_read".into(),
                safe: true,
            })
            .register(MockTool {
                name: "mock_write".into(),
                safe: false,
            });

        assert_eq!(registry.len(), 2);

        let read_tool = registry.get("mock_read").unwrap();
        assert!(read_tool.parallel_safe());

        let write_tool = registry.get("mock_write").unwrap();
        assert!(!write_tool.parallel_safe());
    }

    #[tokio::test]
    async fn test_tool_execution() {
        let tool = MockTool {
            name: "test".into(),
            safe: true,
        };
        let args = serde_json::json!({"input": "hello"});
        let result = tool.execute(args).await.unwrap();
        assert_eq!(result, "mock: hello");
    }

    #[tokio::test]
    async fn test_tool_missing_param() {
        let tool = MockTool {
            name: "test".into(),
            safe: true,
        };
        let result = tool.execute(serde_json::json!({})).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_registry_parallel_safe_names() {
        let registry = ToolRegistry::new()
            .register(MockTool {
                name: "read".into(),
                safe: true,
            })
            .register(MockTool {
                name: "search".into(),
                safe: true,
            })
            .register(MockTool {
                name: "write".into(),
                safe: false,
            });

        let safe_names = registry.parallel_safe_names();
        assert!(safe_names.iter().any(|n| n == "read"));
        assert!(safe_names.iter().any(|n| n == "search"));
        assert!(!safe_names.iter().any(|n| n == "write"));
    }

    #[test]
    fn test_get_string_arg() {
        let val = serde_json::json!({"path": "src/main.rs", "optional": null});
        assert_eq!(get_string_arg(&val, "path").unwrap(), "src/main.rs");
        assert!(get_string_arg(&val, "missing").is_err());
    }

    /// 注册表克隆共享同一份工具表：热更新对既有克隆即时可见
    #[test]
    fn test_registry_upsert_visible_across_clones() {
        let registry = ToolRegistry::new();
        let snapshot = registry.clone();
        assert!(snapshot.get("late_tool").is_none());

        registry.upsert(Arc::new(MockTool {
            name: "late_tool".into(),
            safe: true,
        }));

        assert!(snapshot.get("late_tool").is_some());
        assert_eq!(snapshot.len(), 1);
    }

    /// remove 只影响自身表；移除后回退表中的同名工具重新可见
    #[test]
    fn test_registry_remove_reveals_fallback() {
        let base = ToolRegistry::new().register(MockTool {
            name: "shared".into(),
            safe: true,
        });
        let derived = ToolRegistry::with_fallback(&base);
        derived.upsert(Arc::new(MockTool {
            name: "shared".into(),
            safe: false,
        }));

        // 自身覆盖优先
        assert!(!derived.get("shared").unwrap().parallel_safe());
        assert!(derived.contains_local("shared"));

        // 移除自身覆盖 → 回退表工具重新可见
        assert!(derived.remove("shared"));
        assert!(!derived.contains_local("shared"));
        assert!(derived.get("shared").unwrap().parallel_safe());
    }

    /// with_fallback：合并去重、自身优先，且底层热更新即时可见
    #[test]
    fn test_registry_with_fallback_merges_live_base() {
        let base = ToolRegistry::new()
            .register(MockTool {
                name: "base_a".into(),
                safe: true,
            })
            .register(MockTool {
                name: "base_b".into(),
                safe: true,
            });
        let derived = ToolRegistry::with_fallback(&base).register(MockTool {
            name: "session_a".into(),
            safe: false,
        });

        // 初始合并：2 + 1
        let mut names = derived.all_names();
        names.sort();
        assert_eq!(names, vec!["base_a", "base_b", "session_a"]);
        assert_eq!(derived.len(), 3);

        // 底层新增热更新 → 派生注册表可见
        base.upsert(Arc::new(MockTool {
            name: "base_late".into(),
            safe: true,
        }));
        assert!(derived.get("base_late").is_some());

        // 底层移除 → 派生注册表也不再可见
        assert!(base.remove("base_b"));
        assert!(derived.get("base_b").is_none());

        // 并行安全名单同样合并（自身 session_a 串行，不在名单内）
        let safe = derived.parallel_safe_names();
        assert!(safe.iter().any(|n| n == "base_a"));
        assert!(!safe.iter().any(|n| n == "session_a"));
    }
}
