//! 核心基础设施模块
//!
//! 包含配置管理、折叠账本式 Context（D23）和路径管理器。

pub use archive::archive_compression;
pub use config::AgentConfig;
pub use config::ApiConfig;
pub use config::ChannelsConfig;
pub use config::Config;
pub use config::ContextConfig;
pub use config::DisplayConfig;
pub use config::GatewayConfig;
pub use config::JevConfig;
pub use config::LiteParseSettings;
pub use config::McpConfig;
pub use config::McpServerConfig;
pub use config::ModelPrice;
pub use config::PricingConfig;
pub use config::ProviderConfig;
pub use config::ProxyConfig;
pub use config::ProxyMode;
pub use config::ScheduledTaskConfig;
pub use config::TelegramConfig;
pub use config::WasmPluginConfig;
pub use config::WeChatConfig;
pub use config::WeComConfig;
pub use config::WeComMode;
pub use context::ApiMessage;
pub use context::ApiToolCall;
pub use context::ApiToolCallFunction;
pub use context::Context;
pub use context::ContextEntry;
pub use context::ContextToolCall;
pub use context::FoldBlock;
pub use context::Message;
pub use context_fold::clear_global_context;
pub use context_fold::set_global_context;
pub use context_fold::with_global_context;
pub use context_fold::with_global_context_read;
pub use context_fold::FoldStore;
pub use path::PathManager;
pub use prefix_cache::PrefixCacheManager;
pub use session_scope::current_scope;
pub use session_scope::current_workspace;
pub use session_scope::with_session_context;
pub use session_scope::with_session_context_read;
pub use session_scope::with_session_scope;
pub use session_scope::SessionScope;
pub use tool_bootstrap::{ensure_tools, tool_path, BootstrapTool};

mod archive;
mod config;
mod context;
mod context_fold;
pub mod http_client;
mod path;
mod prefix_cache;
mod session_scope;
mod tool_bootstrap;
