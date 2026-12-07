//! MCP (Model Context Protocol) 客户端模块
//!
//! 将远程 MCP Server 的工具包装为 Tool trait 实现，
//! 无缝融入 rhermes 的 ToolRegistry + ToolDispatcher 体系。

pub mod adapter;
pub mod config;
pub mod import;
pub mod setup;
pub mod sse_transport;
pub mod tool_wrapper;
pub mod transport;

pub use adapter::McpAdapter;
pub use adapter::McpAdapterManager;
pub use adapter::McpResourceInfo;
pub use adapter::McpResourceSource;
pub use tool_wrapper::McpListResourcesTool;
pub use tool_wrapper::McpReadResourceTool;
pub use tool_wrapper::McpRemoteTool;
pub use tool_wrapper::plan_tool_sync;
pub use tool_wrapper::register_resource_tools;
pub use tool_wrapper::server_tool_short_names;
pub use tool_wrapper::sync_server_tools;
