//! ProviderFactory — 根据配置和模型名自动创建 Transport
//!
//! 参考 blockcell 的 factory.rs 设计。

use std::sync::Arc;

use crate::core::Config;
use crate::core::ProviderConfig;
use crate::provider::{DeepSeekTransport, ProviderPool, Transport};

/// 默认的 API base URL 映射
pub fn default_provider_base_url(provider_name: &str) -> &'static str {
    match provider_name {
        "omniroute" => "http://10.126.126.220:20128/v1",
        "openai" | "openrouter" => "https://api.openai.com/v1",
        "deepseek" => "https://api.deepseek.com",
        "siliconflow" => "https://api.siliconflow.cn/v1",
        "zhipu" => "https://open.bigmodel.cn/api/paas/v4",
        "moonshot" | "kimi" => "https://api.moonshot.cn/v1",
        "ollama" => "http://localhost:11434/v1",
        "groq" => "https://api.groq.com/openai/v1",
        "newapi" => "http://localhost:3000/v1",
        "lmstudio" => "http://localhost:1234/v1",
        _ => "https://api.openai.com/v1",
    }
}

/// 从 model 字符串前缀推断 provider 名称
pub fn infer_provider_from_model(model: &str) -> Option<&'static str> {
    if model.starts_with("gpt-") || model.starts_with("o1") || model.starts_with("o3") {
        Some("openai")
    } else if model.starts_with("deepseek") {
        Some("deepseek")
    } else if model.starts_with("glm-") || model.starts_with("glm") || model.starts_with("zhipu") {
        Some("zhipu")
    } else if model.starts_with("qwen") || model.starts_with("qwen-") {
        Some("qwen")
    } else if model.starts_with("moonshot") || model.starts_with("kimi") {
        Some("kimi")
    } else if model.starts_with("gemini-") {
        Some("gemini")
    } else if model.starts_with("claude-") {
        Some("anthropic")
    } else if model.starts_with("llama")
        || model.starts_with("mistral")
        || model.starts_with("qwen2")
        || model.starts_with("qwen3")
    {
        Some("ollama")
    } else {
        None
    }
}

/// 查找 fallback provider（第一个有 API Key 的）
fn fallback_provider_name(config: &Config) -> Option<String> {
    let priority = [
        "deepseek",
        "openai",
        "siliconflow",
        "zhipu",
        "moonshot",
        "kimi",
        "newapi",
        "ollama",
        "lmstudio",
    ];
    for name in &priority {
        if let Some(p) = config.providers.get(*name) {
            if !p.api_key.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    // 本地服务不需要 api_key
    for local in &["ollama", "lmstudio"] {
        if config.providers.contains_key(*local) {
            return Some((*local).into());
        }
    }
    None
}

/// 从配置创建 Transport
///
/// 优先级：
/// 1. 显式 provider_name（来自 agent.default_provider 或显式指定）
/// 2. model 前缀推断
/// 3. config 中第一个有效 API Key 的 provider（fallback）
pub fn create_transport(
    config: &Config,
    model: &str,
    explicit_provider: Option<&str>,
    circuit_breaker_threshold: u32,
    circuit_breaker_cooldown_secs: u64,
) -> Result<Arc<dyn Transport>, String> {
    // 确定使用的 provider 名称
    let provider_name = if let Some(ep) = explicit_provider {
        if !ep.is_empty() {
            ep.to_string()
        } else {
            // 空字符串也尝试推断
            infer_provider_from_model(model)
                .map(|s| s.to_string())
                .or_else(|| fallback_provider_name(config))
                .unwrap_or_else(|| "deepseek".into())
        }
    } else {
        // 先尝试 model 前缀
        infer_provider_from_model(model)
            .map(|s| s.to_string())
            // 再尝试 config.agent.default_provider
            .or_else(|| {
                let dp = config.agent.default_provider.clone();
                if dp.is_empty() { None } else { Some(dp) }
            })
            // 最后 fallback
            .or_else(|| fallback_provider_name(config))
            .unwrap_or_else(|| "deepseek".into())
    };

    // 获取 provider 配置
    let provider_cfg = config.providers.get(&provider_name);

    // 构建 Transport
    let transport = match provider_name.as_str() {
        "ollama" | "lmstudio" => {
            // 本地模型服务（ollama / lmstudio），不需要 API Key
            let base_url = provider_cfg
                .and_then(|p| p.base_url.clone())
                .unwrap_or_else(|| default_provider_base_url(&provider_name).into());
            let api_key = provider_cfg.map(|p| p.api_key.clone()).unwrap_or_default();
            let model = provider_cfg
                .and_then(|p| p.model.clone())
                .unwrap_or_else(|| model.to_string());

            // 构建一个临时的 Config 用于 DeepSeekTransport
            let mut transport_config = config.clone();
            transport_config.api.base_url = base_url;
            transport_config.api.model = model;
            transport_config.api_key = api_key;
            Arc::new(DeepSeekTransport::new(&transport_config))
        }
        _ => {
            // OpenAI 兼容（deepseek, openai, siliconflow, zhipu 等）
            let base_url = provider_cfg
                .and_then(|p| p.base_url.clone())
                .unwrap_or_else(|| default_provider_base_url(&provider_name).into());
            let api_key = provider_cfg
                .map(|p| p.api_key.clone())
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| config.api_key.clone());
            let model = provider_cfg
                .and_then(|p| p.model.clone())
                .unwrap_or_else(|| model.to_string());

            let mut transport_config = config.clone();
            transport_config.api.base_url = base_url;
            transport_config.api.model = model;
            transport_config.api_key = api_key;
            tracing::info!(
                "[主 Transport] provider={}, base_url={}, model={}, api_key={}",
                provider_name,
                transport_config.api.base_url,
                transport_config.api.model,
                if transport_config.api_key.len() > 8 {
                    format!(
                        "{}...{}",
                        &transport_config.api_key[..4],
                        &transport_config.api_key[transport_config.api_key.len() - 4..]
                    )
                } else {
                    "(empty)".to_string()
                }
            );
            Arc::new(DeepSeekTransport::new(&transport_config))
        }
    };

    // P2a: 多 Provider 构建 — 收集所有已配置的 provider
    // 主 provider 权重：None（未配置）/0 回落 10（主备语义：主承接全部流量，
    // fallback 仅在主失败时顶上）；显式配置则以配置为准
    let main_weight = resolve_main_weight(provider_cfg.as_deref());
    let mut transports: Vec<(String, Arc<dyn Transport>, u32)> =
        vec![(provider_name.clone(), transport, main_weight)];

    // 遍历 config.providers，为主 provider 之外的其他 provider 创建 transport
    for (name, pcfg) in &config.providers {
        if name == &provider_name {
            continue; // 主 provider 已创建
        }
        // 跳过没有显式配置 base_url 的 provider（通常是 Default 预填的占位）
        if pcfg.base_url.is_none() {
            tracing::debug!("跳过 provider {} (无显式 base_url)", name);
            continue;
        }
        let base_url = pcfg
            .base_url
            .clone()
            .unwrap_or_else(|| default_provider_base_url(name).into());
        let p_model = pcfg.model.clone().unwrap_or_else(|| model.to_string());
        let p_key = if pcfg.api_key.is_empty() {
            config.api_key.clone()
        } else {
            pcfg.api_key.clone()
        };
        let mut tc = config.clone();
        tc.api.base_url = base_url;
        tc.api.model = p_model;
        tc.api_key = p_key;
        let t = Arc::new(DeepSeekTransport::new(&tc));
        // fallback 权重：None（未配置）缺省 1；配 0 回落 1——想禁用 fallback
        // 应不配 base_url，而非配 0 静默失效
        let weight = resolve_fallback_weight(pcfg.weight);
        tracing::info!("添加 fallback provider: {} (model={}, weight={})", name, tc.api.model, weight);
        transports.push((name.clone(), t, weight));
    }

    let pool = if transports.len() == 1 {
        ProviderPool::single(
            &transports[0].0,
            transports[0].1.clone(),
            circuit_breaker_threshold,
            circuit_breaker_cooldown_secs,
        )
    } else {
        tracing::info!("ProviderPool 包含 {} 个 provider", transports.len());
        ProviderPool::with_providers(
            transports,
            circuit_breaker_threshold,
            circuit_breaker_cooldown_secs,
        )
    };
    Ok(Arc::new(pool))
}

/// 主 provider 权重解析：None（未配置）或 0 回落 10，显式正值以配置为准。
/// 提取为纯函数便于单测（曾因 serde 缺省值吞掉 None 导致主备退化为 1:1:1 轮转）。
fn resolve_main_weight(cfg: Option<&ProviderConfig>) -> u32 {
    cfg.and_then(|c| c.weight).filter(|w| *w > 0).unwrap_or(10)
}

/// fallback provider 权重解析：None（未配置）或 0 回落 1
fn resolve_fallback_weight(w: Option<u32>) -> u32 {
    w.filter(|w| *w > 0).unwrap_or(1)
}

/// 创建主对话用的 Transport（根据 config 自动选择）
pub fn create_main_transport(
    config: &Config,
    circuit_breaker_threshold: u32,
    circuit_breaker_cooldown_secs: u64,
) -> Result<Arc<dyn Transport>, String> {
    let model = &config.api.model;
    let explicit = if config.agent.default_provider.is_empty() {
        None
    } else {
        Some(config.agent.default_provider.as_str())
    };
    create_transport(
        config,
        model,
        explicit,
        circuit_breaker_threshold,
        circuit_breaker_cooldown_secs,
    )
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 主 provider 权重：未配置（None）/配 0 → 缺省 10；显式正值以配置为准
    #[test]
    fn test_resolve_main_weight() {
        // 无 provider 配置（主 provider 走 [api] 段）
        assert_eq!(resolve_main_weight(None), 10);
        // 有配置但未配 weight（旧格式 toml）
        let unconfigured = ProviderConfig::default();
        assert_eq!(resolve_main_weight(Some(&unconfigured)), 10);
        // 显式 0（防误伤回落）
        let zero = ProviderConfig {
            weight: Some(0),
            ..Default::default()
        };
        assert_eq!(resolve_main_weight(Some(&zero)), 10);
        // 显式正值
        let five = ProviderConfig {
            weight: Some(5),
            ..Default::default()
        };
        assert_eq!(resolve_main_weight(Some(&five)), 5);
    }

    /// fallback 权重：未配置/配 0 → 缺省 1
    #[test]
    fn test_resolve_fallback_weight() {
        assert_eq!(resolve_fallback_weight(None), 1);
        assert_eq!(resolve_fallback_weight(Some(0)), 1);
        assert_eq!(resolve_fallback_weight(Some(7)), 7);
    }
}
