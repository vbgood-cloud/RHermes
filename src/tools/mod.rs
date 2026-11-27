//! RHermes 工具系统
//!
//! 工具注册表 + 元数据模型 + 5 个内置工具实现 + 并行调度器。

pub use acp_tools::*;
pub use builtin::*;
pub use dispatcher::*;
pub use registry::*;

/// ACP 上下文折叠工具组（D23: compress / decompress / search_context / acp_status）
mod acp_tools;

/// WASM 插件系统
pub mod wasm_host_functions;
pub mod wasm_plugin;

mod builtin;
mod dispatcher;
pub mod liteparse;
pub mod office;
mod registry;
pub mod search;
