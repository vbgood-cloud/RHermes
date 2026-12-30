//! RHermes 配置模块
//!
//! 配置分离：
//! - `config.toml` — 非敏感配置（模型/地址/超时等）
//! - `.env` — 敏感配置（API Key）
//!
//! `.env` 文件格式:
//! ```env
//! DEEPSEEK_API_KEY=sk-xxxxxxxxxxxxxxxx
//! ```

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

// ---- 常量 ----

/// 环境变量中 base_url 的键名（优先级高于 config.toml）
const ENV_BASE_URL: &str = "DEEPSEEK_BASE_URL";

/// `.env` 文件名
const ENV_FILE_NAME: &str = ".env";

// ---------------------------------------------------------------------------
// 配置结构
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// DeepSeek API Key（仅从 .env 读取，永不写入 config.toml）
    #[serde(default, skip)]
    pub api_key: String,

    /// API 配置（向后兼容，等价于 providers.deepseek）
    #[serde(default)]
    pub api: ApiConfig,

    /// 多 Provider 配置表（新增，优先级高于 api）
    #[serde(default)]
    pub providers: HashMap<String, ProviderConfig>,

    /// 请求配置
    #[serde(default)]
    pub request: RequestConfig,

    /// 记忆与笔记配置
    #[serde(default)]
    pub memory: MemoryConfig,

    /// 调试配置
    #[serde(default)]
    pub debug: DebugConfig,

    /// 显示与截断配置
    #[serde(default)]
    pub display: DisplayConfig,

    /// TUI 主题配置（D27）
    #[serde(default)]
    pub ui: UiConfig,

    /// 模型计价配置（元 / 百万 token，仅用于界面费用估算）
    #[serde(default)]
    pub pricing: PricingConfig,

    /// Agent 行为配置
    #[serde(default)]
    pub agent: AgentConfig,

    /// Context 折叠配置（D23 §2.6：窗口/软 nudge/硬兜底阈值）
    #[serde(default)]
    pub context: ContextConfig,

    /// Provider Pool 配置（熔断器）
    #[serde(default)]
    pub provider_pool: ProviderPoolConfig,

    /// 消息通道配置
    #[serde(default)]
    pub channels: ChannelsConfig,

    /// 网络代理配置
    #[serde(default)]
    pub proxy: ProxyConfig,

    /// Gateway 守护进程配置
    #[serde(default)]
    pub gateway: GatewayConfig,

    /// 定时任务调度器配置
    #[serde(default)]
    pub scheduler: SchedulerConfig,

    /// WASM 插件配置
    #[serde(default)]
    pub wasm: WasmPluginConfig,

    /// MCP 客户端配置
    #[serde(default)]
    pub mcp: McpConfig,
    /// 搜索引擎配置
    #[serde(default)]
    pub search: SearchConfig,
    /// LiteParse 文档解析配置
    #[serde(default)]
    pub liteparse: LiteParseSettings,
    /// 知识库学习配置（遗忘曲线参数）
    #[serde(default)]
    pub knowledge: KnowledgeConfig,
    /// Jev 决策模型配置（D18 判断层）
    #[serde(default)]
    pub jev: JevConfig,
    /// 审批分级配置（Approval Gate）
    #[serde(default)]
    pub approval: ApprovalConfig,
    /// 生命周期钩子配置（Hooks）
    #[serde(default)]
    pub hooks: HooksConfig,
}

// ---------------------------------------------------------------------------
// 代理配置
// ---------------------------------------------------------------------------

/// 代理模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// 全部走代理（忽略 rules，但 no_proxy 仍生效）
    All,
    /// 全部不走代理
    Off,
    /// 按 rules 功能开关各自决定
    Auto,
}

impl Default for ProxyMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// 网络代理配置
///
/// 三种模式：
/// - `all`：所有 HTTP 请求走代理
/// - `off`：不使用代理
/// - `auto`：按 `[proxy.rules]` 功能开关各自决定
///
/// `no_proxy` 列表排除不需要代理的域名/IP，reqwest 原生支持。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub mode: ProxyMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub no_proxy: Vec<String>,
    /// 功能开关（仅 mode="auto" 时生效）
    /// key = 功能名（llm/web_search/web_fetch/wechat/wecom/telegram/command）
    #[serde(default)]
    pub rules: HashMap<String, bool>,
}

impl ProxyConfig {
    /// 判断指定功能是否需要走代理
    pub fn need_proxy(&self, feature: &str) -> bool {
        match self.mode {
            ProxyMode::All => self.url.is_some(),
            ProxyMode::Off => false,
            ProxyMode::Auto => {
                self.rules.get(feature).copied().unwrap_or(false) && self.url.is_some()
            }
        }
    }
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: ProxyMode::Auto,
            url: None,
            no_proxy: Vec::new(),
            rules: HashMap::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Jev 决策模型配置（D18 判断层）
// ---------------------------------------------------------------------------

fn default_jev_model() -> String {
    "jev-latest".into()
}

fn default_jev_base_url() -> String {
    "https://api.typesafe.ai".into()
}

fn default_jev_timeout() -> u64 {
    5
}

fn default_jev_min_confidence() -> f64 {
    0.6
}

/// Jev 决策模型配置（判断层，详见 docs/decisions/D18-jev-judge.md）
///
/// 定位：与 DeepSeek（生成层）互补的高频结构化判断；
/// 未启用 / 未配置 key / 调用失败时，所有集成点一律回退现有行为。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JevConfig {
    /// 是否启用（false 或缺省 → 全部集成点走回退路径）
    #[serde(default)]
    pub enabled: bool,
    /// 模型；阈值调优后应锁定版本（如 jev-1.13.0），jev-latest 别名会漂移
    #[serde(default = "default_jev_model")]
    pub model: String,
    /// API 地址；备选网关 OpenRouter: https://openrouter.ai（请求体同构）
    #[serde(default = "default_jev_base_url")]
    pub base_url: String,
    /// API Key（仅从 .env 的 TYPESAFE_API_KEY 读取，永不写入 config.toml）
    #[serde(default, skip)]
    pub api_key: String,
    /// 请求超时（秒）——判断层硬上限，超时即回退
    #[serde(default = "default_jev_timeout")]
    pub timeout_secs: u64,
    /// choice 门控阈值：confidence 低于此值视为"拿不准"，回退原方案
    #[serde(default = "default_jev_min_confidence")]
    pub min_confidence: f64,
}

impl Default for JevConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: default_jev_model(),
            base_url: default_jev_base_url(),
            api_key: String::new(),
            timeout_secs: default_jev_timeout(),
            min_confidence: default_jev_min_confidence(),
        }
    }
}

/// 消息通道配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelsConfig {
    /// 企业微信配置
    #[serde(default)]
    pub wecom: WeComConfig,
    /// 微信个号 iLink Bot 通道配置
    #[serde(default)]
    pub wechat: WeChatConfig,
    /// Telegram Bot 通道配置
    #[serde(default)]
    pub telegram: TelegramConfig,
    /// QQ Bot 通道配置
    #[serde(default)]
    pub qq: QqConfig,
}

impl Default for ChannelsConfig {
    fn default() -> Self {
        Self {
            wecom: WeComConfig::default(),
            wechat: WeChatConfig::default(),
            telegram: TelegramConfig::default(),
            qq: QqConfig::default(),
        }
    }
}

/// 企业微信 Bot 通道配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeComConfig {
    /// 是否启用
    #[serde(default)]
    pub enabled: bool,
    /// 接入模式（D19）：stream = 智能机器人长连接（免回调）；poll = 旧 webhook+轮询（缺省回落）
    #[serde(default)]
    pub mode: WeComMode,
    /// 智能机器人 BotID（stream 模式）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bot_id: String,
    /// 智能机器人 Secret（stream 模式，仅从 .env 的 WECOM_BOT_SECRET 读取）
    #[serde(default, skip)]
    pub bot_secret: String,
    /// 长连接网关地址（默认官方 wss://openws.work.weixin.qq.com；测试可指向本地 mock）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ws_url: String,
    /// 允许的发送者列表（空=全部允许）
    #[serde(default)]
    pub allow_from: Vec<String>,
    // 旧 webhook/自建应用字段已移除（D19：只做 API 模式长连接）。
    // 存量 config.toml 里的多余旧字段会被 serde 静默忽略，不影响加载。
}

/// 企微接入模式（D19：仅 API 模式长连接）
///
/// 存量配置里的 `mode = "poll"` 经 `#[serde(other)]` 静默映射为 Stream。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WeComMode {
    /// 智能机器人 WebSocket 长连接（免回调）——唯一模式
    #[serde(other)]
    Stream,
}

impl Default for WeComMode {
    fn default() -> Self {
        Self::Stream
    }
}

impl Default for WeComConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: WeComMode::default(),
            bot_id: String::new(),
            bot_secret: String::new(),
            ws_url: String::new(),
            allow_from: Vec::new(),
        }
    }
}

/// 微信个号 iLink Bot 通道配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeChatConfig {
    /// 是否启用
    #[serde(default)]
    pub enabled: bool,
    /// 登录 token（扫码登录后自动获取，可持久化）
    #[serde(default, skip)]
    pub bot_token: String,
    /// Proxy 代理地址（可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// 轮询间隔（秒）
    #[serde(default = "default_wechat_poll_interval")]
    pub poll_interval_secs: u64,
    /// Token 刷新后自动保存的路径
    #[serde(default = "default_wechat_token_path")]
    pub token_path: String,
}

fn default_wechat_poll_interval() -> u64 {
    2
}
fn default_wechat_token_path() -> String {
    "home/wechat_token.txt".into()
}

impl Default for WeChatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bot_token: String::new(),
            proxy: None,
            poll_interval_secs: default_wechat_poll_interval(),
            token_path: "home/wechat_token.txt".to_string(),
        }
    }
}

/// Telegram Bot 通道配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    /// 是否启用
    #[serde(default)]
    pub enabled: bool,
    /// Bot Token（优先从 .env 的 TELEGRAM_BOT_TOKEN 读取）
    #[serde(default, skip)]
    pub bot_token: String,
    /// 允许的 chat_id 列表（空=全部允许）
    #[serde(default)]
    pub allowed_chats: Vec<String>,
    /// Long Polling 超时（秒）
    #[serde(default = "default_telegram_poll_timeout")]
    pub poll_timeout_secs: u32,
}

fn default_telegram_poll_timeout() -> u32 {
    30
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bot_token: String::new(),
            allowed_chats: Vec::new(),
            poll_timeout_secs: default_telegram_poll_timeout(),
        }
    }
}

/// QQ Bot 通道配置（官方 Bot API）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QqConfig {
    /// 是否启用
    #[serde(default)]
    pub enabled: bool,
    /// AppID（从 .env QQ_BOT_APP_ID 读取）
    #[serde(default, skip)]
    pub app_id: String,
    /// AppSecret（从 .env QQ_BOT_APP_SECRET 读取）
    #[serde(default, skip)]
    pub app_secret: String,
    /// 允许的群 openiid 列表（空=全部允许）
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    /// 允许私聊（C2C）
    #[serde(default = "default_qq_allow_private")]
    pub allow_private_chat: bool,
    /// 是否使用沙箱环境
    #[serde(default)]
    pub sandbox: bool,
}

fn default_qq_allow_private() -> bool {
    true
}

impl Default for QqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            app_id: String::new(),
            app_secret: String::new(),
            allowed_groups: Vec::new(),
            allow_private_chat: default_qq_allow_private(),
            sandbox: false,
        }
    }
}

/// Gateway 守护进程配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// 是否启用 gateway 模式（供 rhermes gateway start 使用）
    #[serde(default)]
    pub enabled: bool,
    /// PID 文件路径
    #[serde(default = "default_gateway_pid_file")]
    pub pid_file: String,
    /// 日志文件路径
    #[serde(default = "default_gateway_log_file")]
    pub log_file: String,
    /// Gateway 启动时自动启用的通道列表
    #[serde(default)]
    pub channels: Vec<String>,
}

fn default_gateway_pid_file() -> String {
    "home/gateway.pid".into()
}
fn default_gateway_log_file() -> String {
    "home/gateway.log".into()
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            pid_file: default_gateway_pid_file(),
            log_file: default_gateway_log_file(),
            channels: vec!["wechat".into()],
        }
    }
}

/// 定时任务调度配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerConfig {
    /// 是否启用定时任务
    #[serde(default)]
    pub enabled: bool,
    /// 最多同时执行的任务数
    #[serde(default = "default_scheduler_max_concurrent")]
    pub max_concurrent_tasks: usize,
    /// 定时任务列表
    #[serde(default)]
    pub tasks: Vec<ScheduledTaskConfig>,
}

fn default_scheduler_max_concurrent() -> usize {
    5
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent_tasks: default_scheduler_max_concurrent(),
            tasks: Vec::new(),
        }
    }
}

/// 单个定时任务配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledTaskConfig {
    /// 任务名称（用于日志标识）
    pub name: String,
    /// cron 表达式（6 段式：秒 分 时 日 月 周，cron 0.13 crate；第 7 段"年"可选）
    pub cron: String,
    /// 发给 Agent 的提示词
    pub prompt: String,
    /// 结果推送目标 "channel:chat_id"（空 = 只记日志）
    #[serde(default)]
    pub target: String,
    /// 是否启用
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// WASM 插件配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmPluginConfig {
    /// 是否启用 WASM 插件
    #[serde(default)]
    pub enabled: bool,
    /// 插件目录（相对于 RHermes 运行目录）
    #[serde(default = "default_wasm_plugins_dir")]
    pub plugins_dir: String,
    /// 单个插件执行超时（毫秒）
    #[serde(default = "default_wasm_timeout_ms")]
    pub timeout_ms: u64,
    /// 允许的最大内存（字节），默认 32MB
    #[serde(default = "default_wasm_max_memory")]
    pub max_memory: u64,
}

fn default_wasm_plugins_dir() -> String {
    "plugins".into()
}
fn default_wasm_timeout_ms() -> u64 {
    30_000
}
fn default_wasm_max_memory() -> u64 {
    32 * 1024 * 1024
}

impl Default for WasmPluginConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            plugins_dir: default_wasm_plugins_dir(),
            timeout_ms: default_wasm_timeout_ms(),
            max_memory: default_wasm_max_memory(),
        }
    }
}

/// MCP 客户端配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub servers: std::collections::HashMap<String, McpServerConfig>,
    /// 是否启用 Sampling 能力（默认关闭，安全敏感）
    #[serde(default)]
    pub sampling_enabled: bool,
    /// Sampling 请求的 max_tokens 上限（默认 1024）
    #[serde(default = "default_sampling_max_tokens")]
    pub sampling_max_tokens: u32,
}

fn default_sampling_max_tokens() -> u32 {
    1024
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            servers: std::collections::HashMap::new(),
            sampling_enabled: false,
            sampling_max_tokens: default_sampling_max_tokens(),
        }
    }
}

/// 搜索引擎配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    /// Serper API Key（仅从 .env 读取）
    #[serde(default, skip)]
    pub serper_api_key: String,
    /// 搜索超时（秒）
    #[serde(default = "default_search_timeout")]
    pub timeout_secs: u64,
    /// 搜索结果缓存大小
    #[serde(default = "default_search_cache_size")]
    pub cache_size: usize,
    /// 缓存 TTL（秒）
    #[serde(default = "default_search_cache_ttl")]
    pub cache_ttl_secs: u64,
    /// HTTP 代理地址（可选，全局搜索代理）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// 搜索引擎优先级顺序（按列表依次尝试）
    /// 可选: serper, duckduckgo, bing, baidu, searxng
    #[serde(default = "default_search_engines")]
    pub engines: Vec<String>,
    /// 需要走代理的引擎名称列表
    #[serde(default)]
    pub engine_proxy: Vec<String>,
    /// SearXNG 实例地址（自部署或公共实例）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searxng_url: Option<String>,
}

fn default_search_timeout() -> u64 {
    15
}
fn default_search_cache_size() -> usize {
    100
}
fn default_search_cache_ttl() -> u64 {
    600
}
fn default_search_engines() -> Vec<String> {
    vec![
        "serper".into(),
        "duckduckgo".into(),
        "bing".into(),
        "baidu".into(),
    ]
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            serper_api_key: String::new(),
            timeout_secs: default_search_timeout(),
            cache_size: default_search_cache_size(),
            cache_ttl_secs: default_search_cache_ttl(),
            proxy: None,
            engines: default_search_engines(),
            engine_proxy: Vec::new(),
            searxng_url: None,
        }
    }
}

/// 单个 MCP Server 的配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 消息发送 URL（Direct 模式，SSE 不可用时使用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_url: Option<String>,
    /// HTTP 请求头
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    /// Server 类型: stdio / sse / http（自动推断）
    #[serde(default)]
    pub server_type: String,
    #[serde(default)]
    pub parallel_safe: bool,
    /// 工具级别的并行安全配置（按工具名覆盖 Server 级别设置）
    #[serde(default)]
    pub tool_parallel_safe: std::collections::HashMap<String, bool>,
}

/// Provider Pool 配置（熔断器）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderPoolConfig {
    /// 熔断器阈值：连续失败 N 次后断开
    #[serde(default = "default_circuit_breaker_threshold")]
    pub circuit_breaker_threshold: u32,
    /// 熔断器冷却时间（秒）
    #[serde(default = "default_circuit_breaker_cooldown")]
    pub circuit_breaker_cooldown_secs: u64,
}

impl Default for ProviderPoolConfig {
    fn default() -> Self {
        Self {
            circuit_breaker_threshold: default_circuit_breaker_threshold(),
            circuit_breaker_cooldown_secs: default_circuit_breaker_cooldown(),
        }
    }
}

fn default_circuit_breaker_threshold() -> u32 {
    3
}
fn default_circuit_breaker_cooldown() -> u64 {
    30
}

/// 单个 Provider 的配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// API Key（仅从 .env 读取，永不写入或读取自 config.toml）
    #[serde(skip)]
    pub api_key: String,
    /// API 基础 URL（不配置则根据 provider 名称使用默认值）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 模型名称（可选，默认使用 agents.defaults.model）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// API 协议类型：openai（默认）、anthropic、gemini、ollama
    #[serde(default = "default_api_type")]
    pub api_type: String,
    /// 加权轮询权重：Provider Pool 在健康节点间按 weight 比例分流；
    /// 0 = 不参与分流。None（缺省）由 factory 按角色定缺省值：
    /// 主 provider 缺省 10（主备语义），fallback 缺省 1。
    /// 用 Option 而非 serde(default=1)：显式配 1 与"没配"必须可区分，
    /// 否则主 provider 的缺省 10 会被 serde 缺省值提前吞掉（曾出过此 bug）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: None,
            model: None,
            api_type: default_api_type(),
            weight: None,
        }
    }
}

fn default_api_type() -> String {
    "openai".into()
}

/// API 相关配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiConfig {
    /// 模型名称
    #[serde(default = "default_model")]
    pub model: String,

    /// API 基础 URL
    #[serde(default = "default_base_url")]
    pub base_url: String,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            model: default_model(),
            base_url: default_base_url(),
        }
    }
}

/// 请求相关配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestConfig {
    /// 请求超时（秒）
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,

    /// 最大重试次数
    #[serde(default = "default_retries")]
    pub max_retries: u32,
}

impl Default for RequestConfig {
    fn default() -> Self {
        Self {
            timeout_secs: default_timeout(),
            max_retries: default_retries(),
        }
    }
}

/// 记忆与笔记配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    /// MEMORY.md 最大字符数（超出后删除旧条目）
    #[serde(default = "default_memory_md_chars")]
    pub max_memory_md_chars: usize,
    /// USER.md 最大字符数
    #[serde(default = "default_user_md_chars")]
    pub max_user_md_chars: usize,
    /// 是否启用用户画像记忆文件（USER.md），默认开启
    #[serde(default = "default_user_profile_enabled")]
    pub user_profile_enabled: bool,
    /// 是否启用每轮「蒸馏入库」（每轮一次额外 LLM 调用）；默认开启
    ///
    /// 蒸馏把本轮问答压成一句陈述句再写 SQLite；对成本敏感的场景可以关掉，
    /// 关掉后普通对话不再自动写记忆（`memory` 工具、`/note` 不受影响）。
    #[serde(default = "default_distill_enabled")]
    pub distill_enabled: bool,
}

fn default_distill_enabled() -> bool {
    true
}

fn default_user_profile_enabled() -> bool {
    true
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            max_memory_md_chars: default_memory_md_chars(),
            max_user_md_chars: default_user_md_chars(),
            user_profile_enabled: true,
            distill_enabled: true,
        }
    }
}

fn default_memory_md_chars() -> usize {
    2200
}
fn default_user_md_chars() -> usize {
    1375
}

/// 调试配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugConfig {
    /// 是否启用调试追踪（默认关闭）
    #[serde(default)]
    pub enabled: bool,
    /// 调试环缓冲区大小
    #[serde(default = "default_debug_buffer")]
    pub buffer_size: usize,
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer_size: default_debug_buffer(),
        }
    }
}

fn default_debug_buffer() -> usize {
    500
}

/// 显示与截断配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayConfig {
    /// 工具结果最大字符数（超出后截断）
    #[serde(default = "default_tool_result_max_chars")]
    pub tool_result_max_chars: usize,
    /// read_pdf 预览最大字符数
    #[serde(default = "default_read_pdf_max_chars")]
    pub read_pdf_max_chars: usize,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            tool_result_max_chars: default_tool_result_max_chars(),
            read_pdf_max_chars: default_read_pdf_max_chars(),
        }
    }
}

fn default_tool_result_max_chars() -> usize {
    15000
}
fn default_read_pdf_max_chars() -> usize {
    30000
}

/// TUI 主题配置
///
/// 只存主题名；具体颜色由 `tui::theme` 解析（内置预设或 `<data_root>/themes/<name>.toml`）。
/// 用 `save_annotated` 写回时保留本文件的注释。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// 当前主题名（默认 "default"）
    #[serde(default = "default_ui_theme")]
    pub theme: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: default_ui_theme(),
        }
    }
}

fn default_ui_theme() -> String {
    "default".to_string()
}

/// 模型计价配置（元 / 百万 token）
///
/// 仅用于 TUI 状态栏的费用估算，不参与实际计费；未配置的模型回落到内置常量。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PricingConfig {
    /// 按模型名配置的单价（模型名与 `api.model` / `/model set` 的写法一致）
    #[serde(default)]
    pub models: HashMap<String, ModelPrice>,
}

impl PricingConfig {
    /// 取指定模型的单价；未配置返回 None（调用方回落到内置常量）
    pub fn price_for(&self, model: &str) -> Option<ModelPrice> {
        self.models.get(model).copied()
    }
}

/// 单个模型的三档单价（元 / 百万 token）
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    /// 缓存未命中的输入价
    pub input: f64,
    /// 缓存命中的输入价
    pub cache_hit: f64,
    /// 输出价
    pub output: f64,
}

impl Default for ModelPrice {
    /// 内置默认价（DeepSeek flash 档，元 / 百万 token）：
    /// 输入 $0.15 ≈ ¥1.08，缓存命中约为输入价 1 折，输出 $0.60 ≈ ¥4.32
    fn default() -> Self {
        Self {
            input: 1.08,
            cache_hit: 0.108,
            output: 4.32,
        }
    }
}

/// Agent 行为配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Agent Loop 最大轮次（工具调用次数）
    #[serde(default = "default_max_rounds")]
    pub max_rounds: u32,

    /// 上下文压缩阈值比例（0.0~1.0，默认 0.8 即 80%）
    #[serde(default = "default_compression_ratio")]
    pub compression_ratio: f64,

    /// 自动技能提炼间隔（工具调用次数，0=禁用，默认 15）
    #[serde(default = "default_creation_nudge_interval")]
    pub creation_nudge_interval: u32,

    /// 自动记忆提炼间隔（对话轮次，0=禁用，默认 10）
    #[serde(default = "default_memory_nudge_interval")]
    pub memory_nudge_interval: u32,

    /// 默认 Provider 名称（如 "deepseek"、"openai"），空则自动推断
    #[serde(default)]
    pub default_provider: String,

    /// 安全工作目录 — Agent 文件操作限制在此目录树下（空=不限制）
    #[serde(default)]
    pub workspace: String,
    /// 允许的命令前缀白名单（如 ["ls", "cat", "git", "cargo"]，空=不限制）
    #[serde(default)]
    pub command_allowed_prefixes: Vec<String>,
    /// 是否要求用户确认非白名单命令（默认 true）
    #[serde(default = "default_command_require_confirm")]
    pub command_require_confirm: bool,

    /// 是否使用常驻 shell 执行 run_command（默认 false = 每条命令一次性 spawn）
    ///
    /// 开启后连续命令共享工作目录/环境变量（省掉每次启动 shell 的开销）；
    /// 超时或 shell 异常退出会自动杀掉并重建。语义差异：stderr 合并进 stdout、
    /// 极简命令的内置快路径停用（cwd 由 shell 解释）。
    #[serde(default = "default_persistent_shell")]
    pub persistent_shell: bool,

    /// --- 护栏配置 ---
    /// 工具调用护栏总开关（默认 true）
    #[serde(default = "default_guardrails_enabled")]
    pub guardrails_enabled: bool,
    /// 验证失败最大重试次数（默认 3）
    #[serde(default = "default_guardrails_max_retries")]
    pub guardrails_max_retries: u32,
    /// 重复调用抑制滑动窗口大小（秒，默认 60）
    #[serde(default = "default_guardrails_storm_window")]
    pub guardrails_storm_window_secs: u64,
    /// 窗口内允许的最大重复次数（默认 3）
    #[serde(default = "default_guardrails_storm_max_repeats")]
    pub guardrails_storm_max_repeats: u32,

    /// AI 自装工具自动预检 uv / nodejs（默认 false，需在 init 向导里主动开启；安装到 home/bin，不改系统 PATH）
    #[serde(default = "default_bootstrap_tools")]
    pub bootstrap_tools: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_rounds: default_max_rounds(),
            compression_ratio: default_compression_ratio(),
            creation_nudge_interval: default_creation_nudge_interval(),
            memory_nudge_interval: default_memory_nudge_interval(),
            default_provider: String::new(),
            workspace: String::new(),
            command_allowed_prefixes: Vec::new(),
            command_require_confirm: true,
            persistent_shell: default_persistent_shell(),
            guardrails_enabled: default_guardrails_enabled(),
            guardrails_max_retries: default_guardrails_max_retries(),
            guardrails_storm_window_secs: default_guardrails_storm_window(),
            guardrails_storm_max_repeats: default_guardrails_storm_max_repeats(),
            bootstrap_tools: default_bootstrap_tools(),
        }
    }
}

fn default_compression_ratio() -> f64 {
    0.8
}
fn default_creation_nudge_interval() -> u32 {
    15
}
fn default_memory_nudge_interval() -> u32 {
    10
}
fn default_command_require_confirm() -> bool {
    true
}

fn default_persistent_shell() -> bool {
    false
}
fn default_guardrails_enabled() -> bool {
    true
}
fn default_guardrails_max_retries() -> u32 {
    3
}
fn default_guardrails_storm_window() -> u64 {
    60
}
fn default_guardrails_storm_max_repeats() -> u32 {
    3
}
fn default_bootstrap_tools() -> bool {
    // 默认关闭：安装需要联网下载，阻塞式预检会拖慢首次启动；
    // 由 init 向导主动询问后再开启
    false
}

// ---------------------------------------------------------------------------
// 审批分级配置（Approval Gate）
// ---------------------------------------------------------------------------

/// 审批策略模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// 不启用闸门，行为与改造前完全一致（默认）
    #[default]
    Legacy,
    /// 危险档交给 Approver 询问（TUI 弹窗；无审批通道的来源按拒绝处理）
    Ask,
    /// 直接放行（yolo）
    Auto,
    /// 直接拒绝
    Deny,
}

/// 审批分级配置（Approval Gate）
///
/// 风险档（只读 / 写入 / 执行 / 联网）由 `src/tools/approval.rs` 的内置分级表决定；
/// 本配置只负责**按来源**给出策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalConfig {
    /// 未列出来源的缺省策略（legacy | ask | auto | deny，默认 legacy）
    #[serde(default)]
    pub mode: ApprovalMode,
    /// 按来源覆盖（来源 = session key 前缀：tui / acp / telegram / wechat / wecom / qq）
    #[serde(default)]
    pub origins: HashMap<String, ApprovalMode>,
    /// 不询问直接放行的工具名（即使属于危险档，如 ["run_command"]）
    #[serde(default)]
    pub allow_tools: Vec<String>,
    /// 询问超时秒数（超时按拒绝处理；0 = 不超时）
    #[serde(default = "default_approval_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::Legacy,
            origins: HashMap::new(),
            allow_tools: Vec::new(),
            timeout_secs: default_approval_timeout_secs(),
        }
    }
}

impl ApprovalConfig {
    /// 取某来源的策略（未列入 `origins` 时回落 `mode`）
    pub fn mode_for(&self, origin: &str) -> ApprovalMode {
        self.origins
            .get(origin)
            .copied()
            .unwrap_or(self.mode)
    }
}

fn default_approval_timeout_secs() -> u64 {
    120
}

/// 策略模式的 TOML 取值（与 serde rename_all = "lowercase" 一致）
fn approval_mode_str(m: ApprovalMode) -> &'static str {
    match m {
        ApprovalMode::Legacy => "legacy",
        ApprovalMode::Ask => "ask",
        ApprovalMode::Auto => "auto",
        ApprovalMode::Deny => "deny",
    }
}

// ---------------------------------------------------------------------------
// 生命周期钩子配置（Hooks）
// ---------------------------------------------------------------------------

/// 生命周期钩子：在工具调用前后执行用户指定的 shell 命令
///
/// 空字符串 = 不启用（默认，零行为变化）。钩子收到的环境变量见 `src/tools/hooks.rs`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HooksConfig {
    /// 工具执行前触发：退出码非 0 → 拒绝本次调用（输出摘要回给模型）
    #[serde(default)]
    pub pre_tool_use: String,
    /// 工具执行后触发：只观测/记录，不影响工具结果
    #[serde(default)]
    pub post_tool_use: String,
    /// 钩子超时秒数（超时：pre 按拒绝、post 忽略；0 = 不超时）
    #[serde(default = "default_hooks_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            pre_tool_use: String::new(),
            post_tool_use: String::new(),
            timeout_secs: default_hooks_timeout_secs(),
        }
    }
}

fn default_hooks_timeout_secs() -> u64 {
    10
}

// ---------------------------------------------------------------------------
// Context 折叠配置（D23：docs/decisions/D23-context-fold.md §2.6）
// ---------------------------------------------------------------------------

/// Context 折叠配置 — 上下文窗口大小与软/硬触发阈值
///
/// 原 `session.rs` 中硬编码的 `const CONTEXT_WINDOW: usize = 128000` 移入此处，
/// 软 nudge（60%）与硬兜底（90%）阈值均可调。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextConfig {
    /// 上下文窗口大小（token，默认 128000）
    ///
    /// token 为 `Context::estimated_tokens()` 的估算口径（bytes/2）
    #[serde(default = "default_context_window_tokens")]
    pub window_tokens: usize,

    /// 压缩阈值比例（0.0~1.0，默认 0.8；原 [agent].compression_ratio 迁移至此，
    /// 兼容路径 `Context::compress()` 的自检阈值）
    #[serde(default = "default_context_compress_ratio")]
    pub compress_ratio: f64,

    /// 软 nudge 阈值比例（0.0~1.0，默认 0.6；超过后注入折叠引导 system 消息）
    #[serde(default = "default_context_nudge_ratio")]
    pub nudge_ratio: f64,

    /// 硬兜底阈值比例（0.0~1.0，默认 0.9；超过后自动折叠最老可折叠范围）
    #[serde(default = "default_context_hard_ratio")]
    pub hard_ratio: f64,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            window_tokens: default_context_window_tokens(),
            compress_ratio: default_context_compress_ratio(),
            nudge_ratio: default_context_nudge_ratio(),
            hard_ratio: default_context_hard_ratio(),
        }
    }
}

fn default_context_window_tokens() -> usize {
    128000
}
fn default_context_compress_ratio() -> f64 {
    0.8
}
fn default_context_nudge_ratio() -> f64 {
    0.6
}
fn default_context_hard_ratio() -> f64 {
    0.9
}

/// D23 迁移：旧 `[agent].compression_ratio` → `[context].compress_ratio`
///
/// - 旧键显式设置、新键为默认值 → 迁移旧值到新键并告警；
/// - 新旧都显式设置 → 新键优先，告警旧值被忽略；
/// - 其余情况（旧键默认）→ 无动作。
fn migrate_legacy_compression_ratio(cfg: &mut Config) {
    let legacy = cfg.agent.compression_ratio;
    let newv = cfg.context.compress_ratio;
    if (legacy - default_compression_ratio()).abs() > 1e-9 {
        if (newv - default_context_compress_ratio()).abs() < 1e-9 {
            cfg.context.compress_ratio = legacy;
            tracing::warn!(
                "[agent].compression_ratio = {} 已迁移至 [context].compress_ratio（建议更新配置文件）",
                legacy
            );
        } else {
            tracing::warn!(
                "[agent].compression_ratio = {} 已被 [context].compress_ratio = {} 取代，忽略旧值",
                legacy,
                newv
            );
        }
    }
}

// ---- 默认值 ----

fn default_model() -> String {
    "deepseek-v4-flash".into()
}

fn default_base_url() -> String {
    "https://api.deepseek.com".into()
}

fn default_timeout() -> u64 {
    60
}

fn default_retries() -> u32 {
    3
}

fn default_max_rounds() -> u32 {
    50
}

impl Default for Config {
    fn default() -> Self {
        let mut providers = std::collections::HashMap::new();
        providers.insert("deepseek".into(), ProviderConfig::default());
        Self {
            api_key: String::new(),
            api: ApiConfig::default(),
            providers,
            request: RequestConfig::default(),
            memory: MemoryConfig::default(),
            debug: DebugConfig::default(),
            display: DisplayConfig::default(),
            ui: UiConfig::default(),
            pricing: PricingConfig::default(),
            agent: AgentConfig::default(),
            context: ContextConfig::default(),
            provider_pool: ProviderPoolConfig::default(),
            channels: ChannelsConfig::default(),
            gateway: GatewayConfig::default(),
            scheduler: SchedulerConfig::default(),
            wasm: WasmPluginConfig::default(),
            mcp: McpConfig::default(),
            search: SearchConfig::default(),
            proxy: ProxyConfig::default(),
            liteparse: LiteParseSettings::default(),
            knowledge: KnowledgeConfig::default(),
            jev: JevConfig::default(),
            approval: ApprovalConfig::default(),
            hooks: HooksConfig::default(),
        }
    }
}

impl Config {
    /// 从指定路径加载配置（config.toml + .env）
    ///
    /// 加载顺序：
    /// 1. 读取 `config.toml`（非敏感配置）
    /// 2. 读取同目录下的 `.env`（API Key）
    pub fn load(config_path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let config_dir = config_path.as_ref().parent().unwrap_or(Path::new("."));

        // 1. 加载 config.toml
        let mut cfg = match std::fs::read_to_string(config_path.as_ref()) {
            Ok(content) => toml::from_str(&content).map_err(ConfigError::Parse)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(ConfigError::Io(e)),
        };

        // D23 迁移：旧 [agent].compression_ratio → [context].compress_ratio
        migrate_legacy_compression_ratio(&mut cfg);

        // 2. 从 .env 加载所有 Provider 的 API Key
        //    格式: {PROVIDER_NAME_UPPER}_API_KEY=sk-xxx
        //    如: DEEPSEEK_API_KEY, OPENAI_API_KEY, SILICONFLOW_API_KEY
        let env_path = config_dir.join(ENV_FILE_NAME);
        if let Ok(content) = std::fs::read_to_string(&env_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = value.trim().to_string();
                    // 兼容旧版 DEEPSEEK_API_KEY → Config.api_key
                    if key == "DEEPSEEK_API_KEY" {
                        cfg.api_key = value.clone();
                        // 同步到 providers.deepseek
                        let ds = cfg.providers.entry("deepseek".into()).or_default();
                        if ds.api_key.is_empty() {
                            ds.api_key = value;
                        }
                        continue;
                    }
                    // TYPESAFE_API_KEY → jev.api_key（D18 判断层）
                    // continue 避免被下方通用逻辑误注册为 LLM provider
                    if key == "TYPESAFE_API_KEY" {
                        cfg.jev.api_key = value.clone();
                        continue;
                    }
                    // 通用格式: {PROVIDER}_API_KEY → providers.{provider_lower}.api_key
                    if let Some(rest) = key.strip_suffix("_API_KEY") {
                        if !rest.is_empty() {
                            let provider_name = rest.to_lowercase();
                            let entry = cfg.providers.entry(provider_name).or_default();
                            entry.api_key = value.clone();
                        }
                    }
                    // SERPER_API_KEY → search.serper_api_key
                    if key == "SERPER_API_KEY" {
                        cfg.search.serper_api_key = value.clone();
                    }
                    // SEARCH_PROXY → search.proxy
                    if key == "SEARCH_PROXY" {
                        cfg.search.proxy = Some(value.clone());
                    }
                    // WECOM_BOT_SECRET → channels.wecom.bot_secret（D19 stream 模式）
                    if key == "WECOM_BOT_SECRET" {
                        cfg.channels.wecom.bot_secret = value.clone();
                        continue;
                    }
                    // TELEGRAM_BOT_TOKEN → channels.telegram.bot_token
                    if key == "TELEGRAM_BOT_TOKEN" {
                        cfg.channels.telegram.bot_token = value.clone();
                    }
                    // QQ_BOT_APP_ID / QQ_BOT_APP_SECRET
                    if key == "QQ_BOT_APP_ID" {
                        cfg.channels.qq.app_id = value.clone();
                    }
                    if key == "QQ_BOT_APP_SECRET" {
                        cfg.channels.qq.app_secret = value.clone();
                    }
                }
            }
        }

        // 3. D18: Jev 判断层默认走代理（api.typesafe.ai 国内默认不可达）；显式配置优先
        if cfg.jev.enabled {
            cfg.proxy.rules.entry("jev".to_string()).or_insert(true);
        }

        // 4. 向后兼容：如果 [providers] 为空但 [api] 有配置，自动迁移
        if cfg.providers.is_empty() && !cfg.api.model.is_empty() {
            let mut deepseek = ProviderConfig::default();
            if !cfg.api_key.is_empty() {
                deepseek.api_key = cfg.api_key.clone();
            }
            if cfg.api.base_url != default_base_url() {
                deepseek.base_url = Some(cfg.api.base_url.clone());
            }
            deepseek.model = Some(cfg.api.model.clone());
            cfg.providers.insert("deepseek".into(), deepseek);
        } else if cfg.providers.is_empty() {
            // 默认初始化 deepseek
            cfg.providers
                .insert("deepseek".into(), ProviderConfig::default());
        }

        // 3c. 向后兼容：迁移 channels.wechat.proxy → proxy
        if let Some(ref wechat_proxy) = cfg.channels.wechat.proxy {
            if !wechat_proxy.is_empty() {
                if cfg.proxy.url.is_none() {
                    cfg.proxy.url = Some(wechat_proxy.clone());
                }
                cfg.proxy.rules.insert("wechat".to_string(), true);
            }
        }

        // 4. 环境变量覆盖 base_url（优先级：环境变量 > config.toml > 默认值）
        if let Ok(val) = std::env::var(ENV_BASE_URL) {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                cfg.api.base_url = trimmed.clone();
                // 同步到 providers 中的 deepseek
                if let Some(ds) = cfg.providers.get_mut("deepseek") {
                    ds.base_url = Some(trimmed);
                }
            }
        }

        // 5. 将 .env 的 api_key 同步到 providers.deepseek（如果没设）
        if !cfg.api_key.is_empty() {
            if let Some(ds) = cfg.providers.get_mut("deepseek") {
                if ds.api_key.is_empty() {
                    ds.api_key = cfg.api_key.clone();
                }
            }
        }

        Ok(cfg)
    }

    // 保存非敏感配置到 `config.toml`（不会写入 API Key）
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let content = toml::to_string_pretty(self).map_err(ConfigError::Serialize)?;
        std::fs::write(path.as_ref(), content).map_err(ConfigError::Io)
    }

    /// 保存带完整注释的配置文件（保留注释，只替换用户修改过的值）
    pub fn save_annotated(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let template = Self::generate_annotated_template();
        let compact = toml::to_string_pretty(self).map_err(ConfigError::Serialize)?;
        let merged = merge_template_with_config(&template, &compact);
        std::fs::write(path.as_ref(), merged).map_err(ConfigError::Io)
    }

    /// 保存所有 Provider 的 API Key 到 `.env` 文件
    ///
    /// 采用**合并写入**：已有的同名键就地替换，其余行（消息通道 token、注释等）原样保留，
    /// 避免重跑 `rhermes init` 时把用户手工维护的内容整体覆盖掉。
    pub fn save_api_key(&self, config_path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let config_dir = config_path.as_ref().parent().unwrap_or(Path::new("."));
        let env_path = config_dir.join(ENV_FILE_NAME);

        // 遍历所有 provider 得到本次要写入的 {PROVIDER}_API_KEY
        // （不再单独写顶层 api_key 到 DEEPSEEK_API_KEY，避免重复和错位）
        let updates: Vec<(String, String)> = self
            .providers
            .iter()
            .filter(|(_, p)| !p.api_key.is_empty())
            .map(|(name, p)| {
                (
                    format!("{}_API_KEY", name.to_uppercase()),
                    p.api_key.clone(),
                )
            })
            .collect();

        // 读旧内容；只有「文件不存在」才新建，其余读取错误直接上报，避免误清空
        let existing = match std::fs::read_to_string(&env_path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(ConfigError::Io(e)),
        };

        let content = merge_env_content(existing.as_deref(), updates);
        std::fs::write(&env_path, &content).map_err(ConfigError::Io)?;

        // 安全: 设置 .env 文件权限为仅 owner 可读写（Unix）
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) =
                std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o600))
            {
                tracing::warn!("⚠ 无法设置 .env 文件权限: {e}");
            }
        }
        // Windows: 文件 ACL 由 NTFS 管理

        Ok(())
    }

    /// 是否已配置（有 API Key）
    pub fn is_configured(&self) -> bool {
        // 检查所有 provider 是否有 api_key
        for p in self.providers.values() {
            if !p.api_key.is_empty() {
                return true;
            }
        }
        !self.api_key.is_empty()
    }

    /// 生成带完整注释的 config.toml 模板
    pub fn generate_template(path: impl AsRef<Path>) -> Result<(), std::io::Error> {
        let template = Self::generate_annotated_template();
        std::fs::write(path, template)
    }

    /// 生成带完整注释的 config.toml 模板字符串
    ///
    /// 所有值来自 Config::default()，注释硬编码为中文。
    /// 空值字段用注释形式展示（# key = value）。
    pub fn generate_annotated_template() -> String {
        let d = Config::default();
        let mut s = String::new();

        // 文件头
        s.push_str("# RHermes 配置文件\n");
        s.push_str("#\n");
        s.push_str("# 首次使用: rhermes config init 生成此文件\n");
        s.push_str("# API Key 等敏感信息请放在同目录的 .env 文件中\n");
        s.push_str("#\n\n");

        // ── API 配置 ──
        s.push_str("# ── API 配置（向后兼容，等价于 [providers.deepseek]）──\n");
        s.push_str("[api]\n");
        s.push_str(&format!("# 模型名称\nmodel = {:?}\n", d.api.model));
        s.push_str(&format!("# API 基础 URL（DeepSeek: https://api.deepseek.com, 智谱: https://open.bigmodel.cn/api/paas/v4, OpenAI: https://api.openai.com/v1）\nbase_url = {:?}\n\n", d.api.base_url));

        // ── 多 Provider 配置 ──
        s.push_str("# ── 多 Provider 配置 ──\n");
        s.push_str("# 每个 Provider 对应一个 AI 服务商，格式: [providers.{name}]\n");
        s.push_str("# API Key 从 .env 读取: {NAME}_API_KEY=xxx\n");
        s.push_str(
            "# 支持的 provider: deepseek, openai, zhipu, siliconflow, moonshot, ollama 等\n",
        );
        s.push_str("[providers.deepseek]\n");
        s.push_str("# API 协议类型: openai（默认）/ anthropic / gemini / ollama\n");
        s.push_str(&format!(
            "api_type = {:?}\n",
            d.providers
                .get("deepseek")
                .map(|p| &p.api_type)
                .unwrap_or(&default_api_type())
        ));
        s.push_str("# 可选覆盖 base_url 和 model:\n");
        s.push_str("# base_url = \"https://api.deepseek.com\"\n");
        s.push_str("# model = \"deepseek-v4-flash\"\n");
        s.push_str("# 加权轮询权重（缺省 1；主 provider 建议更高如 10，0 = 不参与分流）\n");
        s.push_str("# weight = 1\n\n");

        s.push_str("# 示例：更多 Provider 配置（取消注释启用）\n");
        s.push_str("# [providers.zhipu]\n");
        s.push_str("# api_type = \"openai\"\n");
        s.push_str("# base_url = \"https://open.bigmodel.cn/api/paas/v4\"\n");
        s.push_str("# model = \"glm-5.1\"\n\n");
        s.push_str("# [providers.openai]\n");
        s.push_str("# api_type = \"openai\"\n");
        s.push_str("# base_url = \"https://api.openai.com/v1\"\n");
        s.push_str("# model = \"gpt-4o\"\n\n");

        // ── 请求配置 ──
        s.push_str("# ── 请求配置 ──\n");
        s.push_str("[request]\n");
        s.push_str("# API 请求超时（秒）\n");
        s.push_str(&format!("timeout_secs = {}\n", d.request.timeout_secs));
        s.push_str("# 请求失败最大重试次数\n");
        s.push_str(&format!("max_retries = {}\n\n", d.request.max_retries));

        // ── Jev 判断层（D18）──
        s.push_str("# ── Jev 判断层（D18，详见 docs/decisions/D18-jev-judge.md）──\n");
        s.push_str("# 高频结构化判断（如记忆保存过滤）；未启用时全部走原有行为\n");
        s.push_str("# API Key 放同目录 .env: TYPESAFE_API_KEY=xxx\n");
        s.push_str("[jev]\n");
        s.push_str(&format!("enabled = {}\n", d.jev.enabled));
        s.push_str("# 模型（阈值调优后应锁定版本；内网 Ollama 如 winnow:e4b）\n");
        s.push_str(&format!("model = {:?}\n", d.jev.model));
        s.push_str("# 端点（官方 https://api.typesafe.ai；内网 Ollama 兼容端点均可）\n");
        s.push_str(&format!("base_url = {:?}\n", d.jev.base_url));
        s.push_str(&format!("timeout_secs = {}\n", d.jev.timeout_secs));
        s.push_str(&format!("min_confidence = {}\n\n", d.jev.min_confidence));

        // ── 记忆配置 ──
        s.push_str("# ── 记忆与笔记配置 ──\n");
        s.push_str("[memory]\n");
        s.push_str("# MEMORY.md 最大字符数（超出后自动删除旧条目）\n");
        s.push_str(&format!(
            "max_memory_md_chars = {}\n",
            d.memory.max_memory_md_chars
        ));
        s.push_str("# USER.md 最大字符数\n");
        s.push_str(&format!(
            "max_user_md_chars = {}\n",
            d.memory.max_user_md_chars
        ));
        s.push_str("# 是否启用用户画像文件（USER.md）\n");
        s.push_str(&format!(
            "user_profile_enabled = {}\n",
            d.memory.user_profile_enabled
        ));
        s.push_str("# 是否启用每轮记忆蒸馏（额外一次 LLM 调用；关掉则不自动写记忆）\n");
        s.push_str(&format!(
            "distill_enabled = {}\n\n",
            d.memory.distill_enabled
        ));

        // ── 调试配置 ──
        s.push_str("# ── 调试配置 ──\n");
        s.push_str("[debug]\n");
        s.push_str("# 是否启用调试追踪\n");
        s.push_str(&format!("enabled = {}\n", d.debug.enabled));
        s.push_str("# 调试环缓冲区大小（条数）\n");
        s.push_str(&format!("buffer_size = {}\n\n", d.debug.buffer_size));

        // ── 显示配置 ──
        s.push_str("# ── 显示与截断配置 ──\n");
        s.push_str("[display]\n");
        s.push_str("# 工具返回结果最大字符数（超出后截断）\n");
        s.push_str(&format!(
            "tool_result_max_chars = {}\n",
            d.display.tool_result_max_chars
        ));
        s.push_str("# read_pdf 预览最大字符数\n");
        s.push_str(&format!(
            "read_pdf_max_chars = {}\n\n",
            d.display.read_pdf_max_chars
        ));

        // ── TUI 主题 ──
        s.push_str("# ── TUI 主题（/theme 可切换，详见 docs/tui-themes.md）──\n");
        s.push_str("[ui]\n");
        s.push_str("# 内置：default / light / nord / gruvbox-dark\n");
        s.push_str("# 自定义：放到 home/themes/<名字>.toml，此处填文件名\n");
        s.push_str(&format!("theme = {:?}\n\n", d.ui.theme));

        // ── 模型计价 ──
        let default_price = ModelPrice::default();
        s.push_str("# ── 模型计价（元 / 百万 token；状态栏金额为估算值）──\n");
        s.push_str("# 按模型名配置三档单价；未列出的模型回落到内置默认价\n");
        s.push_str("# 模型名含点号时需加引号，如 [pricing.models.\"glm-4.7\"]\n");
        s.push_str("[pricing.models.deepseek-v4-flash]\n");
        s.push_str(&format!(
            "# 缓存未命中的输入价\ninput = {}\n",
            default_price.input
        ));
        s.push_str(&format!(
            "# 缓存命中的输入价\ncache_hit = {}\n",
            default_price.cache_hit
        ));
        s.push_str(&format!("# 输出价\noutput = {}\n\n", default_price.output));

        // ── Agent 配置 ──
        s.push_str("# ── Agent 行为配置 ──\n");
        s.push_str("[agent]\n");
        s.push_str("# Agent Loop 最大轮次（工具调用次数上限）\n");
        s.push_str(&format!("max_rounds = {}\n", d.agent.max_rounds));
        s.push_str("# 上下文压缩阈值比例（0.0~1.0，达到后触发压缩）\n");
        s.push_str(&format!(
            "compression_ratio = {}\n",
            d.agent.compression_ratio
        ));
        s.push_str("# 自动技能提炼间隔（工具调用次数，0=禁用）\n");
        s.push_str(&format!(
            "creation_nudge_interval = {}\n",
            d.agent.creation_nudge_interval
        ));
        s.push_str("# 自动记忆提炼间隔（对话轮次，0=禁用）\n");
        s.push_str(&format!(
            "memory_nudge_interval = {}\n",
            d.agent.memory_nudge_interval
        ));
        s.push_str("# 默认 Provider 名称（如 \"deepseek\" / \"zhipu\"，空则根据模型名自动推断）\n");
        if d.agent.default_provider.is_empty() {
            s.push_str("# default_provider = \"\"\n");
        } else {
            s.push_str(&format!(
                "default_provider = {:?}\n",
                d.agent.default_provider
            ));
        }
        s.push_str("# 安全工作目录（Agent 文件操作限制在此目录下，空=不限制）\n");
        if d.agent.workspace.is_empty() {
            s.push_str("# workspace = \"\"\n");
        } else {
            s.push_str(&format!("workspace = {:?}\n", d.agent.workspace));
        }
        if d.agent.command_allowed_prefixes.is_empty() {
            s.push_str("# 命令白名单（如 [\"ls\", \"cat\", \"git\", \"cargo\"]，空=不限制）\n");
            s.push_str("# command_allowed_prefixes = [\"ls\", \"cat\", \"git\"]\n");
        } else {
            let prefixes: String = d
                .agent
                .command_allowed_prefixes
                .iter()
                .map(|p| format!("\"{}\"", p))
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!("command_allowed_prefixes = [{}]\n", prefixes));
        }
        s.push_str(&format!(
            "command_require_confirm = {}\n",
            d.agent.command_require_confirm
        ));
        s.push_str("# 是否使用常驻 shell（默认 false；开启后连续命令共享 cwd/环境变量，\n");
        s.push_str("# 超时或 shell 异常会自动杀掉并重建；stderr 合并进 stdout）\n");
        s.push_str(&format!(
            "persistent_shell = {}\n",
            d.agent.persistent_shell
        ));
        s.push_str("# ── 护栏（guardrails）──\n");
        s.push_str("# 工具调用护栏总开关（验证失败重试 / 重复调用抑制；默认 true）\n");
        s.push_str(&format!(
            "guardrails_enabled = {}\n",
            d.agent.guardrails_enabled
        ));
        s.push_str("# 验证失败最大重试次数（默认 3）\n");
        s.push_str(&format!(
            "guardrails_max_retries = {}\n",
            d.agent.guardrails_max_retries
        ));
        s.push_str("# 重复调用抑制滑动窗口大小（秒，默认 60）\n");
        s.push_str(&format!(
            "guardrails_storm_window_secs = {}\n",
            d.agent.guardrails_storm_window_secs
        ));
        s.push_str("# 窗口内允许的最大重复次数（默认 3）\n");
        s.push_str(&format!(
            "guardrails_storm_max_repeats = {}\n",
            d.agent.guardrails_storm_max_repeats
        ));
        s.push_str("# 护栏说明文档见 docs/guardrails.md（文档不入此示例）\n");
        s.push_str("# 启动时把 uv/Node.js 预装到 home/bin，并加入 run_command 子进程 PATH\n");
        s.push_str("# 默认 false：需要联网下载，请在 rhermes init 向导里主动开启\n");
        s.push_str(&format!(
            "bootstrap_tools = {}\n\n",
            d.agent.bootstrap_tools
        ));
        s.push('\n');

        // ── 审批分级（Approval Gate）──
        s.push_str("# ── 审批分级（Approval Gate）──\n");
        s.push_str("# 风险档：只读 / 写入 / 执行 / 联网；只读档恒放行，不询问\n");
        s.push_str("# 策略：legacy=不启用闸门（默认，行为同改造前）· ask=危险档询问 · auto=放行 · deny=拒绝\n");
        s.push_str("[approval]\n");
        s.push_str(&format!(
            "mode = \"{}\"\n",
            approval_mode_str(d.approval.mode)
        ));
        s.push_str("# 不询问直接放行的工具名（即使属于危险档），如 [\"run_command\"]\n");
        if d.approval.allow_tools.is_empty() {
            s.push_str("# allow_tools = []\n");
        } else {
            let tools: String = d
                .approval
                .allow_tools
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!("allow_tools = [{tools}]\n"));
        }
        s.push_str("# 询问超时秒数（超时按拒绝处理；0 = 不超时）\n");
        s.push_str(&format!("timeout_secs = {}\n", d.approval.timeout_secs));
        if d.approval.origins.is_empty() {
            s.push_str("# 按来源覆盖（来源 = session key 前缀：tui / acp / telegram / wechat / wecom / qq）\n");
            s.push_str("# [approval.origins]\n");
            s.push_str("# tui = \"ask\"\n");
            s.push_str("# telegram = \"deny\"\n");
        } else {
            s.push_str("\n[approval.origins]\n");
            let mut keys: Vec<&String> = d.approval.origins.keys().collect();
            keys.sort();
            for k in keys {
                s.push_str(&format!(
                    "{} = \"{}\"\n",
                    k,
                    approval_mode_str(d.approval.origins[k])
                ));
            }
        }
        s.push('\n');

        // ── 生命周期钩子（Hooks）──
        s.push_str("# ── 生命周期钩子（Hooks）──\n");
        s.push_str("# 在工具调用前后执行 shell 命令；空字符串 = 不启用（默认）\n");
        s.push_str("# 环境变量：RHERMES_TOOL / RHERMES_TOOL_ARGS / RHERMES_ORIGIN\n");
        s.push_str("#           （post 另有 RHERMES_TOOL_OK / RHERMES_TOOL_OUTPUT）\n");
        s.push_str("# pre_tool_use 退出码非 0 → 拒绝本次调用（输出摘要回给模型）\n");
        s.push_str("[hooks]\n");
        if d.hooks.pre_tool_use.is_empty() {
            s.push_str("# pre_tool_use = \"\"\n");
        } else {
            s.push_str(&format!("pre_tool_use = {:?}\n", d.hooks.pre_tool_use));
        }
        if d.hooks.post_tool_use.is_empty() {
            s.push_str("# post_tool_use = \"\"\n");
        } else {
            s.push_str(&format!("post_tool_use = {:?}\n", d.hooks.post_tool_use));
        }
        s.push_str("# 钩子超时秒数（超时：pre 按拒绝、post 忽略；0 = 不超时）\n");
        s.push_str(&format!("timeout_secs = {}\n\n", d.hooks.timeout_secs));

        // ── Context 折叠配置（D23）──
        s.push_str("# ── Context 折叠配置（D23，详见 docs/decisions/D23-context-fold.md）──\n");
        s.push_str("[context]\n");
        s.push_str("# 上下文窗口大小（token 估算口径）\n");
        s.push_str(&format!(
            "window_tokens = {}\n",
            d.context.window_tokens
        ));
        s.push_str("# 压缩阈值比例（原 [agent].compression_ratio 迁移至此；兼容压缩路径自检阈值）\n");
        s.push_str(&format!(
            "compress_ratio = {}\n",
            d.context.compress_ratio
        ));
        s.push_str("# 软 nudge 阈值（超过注入折叠引导 system 消息，每 3 轮最多一次）\n");
        s.push_str(&format!(
            "nudge_ratio = {}\n",
            d.context.nudge_ratio
        ));
        s.push_str("# 硬兜底阈值（超过自动折叠最老可折叠范围）\n");
        s.push_str(&format!("hard_ratio = {}\n\n", d.context.hard_ratio));

        // ── Provider Pool ──
        s.push_str("# ── Provider Pool 配置（熔断器）──\n");
        s.push_str("[provider_pool]\n");
        s.push_str("# 熔断器阈值：连续失败 N 次后断开该 Provider\n");
        s.push_str(&format!(
            "circuit_breaker_threshold = {}\n",
            d.provider_pool.circuit_breaker_threshold
        ));
        s.push_str("# 熔断器冷却时间（秒）\n");
        s.push_str(&format!(
            "circuit_breaker_cooldown_secs = {}\n\n",
            d.provider_pool.circuit_breaker_cooldown_secs
        ));

        // ── 通道配置 ──
        s.push_str("# ── 消息通道配置 ──\n\n");

        // wecom（D19：智能机器人长连接，免回调；旧 webhook/自建应用字段已废弃）
        s.push_str("# 企业微信智能机器人通道（长连接，免回调，无需公网）\n[channels.wecom]\n");
        s.push_str(&format!("enabled = {}\n", d.channels.wecom.enabled));
        s.push_str("# 机器人 BotID（企微管理后台 → 智能机器人 → 创建，选择「使用长连接」）\n");
        s.push_str(&format!("bot_id = {:?}\n", d.channels.wecom.bot_id));
        s.push_str("# Secret 放同目录 .env: WECOM_BOT_SECRET=xxx（仅创建时可见）\n");
        s.push_str("# 允许的发送者列表（空=全部允许）\n# allow_from = []\n");
        s.push_str("# 长连接网关（默认官方，一般不用改）\n# ws_url = \"wss://openws.work.weixin.qq.com\"\n\n");

        // wechat
        s.push_str("# 微信个号 iLink Bot 通道\n[channels.wechat]\n");
        s.push_str(&format!("enabled = {}\n", d.channels.wechat.enabled));
        s.push_str("# 代理地址（可选，支持 http:// 和 socks5://）\n# proxy = \"socks5://127.0.0.1:1080\"\n");
        s.push_str(&format!(
            "poll_interval_secs = {}\n",
            d.channels.wechat.poll_interval_secs
        ));
        s.push_str("# Token 刷新后自动保存路径\ntoken_path = \"home/wechat_token.txt\"\n\n");

        // telegram
        s.push_str("# Telegram Bot 通道\n[channels.telegram]\n");
        s.push_str(&format!("enabled = {}\n", d.channels.telegram.enabled));
        s.push_str("# Bot Token 请在 .env 中设置 TELEGRAM_BOT_TOKEN\n");
        s.push_str("# allowed_chats = []\n");
        s.push_str(&format!(
            "poll_timeout_secs = {}\n\n",
            d.channels.telegram.poll_timeout_secs
        ));

        // qq（官方 Bot API：WSS 收 + REST 发，凭证放 .env）
        s.push_str("# QQ 官方 Bot 通道（群聊 + C2C 私聊）\n[channels.qq]\n");
        s.push_str(&format!("enabled = {}\n", d.channels.qq.enabled));
        s.push_str("# AppID/AppSecret 放同目录 .env: QQ_BOT_APP_ID / QQ_BOT_APP_SECRET\n");
        s.push_str("# 允许的群 openid 白名单（空=全部允许）\n# allowed_groups = []\n");
        s.push_str(&format!(
            "allow_private_chat = {}\n",
            d.channels.qq.allow_private_chat
        ));
        s.push_str("# 沙箱环境（调试用）\n# sandbox = false\n\n");

        // ── 代理 ──
        s.push_str("# ── 网络代理 ──\n[proxy]\n");
        s.push_str(
            "# 代理模式: \"all\"（全部走代理）/ \"off\"（不走代理）/ \"auto\"（按 rules 决定）\n",
        );
        let mode_str = match d.proxy.mode {
            crate::core::ProxyMode::All => "all",
            crate::core::ProxyMode::Off => "off",
            crate::core::ProxyMode::Auto => "auto",
        };
        s.push_str(&format!("mode = {:?}\n", mode_str));
        s.push_str("# 代理 URL（支持 http:// 和 socks5://），取消注释启用\n");
        s.push_str("# url = \"socks5://127.0.0.1:1080\"\n");
        s.push_str("# 不走代理的域名/IP（支持 *. 通配符，推荐配置：）\n");
        s.push_str("# no_proxy = [\n");
        s.push_str("#     \"api.deepseek.com\",\n");
        s.push_str("#     \"open.bigmodel.cn\",\n");
        s.push_str("#     \"*.weixin.qq.com\",\n");
        s.push_str("#     \"qyapi.weixin.qq.com\",\n");
        s.push_str("#     \"localhost\",\n");
        s.push_str("#     \"127.0.0.1\",\n");
        s.push_str("# ]\n\n");

        // proxy.rules
        s.push_str("# 功能开关（仅 mode=\"auto\" 时生效）\n[proxy.rules]\n");
        let default_rules = [
            "llm",
            "web_search",
            "web_fetch",
            "wechat",
            "wecom",
            "telegram",
            "qq",
            "command",
        ];
        let default_values = [true, true, true, false, false, true, false, false];
        let rule_comments = [
            "# AI API 请求（DeepSeek/GLM 由 no_proxy 排除）",
            "# 搜索工具（DDG/Serper，国内不可达）",
            "# 网页抓取（国内域名由 no_proxy 排除）",
            "# 微信通道",
            "# 企业微信",
            "# Telegram 通道（国内不可达）",
            "# QQ 通道（api.sgroup.qq.com 国内可直连）",
            "# 子进程 HTTP_PROXY 环境变量注入",
        ];
        for (i, name) in default_rules.iter().enumerate() {
            s.push_str(&format!(
                "{} = {}   {}\n",
                name, default_values[i], rule_comments[i]
            ));
        }
        s.push('\n');

        // ── Gateway ──
        s.push_str("# ── Gateway 守护进程配置 ──\n[gateway]\n");
        s.push_str("# 是否启用 gateway 模式\n");
        s.push_str(&format!("enabled = {}\n", d.gateway.enabled));
        s.push_str("# 启动时自动启用的通道列表\n");
        let channels_str: Vec<String> = d
            .gateway
            .channels
            .iter()
            .map(|c| format!("\"{}\"", c))
            .collect();
        s.push_str(&format!("channels = [{}]\n", channels_str.join(", ")));
        s.push_str(&format!(
            "# PID 文件路径\npid_file = {:?}\n",
            d.gateway.pid_file
        ));
        s.push_str(&format!(
            "# 日志文件路径\nlog_file = {:?}\n\n",
            d.gateway.log_file
        ));

        // ── Scheduler ──
        s.push_str("# ── 定时任务调度器 ──\n[scheduler]\n");
        s.push_str(&format!("enabled = {}\n", d.scheduler.enabled));
        s.push_str("# 最多同时执行的任务数\n");
        s.push_str(&format!(
            "max_concurrent_tasks = {}\n",
            d.scheduler.max_concurrent_tasks
        ));
        if d.scheduler.tasks.is_empty() {
            s.push_str("\n# 定时任务示例：\n");
            s.push_str("# [[scheduler.tasks]]\n");
            s.push_str("# name = \"morning_standup\"\n");
            s.push_str("# cron = \"0 0 9 * * 1-5\"  # 6 段式：秒 分 时 日 月 周（cron 0.13，5 段会解析失败）\n");
            s.push_str("# prompt = \"梳理昨天的工作，列出今天的待办\"\n");
            s.push_str("# target = \"\"  # 可选 \"channel:chat_id\"\n");
            s.push_str("# enabled = true\n\n");
        } else {
            for task in &d.scheduler.tasks {
                s.push_str(&format!("\n[[scheduler.tasks]]\n"));
                s.push_str(&format!("name = {:?}\n", task.name));
                s.push_str(&format!("cron = {:?}\n", task.cron));
                s.push_str(&format!("prompt = {:?}\n", task.prompt));
                if !task.target.is_empty() {
                    s.push_str(&format!("target = {:?}\n", task.target));
                }
                s.push_str(&format!("enabled = {}\n", task.enabled));
            }
            s.push('\n');
        }

        // ── WASM ──
        s.push_str("# ── WASM 插件配置 ──\n[wasm]\n");
        s.push_str(&format!("enabled = {}\n", d.wasm.enabled));
        s.push_str(&format!(
            "# 插件目录\nplugins_dir = {:?}\n",
            d.wasm.plugins_dir
        ));
        s.push_str("# 单个插件执行超时（毫秒）\n");
        s.push_str(&format!("timeout_ms = {}\n", d.wasm.timeout_ms));
        s.push_str("# 允许的最大内存（字节）\n");
        s.push_str(&format!("max_memory = {}\n\n", d.wasm.max_memory));

        // ── MCP ──
        s.push_str("# ── MCP 客户端配置 ──\n[mcp]\n");
        s.push_str(&format!("enabled = {}\n", d.mcp.enabled));
        s.push_str("# Sampling 能力（允许 MCP Server 通过 Agent 发起 LLM 请求，默认关闭）\n");
        s.push_str(&format!("sampling_enabled = {}\n", d.mcp.sampling_enabled));
        s.push_str("# Sampling 请求的 max_tokens 上限\n");
        s.push_str(&format!(
            "sampling_max_tokens = {}\n\n",
            d.mcp.sampling_max_tokens
        ));

        s.push_str("# MCP Server 示例配置（取消注释启用）：\n");
        s.push_str("# [mcp.servers.fs]\n");
        s.push_str("# command = \"npx\"\n");
        s.push_str("# args = [\"-y\", \"@anthropic/mcp-server-filesystem\", \"/path/to/dir\"]\n\n");

        // ── 搜索 ──
        s.push_str("# ── 搜索引擎配置 ──\n[search]\n");
        s.push_str("# Serper API Key 请在 .env 中设置 SERPER_API_KEY\n");
        s.push_str(&format!(
            "# 搜索超时（秒）\ntimeout_secs = {}\n",
            d.search.timeout_secs
        ));
        s.push_str(&format!(
            "# 搜索缓存大小（条数）\ncache_size = {}\n",
            d.search.cache_size
        ));
        s.push_str(&format!(
            "# 缓存 TTL（秒）\ncache_ttl_secs = {}\n",
            d.search.cache_ttl_secs
        ));
        s.push_str("# 搜索引擎优先级顺序（按列表依次尝试）；可选: serper, duckduckgo, bing, baidu, searxng\n");
        let engines: Vec<String> = d
            .search
            .engines
            .iter()
            .map(|e| format!("{:?}", e))
            .collect();
        s.push_str(&format!("engines = [{}]\n", engines.join(", ")));
        s.push_str("# 需要走代理的引擎名称列表（空 = 不单独代理）\n");
        if d.search.engine_proxy.is_empty() {
            s.push_str("# engine_proxy = []\n");
        } else {
            let proxied: Vec<String> = d
                .search
                .engine_proxy
                .iter()
                .map(|e| format!("{:?}", e))
                .collect();
            s.push_str(&format!("engine_proxy = [{}]\n", proxied.join(", ")));
        }
        s.push_str("# SearXNG 实例地址（自部署或公共实例；可选）\n");
        if let Some(ref url) = d.search.searxng_url {
            s.push_str(&format!("searxng_url = {:?}\n\n", url));
        } else {
            s.push_str("# searxng_url = \"http://localhost:8888\"\n\n");
        }

        // ── 知识库学习配置（遗忘曲线）──
        s.push_str("# ── 知识库学习配置（间隔复习 / 遗忘曲线，详见 docs/learn-spaced-review.md）──\n");
        s.push_str("[knowledge]\n");
        s.push_str("# 有效掌握度低于此值即触发复习（0-100，默认 60）；调大 → 更早复习\n");
        s.push_str(&format!(
            "review_floor = {}\n\n",
            d.knowledge.review_floor
        ));

        // ── LiteParse ──
        s.push_str("# ── LiteParse 文档解析配置 ──\n[liteparse]\n");
        s.push_str("# 是否启用文档解析工具（PDF/DOCX/XLSX/PPTX/图片）\n");
        s.push_str(&format!("enabled = {}\n", d.liteparse.enabled));
        s.push_str("# OCR 语言（Tesseract 格式: eng / chi_sim / chi_sim+eng）\n");
        s.push_str(&format!("ocr_language = {:?}\n", d.liteparse.ocr_language));
        s.push_str("# 默认输出格式: markdown / text / json\n");
        s.push_str(&format!(
            "default_format = {:?}\n",
            d.liteparse.default_format
        ));
        s.push_str("# 最大页数（防止超大文档消耗过多 token）\n");
        s.push_str(&format!("max_pages = {}\n", d.liteparse.max_pages));
        s.push_str("# 渲染 DPI（截图和 OCR 用）\n");
        s.push_str(&format!("dpi = {}\n", d.liteparse.dpi));
        s.push_str("# 是否启用 OCR（本构建不含 Tesseract，需配置下方 ocr_server_url）\n");
        s.push_str(&format!("ocr_enabled = {}\n", d.liteparse.ocr_enabled));
        s.push_str("# tessdata 目录路径（可选）\n");
        s.push_str("tessdata_path = \"\"\n");
        s.push_str("# 远程 OCR 服务 URL（可选）\n");
        s.push_str("ocr_server_url = \"\"\n\n");

        s
    }
}

/// 将 API Key 合并进 `.env` 文本
///
/// 已存在的同名键就地替换，其余行（注释、消息通道 token 等）原样保留；
/// 旧内容里没有的键追加到末尾。`existing` 为 `None` 表示新建文件，此时写入表头。
fn merge_env_content(existing: Option<&str>, updates: Vec<(String, String)>) -> String {
    let mut pending = updates;
    let mut out = String::new();

    match existing {
        Some(text) => {
            for line in text.lines() {
                // 只认 `KEY=...` 形式；以 `#` 开头的注释行不参与匹配
                if !line.trim_start().starts_with('#') {
                    if let Some((key, _)) = line.split_once('=') {
                        let key = key.trim();
                        if let Some(pos) = pending.iter().position(|(name, _)| name.as_str() == key)
                        {
                            let (name, value) = pending.remove(pos);
                            out.push_str(&format!("{name}={value}\n"));
                            continue;
                        }
                    }
                }
                out.push_str(line);
                out.push('\n');
            }
        }
        None => out.push_str("# RHermes Provider API Keys\n"),
    }

    for (name, value) in pending {
        out.push_str(&format!("{name}={value}\n"));
    }
    out
}

/// 将用户配置的值合并到带注释的模板中
///
/// 逐行扫描模板，对每个 `key = value` 或 `# key = ` 行，
/// 在 compact_toml 中查找对应 key，找到且值不同则取消注释并替换。
fn merge_template_with_config(template: &str, compact_toml: &str) -> String {
    // 解析紧凑 TOML 为层级 map
    let compact_value: toml::Value = match toml::from_str(compact_toml) {
        Ok(v) => v,
        Err(_) => return template.to_string(), // fallback
    };

    let mut result = String::new();
    let mut current_section: Vec<String> = Vec::new();
    let mut in_commented_section = false;

    for line in template.lines() {
        let trimmed = line.trim();
        let leading = &line[..line.len() - line.trim_start().len()];

        // 检测 commented section 行 (如 # [providers.zhipu])
        if trimmed.starts_with("# [") && trimmed.ends_with(']') {
            in_commented_section = true;
            result.push_str(line);
            result.push('\n');
            continue;
        }

        // 检测 active section 行
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let section_name = trimmed.trim_start_matches('[').trim_end_matches(']').trim();
            current_section = section_name
                .split('.')
                .map(|s| s.trim().to_string())
                .collect();
            in_commented_section = false;
            result.push_str(line);
            result.push('\n');
            continue;
        }

        // 在注释示例 section 内，保持原样
        if in_commented_section {
            result.push_str(line);
            result.push('\n');
            continue;
        }

        // 检测 key = value 或 # key = value 行
        let is_commented = trimmed.starts_with("# ");
        let content = if is_commented { &trimmed[2..] } else { trimmed };

        if let Some(eq_pos) = content.find('=') {
            let key = content[..eq_pos].trim();

            // 跳过非配置行
            if key.starts_with('[')
                || key.starts_with('#')
                || key.starts_with("//")
                || key.starts_with('─')
            {
                result.push_str(line);
                result.push('\n');
                continue;
            }

            // 在 compact_toml 中查找该 key
            let compact_val = find_value_in_toml(&compact_value, &current_section, key);

            if let Some(val_str) = compact_val {
                // 取消注释并替换值
                let new_line = format!("{}{} = {}", leading, key, val_str);
                result.push_str(&new_line);
                result.push('\n');
            } else {
                // 值相同或未找到，保持原样
                result.push_str(line);
                result.push('\n');
            }
        } else {
            result.push_str(line);
            result.push('\n');
        }
    }

    result
}

/// 在 TOML Value 中按 section 路径查找 key 的值，返回值的字符串表示
fn find_value_in_toml(value: &toml::Value, section: &[String], key: &str) -> Option<String> {
    let mut current = value;

    // 遍历 section 路径
    for seg in section {
        match current {
            toml::Value::Table(table) => {
                current = table.get(seg)?;
            }
            _ => return None,
        }
    }

    // 在最终 table 中查找 key
    match current {
        toml::Value::Table(table) => {
            let val = table.get(key)?;
            // 用 toml 格式输出值
            Some(
                toml::to_string(&toml::Value::Table({
                    let mut m = toml::map::Map::new();
                    m.insert(key.to_string(), val.clone());
                    m
                }))
                .ok()?
                .lines()
                .next()?
                .splitn(2, '=')
                .nth(1)?
                .trim()
                .to_string(),
            )
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 错误类型
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("IO 错误: {0}")]
    Io(std::io::Error),
    #[error("配置解析错误: {0}")]
    Parse(toml::de::Error),
    #[error("配置序列化错误: {0}")]
    Serialize(toml::ser::Error),
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_provider_weight_option_semantics() {
        // 未配置 weight（旧格式 toml）→ None（由 factory 按角色定缺省：
        // 主 10 / fallback 1——serde 缺省值曾把"未配置"变成 1，吞掉主 provider 的 10）
        let none: ProviderConfig = toml::from_str("").unwrap();
        assert_eq!(none.weight, None);
        // 显式配置 → Some；显式 0 → Some(0)（factory 侧回落默认，但"配了 0"可感知）
        let explicit: ProviderConfig = toml::from_str("weight = 3").unwrap();
        assert_eq!(explicit.weight, Some(3));
        let zero: ProviderConfig = toml::from_str("weight = 0").unwrap();
        assert_eq!(zero.weight, Some(0));
        // 序列化跳过 None（模板干净）；Some 正常写出
        assert!(!toml::to_string(&none).unwrap().contains("weight"));
        assert!(toml::to_string(&explicit).unwrap().contains("weight = 3"));
    }

    #[test]
    fn test_config_default() {
        let cfg = Config::default();
        assert!(cfg.api_key.is_empty());
        assert_eq!(cfg.api.model, "deepseek-v4-flash");
        assert_eq!(cfg.api.base_url, "https://api.deepseek.com");
        assert_eq!(cfg.request.timeout_secs, 60);
        assert_eq!(cfg.request.max_retries, 3);
        assert!(!cfg.is_configured());
    }

    #[test]
    fn test_config_load_not_found() {
        let cfg = Config::load("/nonexistent/path/config.toml").unwrap();
        assert!(cfg.api_key.is_empty()); // 返回默认
        assert_eq!(cfg.api.model, "deepseek-v4-flash");
    }

    #[test]
    fn test_config_save_and_load() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        let env_path = tmp.path().join(".env");

        let cfg = Config {
            api_key: "sk-test-key-12345".into(),
            api: ApiConfig {
                model: "deepseek-v4-pro".into(),
                ..Default::default()
            },
            providers: {
                let mut m = std::collections::HashMap::new();
                m.insert(
                    "deepseek".into(),
                    crate::core::ProviderConfig {
                        api_key: "sk-test-key-12345".into(),
                        ..Default::default()
                    },
                );
                m
            },
            ..Default::default()
        };

        // 保存 toml + .env
        cfg.save(&toml_path).unwrap();
        cfg.save_api_key(&toml_path).unwrap();

        assert!(toml_path.exists());
        assert!(env_path.exists());

        // 验证 .env 内容
        let env_content = fs::read_to_string(&env_path).unwrap();
        assert!(env_content.contains("sk-test-key-12345"));

        // 重新加载，验证 api_key 来自 .env
        let loaded = Config::load(&toml_path).unwrap();
        assert_eq!(loaded.api_key, "sk-test-key-12345");
        assert_eq!(loaded.api.model, "deepseek-v4-pro");
        assert!(loaded.is_configured());
    }

    #[test]
    fn test_save_api_key_merges_existing_env() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        let env_path = tmp.path().join(".env");

        // 用户手工维护的 .env：通道 token、搜索 key、注释、旧的 provider key
        fs::write(
            &env_path,
            "# 我自己的注释\nTELEGRAM_BOT_TOKEN=123:abc\nSEARCH_PROXY=http://127.0.0.1:7890\nDEEPSEEK_API_KEY=sk-old\n",
        )
        .unwrap();

        let cfg = Config {
            providers: {
                let mut m = std::collections::HashMap::new();
                m.insert(
                    "deepseek".into(),
                    crate::core::ProviderConfig {
                        api_key: "sk-new".into(),
                        ..Default::default()
                    },
                );
                m
            },
            ..Default::default()
        };
        cfg.save_api_key(&toml_path).unwrap();

        let env_content = fs::read_to_string(&env_path).unwrap();
        // 新值生效
        assert!(env_content.contains("DEEPSEEK_API_KEY=sk-new"));
        assert!(
            !env_content.contains("sk-old"),
            "旧值应被替换: {env_content}"
        );
        // 其余行原样保留
        assert!(env_content.contains("# 我自己的注释"));
        assert!(env_content.contains("TELEGRAM_BOT_TOKEN=123:abc"));
        assert!(env_content.contains("SEARCH_PROXY="));
        // 不产生重复键
        assert_eq!(env_content.matches("DEEPSEEK_API_KEY=").count(), 1);
    }

    #[test]
    fn test_save_api_key_appends_missing_key() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        let env_path = tmp.path().join(".env");
        fs::write(&env_path, "WECOM_BOT_SECRET=channel-placeholder").unwrap();

        let cfg = Config {
            providers: {
                let mut m = std::collections::HashMap::new();
                m.insert(
                    "siliconflow".into(),
                    crate::core::ProviderConfig {
                        api_key: "sf-new".into(),
                        ..Default::default()
                    },
                );
                m
            },
            ..Default::default()
        };
        cfg.save_api_key(&toml_path).unwrap();

        let env_content = fs::read_to_string(&env_path).unwrap();
        assert!(env_content.contains("WECOM_BOT_SECRET=channel-placeholder"));
        assert!(env_content.contains("SILICONFLOW_API_KEY=sf-new"));
    }

    #[test]
    fn test_config_toml_does_not_contain_api_key() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");

        let cfg = Config {
            api_key: "sk-secret-key".into(),
            ..Default::default()
        };

        cfg.save(&toml_path).unwrap();

        // toml 文件中不应该包含 api_key
        let content = fs::read_to_string(&toml_path).unwrap();
        assert!(!content.contains("api_key ="), "toml 不应包含 api_key 字段");
        assert!(!content.contains("sk-secret-key"), "toml 不应包含密钥原文");
    }

    #[test]
    fn test_env_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        let env_path = tmp.path().join(".env");

        // 创建一个 .env 文件
        fs::write(
            &env_path,
            "# RHermes config\nDEEPSEEK_API_KEY=sk-from-env\n",
        )
        .unwrap();

        // 创建空的 config.toml
        let cfg = Config::default();
        cfg.save(&toml_path).unwrap();

        let loaded = Config::load(&toml_path).unwrap();
        assert_eq!(loaded.api_key, "sk-from-env");
    }

    #[test]
    fn test_env_with_whitespace() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        let env_path = tmp.path().join(".env");

        fs::write(&env_path, "  DEEPSEEK_API_KEY = sk-trimmed-key  \n").unwrap();

        let cfg = Config::default();
        cfg.save(&toml_path).unwrap();

        let loaded = Config::load(&toml_path).unwrap();
        assert_eq!(loaded.api_key, "sk-trimmed-key");
    }

    #[test]
    fn test_no_env_file_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");

        let cfg = Config::default();
        cfg.save(&toml_path).unwrap();

        // 没有 .env 文件
        let loaded = Config::load(&toml_path).unwrap();
        assert!(loaded.api_key.is_empty());
    }

    #[test]
    fn test_config_roundtrip_no_api_key_in_toml() {
        let original = Config {
            api_key: "sk-test".into(),
            api: ApiConfig {
                model: "deepseek-v4-flash".into(),
                base_url: "https://custom.api.com".into(),
            },
            providers: {
                let mut p = std::collections::HashMap::new();
                p.insert(
                    "deepseek".into(),
                    ProviderConfig {
                        api_key: "sk-test".into(),
                        base_url: Some("https://custom.api.com".into()),
                        model: Some("deepseek-v4-flash".into()),
                        ..Default::default()
                    },
                );
                p
            },
            request: RequestConfig {
                timeout_secs: 120,
                max_retries: 5,
            },
            memory: MemoryConfig {
                max_memory_md_chars: 2200,
                max_user_md_chars: 1375,
                user_profile_enabled: false,
                distill_enabled: true,
            },
            debug: DebugConfig {
                enabled: false,
                buffer_size: 500,
            },
            display: DisplayConfig {
                tool_result_max_chars: 15000,
                read_pdf_max_chars: 30000,
            },
            ui: UiConfig {
                theme: "nord".into(),
            },
            pricing: PricingConfig::default(),
            agent: AgentConfig {
                max_rounds: 50,
                compression_ratio: 0.8,
                creation_nudge_interval: 15,
                memory_nudge_interval: 10,
                default_provider: String::new(),
                workspace: String::new(),
                command_allowed_prefixes: Vec::new(),
                command_require_confirm: true,
                persistent_shell: false,
                guardrails_enabled: true,
                guardrails_max_retries: 3,
                guardrails_storm_window_secs: 60,
                guardrails_storm_max_repeats: 3,
                bootstrap_tools: true,
            },
            provider_pool: ProviderPoolConfig::default(),
            channels: ChannelsConfig::default(),
            gateway: GatewayConfig::default(),
            scheduler: SchedulerConfig::default(),
            wasm: WasmPluginConfig::default(),
            mcp: McpConfig::default(),
            search: SearchConfig::default(),
            proxy: ProxyConfig::default(),
            liteparse: LiteParseSettings::default(),
            knowledge: KnowledgeConfig::default(),
            jev: JevConfig::default(),
            approval: ApprovalConfig::default(),
            hooks: HooksConfig::default(),
            // D23 §2.6：[context] 节（窗口/软 nudge/硬兜底阈值）
            context: ContextConfig {
                window_tokens: 64000,
                compress_ratio: 0.75,
                nudge_ratio: 0.5,
                hard_ratio: 0.85,
            },
        };

        let toml_str = toml::to_string_pretty(&original).unwrap();
        // 所有 api_key 字段都不应出现在 toml 中（因 #[serde(skip_serializing)]）
        assert!(
            !toml_str.contains("api_key ="),
            "api_key 不应出现在 toml 中"
        );

        let restored: Config = toml::from_str(&toml_str).unwrap();
        // api_key 没有被序列化，所以会是默认值
        assert!(restored.api_key.is_empty());
        // providers 中的 api_key 同样不会被序列化
        assert!(
            restored
                .providers
                .get("deepseek")
                .map(|p| p.api_key.as_str())
                .unwrap_or("")
                .is_empty()
        );
        assert_eq!(restored.api.model, "deepseek-v4-flash");
        assert_eq!(restored.api.base_url, "https://custom.api.com");
        // D23 §2.6：[context] 四键 roundtrip（窗口/压缩/软 nudge/硬兜底）
        assert_eq!(restored.context.window_tokens, 64000);
        assert!((restored.context.compress_ratio - 0.75).abs() < 1e-9);
        assert!((restored.context.nudge_ratio - 0.5).abs() < 1e-9);
        assert!((restored.context.hard_ratio - 0.85).abs() < 1e-9);
    }

    #[test]
    fn test_generate_annotated_template_contains_all_sections() {
        let template = Config::generate_annotated_template();
        // 22 个顶层配置段的代表性头部（含子表头部）
        let sections = [
            "[api]",
            "[providers.deepseek]",
            "[request]",
            "[jev]",
            "[memory]",
            "[debug]",
            "[display]",
            "[ui]",
            "[agent]",
            "[approval]",
            "[hooks]",
            "[context]",
            "[provider_pool]",
            "[channels.wecom]",
            "[channels.wechat]",
            "[channels.telegram]",
            "[channels.qq]",
            "[proxy]",
            "[proxy.rules]",
            "[gateway]",
            "[mcp]",
            "[search]",
            "[liteparse]",
            "[scheduler]",
            "[wasm]",
            "[pricing.models.deepseek-v4-flash]",
        ];
        for section in &sections {
            assert!(template.contains(section), "模板应包含 section: {section}");
        }
    }

    /// D23 §2.6：[context] 节缺省时走 serde 默认（128000/0.8/0.6/0.9），
    /// 模板生成包含注释化的 [context] 全键
    #[test]
    fn test_context_config_defaults_when_section_missing() {
        // 只给 [api]，[context] 整节缺失 → 全部默认值
        let toml_str = "[api]\nmodel = \"deepseek-v4-flash\"\n";
        let cfg: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.context.window_tokens, 128000);
        assert!((cfg.context.compress_ratio - 0.8).abs() < 1e-9);
        assert!((cfg.context.nudge_ratio - 0.6).abs() < 1e-9);
        assert!((cfg.context.hard_ratio - 0.9).abs() < 1e-9);

        // 注释模板应带默认值与 D23 出处注释
        let template = Config::generate_annotated_template();
        assert!(template.contains("[context]"));
        assert!(template.contains("window_tokens = 128000"));
        assert!(template.contains("nudge_ratio = 0.6"));
        assert!(template.contains("hard_ratio = 0.9"));
        assert!(template.contains("D23"));
    }

    #[test]
    fn ui_section_defaults_and_roundtrips() {
        // 缺 [ui] 整节 → serde 默认 "default"
        let cfg: Config = toml::from_str("[api]\nmodel = \"m\"\n").unwrap();
        assert_eq!(cfg.ui.theme, "default");

        // 显式配置可读回
        let cfg: Config =
            toml::from_str("[api]\nmodel = \"m\"\n\n[ui]\ntheme = \"nord\"\n").unwrap();
        assert_eq!(cfg.ui.theme, "nord");
    }

    #[test]
    fn template_contains_ui_section() {
        let template = Config::generate_annotated_template();
        assert!(template.contains("[ui]"));
        assert!(template.contains("theme = \"default\""));
    }

    /// 3.3：按模型配置单价可解析、可往返；未配置模型返回 None
    #[test]
    fn pricing_section_parses_and_roundtrips() {
        let cfg: Config = toml::from_str(
            "[api]\nmodel = \"glm-4.7\"\n\n\
             [pricing.models.\"glm-4.7\"]\ninput = 2.0\ncache_hit = 0.2\noutput = 8.0\n",
        )
        .unwrap();
        let p = cfg.pricing.price_for("glm-4.7").expect("应解析出模型单价");
        assert_eq!(
            p,
            ModelPrice {
                input: 2.0,
                cache_hit: 0.2,
                output: 8.0,
            }
        );
        assert!(cfg.pricing.price_for("other").is_none());

        let toml_str = toml::to_string_pretty(&cfg).unwrap();
        let restored: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(restored.pricing.price_for("glm-4.7"), Some(p));
    }

    #[test]
    fn template_contains_pricing_section() {
        let template = Config::generate_annotated_template();
        assert!(template.contains("[pricing.models.deepseek-v4-flash]"));
        assert!(template.contains("cache_hit = 0.108"));
        // 整份模板必须能被解析（config init 直接写盘）
        let cfg: Config = toml::from_str(&template).unwrap();
        assert_eq!(
            cfg.pricing.price_for("deepseek-v4-flash"),
            Some(ModelPrice::default())
        );
    }

    /// L-10：模板补齐代码里已有的字段（guardrails / knowledge.review_floor / search 引擎）
    #[test]
    fn test_template_contains_guardrails_knowledge_and_search_fields() {
        let template = Config::generate_annotated_template();
        for needle in [
            "guardrails_enabled = ",
            "guardrails_max_retries = ",
            "guardrails_storm_window_secs = ",
            "guardrails_storm_max_repeats = ",
            "docs/guardrails.md",
            "[knowledge]",
            "review_floor = 60",
            "engines = [",
            "engine_proxy",
            "searxng_url",
        ] {
            assert!(template.contains(needle), "模板缺少字段: {needle}");
        }
        let parsed: Config = toml::from_str(&template).expect("模板必须可解析");
        let d = Config::default();
        assert_eq!(parsed.agent.guardrails_enabled, d.agent.guardrails_enabled);
        assert_eq!(parsed.agent.guardrails_max_retries, d.agent.guardrails_max_retries);
        assert_eq!(
            parsed.agent.guardrails_storm_window_secs,
            d.agent.guardrails_storm_window_secs
        );
        assert_eq!(
            parsed.agent.guardrails_storm_max_repeats,
            d.agent.guardrails_storm_max_repeats
        );
        assert_eq!(parsed.knowledge.review_floor, d.knowledge.review_floor);
        assert_eq!(parsed.search.engines, d.search.engines);
        assert_eq!(parsed.search.engine_proxy, d.search.engine_proxy);
        assert_eq!(parsed.search.searxng_url, d.search.searxng_url);
    }

    /// L-10：仓库里的 `config.example.toml` 必须与 `config init` 生成的模板同源
    /// （改了模板忘记重新生成示例时，这个测试会红）
    #[test]
    fn test_config_example_matches_generated_template() {
        let template = Config::generate_annotated_template();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
        let on_disk = fs::read_to_string(&path).expect("config.example.toml 应存在");
        // 统一换行后逐字比较（Windows checkout 可能带 CRLF）
        let norm = |s: &str| s.replace("\r\n", "\n");
        assert_eq!(
            norm(&on_disk),
            norm(&template),
            "config.example.toml 与 Config::generate_annotated_template() 不一致——请用 `rhermes config init` 重新生成"
        );
    }

    /// D23 迁移：旧 [agent].compression_ratio → [context].compress_ratio
    /// （load() 内生效；此处直接测迁移函数三分支）
    #[test]
    fn test_legacy_compression_ratio_migration() {
        // ① 旧键显式、新键默认 → 旧值迁移
        let mut cfg = Config::default();
        cfg.agent.compression_ratio = 0.65;
        migrate_legacy_compression_ratio(&mut cfg);
        assert!((cfg.context.compress_ratio - 0.65).abs() < 1e-9);

        // ② 新旧都显式 → 新键优先，旧值忽略
        let mut cfg = Config::default();
        cfg.agent.compression_ratio = 0.65;
        cfg.context.compress_ratio = 0.7;
        migrate_legacy_compression_ratio(&mut cfg);
        assert!((cfg.context.compress_ratio - 0.7).abs() < 1e-9);

        // ③ 旧键默认 → 无动作
        let mut cfg = Config::default();
        migrate_legacy_compression_ratio(&mut cfg);
        assert!((cfg.context.compress_ratio - 0.8).abs() < 1e-9);
    }

    #[test]
    fn test_generate_annotated_template_has_comments() {
        let template = Config::generate_annotated_template();
        let comment_count = template
            .lines()
            .filter(|l| l.trim().starts_with('#'))
            .count();
        assert!(
            comment_count >= 30,
            "模板应有至少 30 个注释行，实际有 {comment_count}"
        );
    }

    // QQ 通道节：字段与 QqConfig 结构体一一对应
    #[test]
    fn test_generate_annotated_template_contains_qq_section() {
        let template = Config::generate_annotated_template();
        assert!(template.contains("[channels.qq]"));
        assert!(template.contains("allow_private_chat ="));
        // 敏感凭证只提示 .env，不出现在模板中
        assert!(template.contains("QQ_BOT_APP_ID"));
        // 可选字段以注释形式展示
        assert!(template.contains("# allowed_groups = []"));
        assert!(template.contains("# sandbox = false"));
    }

    #[test]
    fn test_save_annotated_preserves_values() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");

        let cfg = Config {
            request: RequestConfig {
                timeout_secs: 120,
                max_retries: 5,
                ..Default::default()
            },
            ..Default::default()
        };

        cfg.save_annotated(&toml_path).unwrap();

        // 验证保存后的文件包含注释
        let content = std::fs::read_to_string(&toml_path).unwrap();
        assert!(content.contains("timeout_secs = 120"));
        assert!(content.contains("#"));
        assert!(content.contains("[request]"));

        // 重新加载，验证值不变
        let loaded = Config::load(&toml_path).unwrap();
        assert_eq!(loaded.request.timeout_secs, 120);
        assert_eq!(loaded.request.max_retries, 5);
    }

    // ---- 审批分级配置（Approval Gate）----

    #[test]
    fn test_approval_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.approval.mode, ApprovalMode::Legacy);
        assert!(cfg.approval.origins.is_empty());
        assert!(cfg.approval.allow_tools.is_empty());
        assert_eq!(cfg.approval.timeout_secs, 120);
        // mode_for：未配置来源回落全局 mode
        assert_eq!(cfg.approval.mode_for("tui"), ApprovalMode::Legacy);
    }

    #[test]
    fn test_approval_section_parsed() {
        let toml_str = r#"
[approval]
mode = "ask"
allow_tools = ["run_command"]
timeout_secs = 30

[approval.origins]
tui = "ask"
telegram = "deny"
"#;
        let cfg: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.approval.mode, ApprovalMode::Ask);
        assert_eq!(cfg.approval.allow_tools, vec!["run_command".to_string()]);
        assert_eq!(cfg.approval.timeout_secs, 30);
        assert_eq!(cfg.approval.mode_for("tui"), ApprovalMode::Ask);
        assert_eq!(cfg.approval.mode_for("telegram"), ApprovalMode::Deny);
        // 未列出来源回落全局 mode
        assert_eq!(cfg.approval.mode_for("qq"), ApprovalMode::Ask);
    }

    #[test]
    fn test_approval_section_missing_uses_defaults() {
        // 整节缺失 → 默认 legacy / 120s
        let cfg: Config = toml::from_str("[api]\nmodel = \"deepseek-v4-flash\"\n").unwrap();
        assert_eq!(cfg.approval.mode, ApprovalMode::Legacy);
        assert_eq!(cfg.approval.timeout_secs, 120);
        assert_eq!(cfg.approval.mode_for("tui"), ApprovalMode::Legacy);
    }

    #[test]
    fn test_approval_template_roundtrip() {
        let template = Config::generate_annotated_template();

        // 模板包含 [approval] 节 + 默认值（legacy）
        assert!(template.contains("[approval]"));
        assert!(template.contains("mode = \"legacy\""));
        assert!(template.contains("timeout_secs = 120"));

        // 模板可被解析回 Config 且 approval 为默认值
        let parsed: Config = toml::from_str(&template).unwrap();
        assert_eq!(parsed.approval.mode, ApprovalMode::Legacy);
        assert_eq!(parsed.approval.timeout_secs, 120);
    }

    // ---- 记忆配置（M9：蒸馏开关）----

    #[test]
    fn test_memory_distill_enabled_default_and_parse() {
        // 默认开启（保持既有行为）
        assert!(Config::default().memory.distill_enabled);
        // 可以关掉（对每轮额外 LLM 调用敏感的场景）
        let parsed: Config =
            toml::from_str("[memory]\ndistill_enabled = false\n").unwrap();
        assert!(!parsed.memory.distill_enabled);
        // 缺省字段（老配置）解析后仍为 true
        let parsed: Config = toml::from_str("[memory]\nmax_memory_md_chars = 2200\n").unwrap();
        assert!(parsed.memory.distill_enabled);

        // 模板里带这一项且可解析回默认值
        let template = Config::generate_annotated_template();
        assert!(template.contains("distill_enabled = true"));
        let parsed: Config = toml::from_str(&template).unwrap();
        assert!(parsed.memory.distill_enabled);
    }

    // ---- 生命周期钩子配置（Hooks）----

    #[test]
    fn test_hooks_config_defaults_and_parse() {
        let cfg = Config::default();
        assert!(cfg.hooks.pre_tool_use.is_empty());
        assert!(cfg.hooks.post_tool_use.is_empty());
        assert_eq!(cfg.hooks.timeout_secs, 10);

        let toml_str = "[hooks]\npre_tool_use = \"echo hi\"\n";
        let cfg: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.hooks.pre_tool_use, "echo hi");
        assert!(cfg.hooks.post_tool_use.is_empty());
        assert_eq!(cfg.hooks.timeout_secs, 10);

        let template = Config::generate_annotated_template();
        assert!(template.contains("[hooks]"));
    }
}

/// LiteParse 文档解析配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiteParseSettings {
    /// 是否启用文档解析工具（默认 true）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// OCR 语言（Tesseract 格式，如 "eng" / "chi_sim" / "chi_sim+eng"）
    #[serde(default = "default_liteparse_ocr_language")]
    pub ocr_language: String,
    /// 默认输出格式: markdown / text / json
    #[serde(default = "default_liteparse_format")]
    pub default_format: String,
    /// 最大页数（防止超大文档消耗过多 token）
    #[serde(default = "default_liteparse_max_pages")]
    pub max_pages: usize,
    /// 渲染 DPI（截图和 OCR）
    #[serde(default = "default_liteparse_dpi")]
    pub dpi: f32,
    /// 是否启用 OCR（本构建不含 Tesseract，需配置 `ocr_server_url`）
    #[serde(default)]
    pub ocr_enabled: bool,
    /// tessdata 目录路径（可选，默认从环境变量读取）
    #[serde(default)]
    pub tessdata_path: Option<String>,
    /// 远程 OCR 服务 URL（本构建的 OCR 唯一引擎）
    #[serde(default)]
    pub ocr_server_url: Option<String>,
}

fn default_liteparse_ocr_language() -> String {
    "eng".into()
}
fn default_liteparse_format() -> String {
    "markdown".into()
}
fn default_liteparse_max_pages() -> usize {
    50
}
fn default_liteparse_dpi() -> f32 {
    150.0
}

impl Default for LiteParseSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            ocr_language: default_liteparse_ocr_language(),
            default_format: default_liteparse_format(),
            max_pages: default_liteparse_max_pages(),
            dpi: default_liteparse_dpi(),
            ocr_enabled: false,
            tessdata_path: None,
            ocr_server_url: None,
        }
    }
}

/// 知识库学习配置（遗忘曲线参数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeConfig {
    /// 有效掌握度低于此值即触发复习（0-100，默认 60）。
    /// 与 `mastery * 2^(-Δt/S)` 比较：effective < review_floor → 到期。
    /// 调大 → 更早复习（要求更高保持率）；调小 → 容忍更多衰减。
    #[serde(default = "default_review_floor")]
    pub review_floor: i64,
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            review_floor: default_review_floor(),
        }
    }
}

fn default_review_floor() -> i64 {
    60
}
