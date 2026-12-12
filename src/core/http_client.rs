//! HTTP 客户端工厂
//!
//! 根据代理配置统一创建 reqwest::Client，
//! 支持三模式（all/off/auto）+ no_proxy 域名排除。

use std::time::Duration;

use crate::core::config::ProxyConfig;

/// 根据代理配置创建 reqwest::Client
///
/// - `proxy_config`：全局代理配置
/// - `feature`：功能名（如 "llm", "web_search", "wechat"）
/// - `timeout`：请求超时
pub fn create_proxied_client(
    proxy_config: &ProxyConfig,
    feature: &str,
    timeout: Duration,
) -> reqwest::Client {
    build_client(proxy_config, feature, timeout, true)
}

/// web_fetch 专用客户端：关闭自动重定向
///
/// 重定向由调用方逐跳检查（每一跳都重新做 SSRF 校验），
/// 避免 302 到内网地址绕过入口处的检查。
pub fn create_fetch_client(
    proxy_config: &ProxyConfig,
    feature: &str,
    timeout: Duration,
) -> reqwest::Client {
    build_client(proxy_config, feature, timeout, false)
}

fn build_client(
    proxy_config: &ProxyConfig,
    feature: &str,
    timeout: Duration,
    follow_redirects: bool,
) -> reqwest::Client {
    let need_proxy = proxy_config.need_proxy(feature);

    // connect_timeout 限定建连阶段（含代理握手），避免代理半死不活时
    // 一个请求长时间挂起；总超时仍由 timeout 兜底。
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10));

    if need_proxy {
        if let Some(ref url) = proxy_config.url {
            match reqwest::Proxy::all(url) {
                Ok(mut proxy) => {
                    // 注入 no_proxy 排除列表
                    if !proxy_config.no_proxy.is_empty() {
                        let no_proxy_str = proxy_config.no_proxy.join(",");
                        let no_proxy = reqwest::NoProxy::from_string(&no_proxy_str);
                        proxy = proxy.no_proxy(no_proxy);
                    }
                    tracing::info!(feature, proxy = url, "启用代理");
                    builder = builder.proxy(proxy);
                }
                Err(e) => {
                    tracing::warn!(feature, proxy = url, error = %e, "代理地址无效");
                }
            }
        }
    }

    if !follow_redirects {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }

    builder.build().expect("创建 HTTP 客户端失败")
}

/// 创建显式直连客户端（忽略配置代理与环境变量代理）
///
/// 供 `web_fetch` 在代理不可用时回退使用：代理配置存在但请求失败时，
/// 直连一次可避免“代理进程挂了 → 所有网页都打不开”。
pub fn create_direct_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .expect("创建直连 HTTP 客户端失败")
}

/// web_fetch 回退直连专用客户端：同样关闭自动重定向
pub fn create_fetch_direct_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("创建直连 HTTP 客户端失败")
}
