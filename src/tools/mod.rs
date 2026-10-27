//! RHermes 工具系统
//!
//! 工具注册表 + 元数据模型 + 5 个内置工具实现 + 并行调度器。

pub use builtin::*;
pub use dispatcher::*;
pub use registry::*;

/// WASM 插件系统
pub mod wasm_host_functions;
pub mod wasm_plugin;

mod builtin;
mod dispatcher;
pub mod liteparse;
pub mod office;
mod registry;
pub mod search;
