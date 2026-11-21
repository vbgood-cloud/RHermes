//! Provider Pool —— 熔断器 + 加权轮询
//!
//! 管理多个 Transport 实例，自动跳过故障 Provider，
//! 支持加权轮询调度和熔断恢复。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tokio::sync::mpsc::UnboundedSender;

use crate::api::{ApiError, ApiEvent, ChatRequest, ChatResponse};
use crate::provider::Transport;

// ---------------------------------------------------------------------------
// 熔断器
// ---------------------------------------------------------------------------

/// 熔断器状态
#[derive(Debug, Clone, Copy, PartialEq)]
enum BreakerState {
    /// 正常（请求直达）
    Closed,
    /// 半开（试探恢复）
    HalfOpen,
    /// 断开（快速失败）
    Open,
}

impl BreakerState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::HalfOpen,
            2 => Self::Open,
            _ => Self::Closed,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Closed => 0,
            Self::HalfOpen => 1,
            Self::Open => 2,
        }
    }
}

/// 熔断器 — 连续失败 N 次后断开，等待冷却后半开试探
pub(crate) struct CircuitBreaker {
    state: AtomicU8,
    failure_count: AtomicU32,
    last_failure_epoch: AtomicU64,
    threshold: u32,
    cooldown_secs: u64,
}

impl CircuitBreaker {
    pub fn new(threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            state: AtomicU8::new(BreakerState::Closed.to_u8()),
            failure_count: AtomicU32::new(0),
            last_failure_epoch: AtomicU64::new(0),
            threshold,
            cooldown_secs,
        }
    }

    /// 检查请求是否允许通过
    pub fn allow_request(&self) -> bool {
        match BreakerState::from_u8(self.state.load(Ordering::Acquire)) {
            BreakerState::Closed => true,
            BreakerState::HalfOpen => true, // 半开时允许试探
            BreakerState::Open => {
                let last_fail = self.last_failure_epoch.load(Ordering::Acquire);
                let now = now_epoch_secs();
                if now.saturating_sub(last_fail) >= self.cooldown_secs {
                    // 冷却时间到，半开试探
                    self.state
                        .compare_exchange(
                            BreakerState::Open.to_u8(),
                            BreakerState::HalfOpen.to_u8(),
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                } else {
                    false
                }
            }
        }
    }

    /// 记录成功
    pub fn record_success(&self) {
        self.state
            .store(BreakerState::Closed.to_u8(), Ordering::Release);
        self.failure_count.store(0, Ordering::Release);
    }

    /// 记录失败，返回是否已断开
    pub fn record_failure(&self) -> bool {
        let count = self.failure_count.fetch_add(1, Ordering::AcqRel) + 1;
        self.last_failure_epoch
            .store(now_epoch_secs(), Ordering::Release);
        if count >= self.threshold {
            self.state
                .store(BreakerState::Open.to_u8(), Ordering::Release);
            true
        } else {
            false
        }
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// Provider 条目
// ---------------------------------------------------------------------------

struct ProviderEntry {
    transport: Arc<dyn Transport>,
    breaker: CircuitBreaker,
    weight: u32,
}

impl ProviderEntry {
    fn is_healthy(&self) -> bool {
        self.breaker.allow_request()
    }
}

// ---------------------------------------------------------------------------
// ProviderPool
// ---------------------------------------------------------------------------

/// Provider Pool — 熔断 + 加权轮询
///
/// 持有多个 Transport 实例，请求时选择健康的 Provider。
/// 连续失败 N 次后自动熔断，冷却后试探恢复。
pub struct ProviderPool {
    providers: Vec<ProviderEntry>,
    /// 平滑加权轮询的当前权重（下标与 providers 一一对应，nginx smooth WRR 状态）
    current_weights: Mutex<Vec<i64>>,
}

impl ProviderPool {
    /// 从单个 Transport 创建 Pool（最常用）
    pub fn single(transport: Arc<dyn Transport>, threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            providers: vec![ProviderEntry {
                transport,
                breaker: CircuitBreaker::new(threshold, cooldown_secs),
                weight: 1,
            }],
            current_weights: Mutex::new(vec![0]),
        }
    }

    /// 添加多个 Transport（用于多 Provider 场景）
    pub fn with_providers(
        transports: Vec<(Arc<dyn Transport>, u32)>,
        threshold: u32,
        cooldown_secs: u64,
    ) -> Self {
        let providers: Vec<ProviderEntry> = transports
            .into_iter()
            .map(|(t, w)| ProviderEntry {
                transport: t,
                breaker: CircuitBreaker::new(threshold, cooldown_secs),
                weight: w,
            })
            .collect();
        let n = providers.len();
        Self {
            providers,
            current_weights: Mutex::new(vec![0; n]),
        }
    }

    /// 重试次数（来自配置）
    pub fn max_retries(&self) -> u32 {
        3 // 可配置化
    }

    // ---- 私有辅助 ----

    /// 选择下一个健康的 Provider（健康节点间平滑加权轮询 + 熔断降级）
    ///
    /// nginx smooth weighted round-robin：每轮对全部候选执行
    /// `current_weight += weight`，选 current_weight 最大者，选中者
    /// `current_weight -= total_weight`。流量严格按 weight 比例分配，且
    /// 高权重节点均匀散布（无突发）；weight=0 的节点不参与。
    /// 全部节点熔断（或全部 weight=0）时返回 None，上层降级行为不变。
    fn next_healthy(&self) -> Option<&ProviderEntry> {
        let len = self.providers.len();
        if len == 0 {
            return None;
        }

        // 候选 = 健康（Closed / 冷却后半开试探）且 weight > 0 的节点
        let candidates: Vec<usize> = (0..len)
            .filter(|&i| self.providers[i].weight > 0 && self.providers[i].is_healthy())
            .collect();
        if candidates.is_empty() {
            return None; // 全部不可用
        }

        // 单候选无需轮询状态（single 场景零开销）
        if candidates.len() == 1 {
            return self.providers.get(candidates[0]);
        }

        let total_weight: i64 = candidates
            .iter()
            .map(|&i| self.providers[i].weight as i64)
            .sum();

        // 平滑加权轮询（临界区为纯计算、无 await，std::Mutex 即可）
        let mut cw = self
            .current_weights
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut best = candidates[0];
        for &i in &candidates {
            cw[i] += self.providers[i].weight as i64;
            if cw[i] > cw[best] {
                best = i;
            }
        }
        cw[best] -= total_weight;
        self.providers.get(best)
    }

    /// 执行聊天请求（带熔断 + 退避重试）
    async fn execute_chat(&self, request: ChatRequest) -> Result<ChatResponse, ApiError> {
        let max_retries = self.max_retries();
        let mut last_error = ApiError::RetryExhausted;

        for attempt in 0..=max_retries {
            if attempt > 0 {
                let delay = Duration::from_millis(500 * 2u64.pow(attempt.saturating_sub(1)));
                tokio::time::sleep(delay).await;
            }

            let entry = match self.next_healthy() {
                Some(e) => e,
                None => return Err(ApiError::RetryExhausted),
            };

            match entry.transport.chat(request.clone()).await {
                Ok(resp) => {
                    entry.breaker.record_success();
                    return Ok(resp);
                }
                Err(e) => {
                    // 非可重试错误（401/400等）立即返回，不浪费重试
                    if !e.is_retryable() {
                        return Err(e);
                    }
                    entry.breaker.record_failure();
                    last_error = e;
                    tracing::debug!("API 调用失败（将重试）: {}", last_error);
                }
            }
        }

        Err(last_error)
    }
}

/// ProviderPool 也实现 Transport trait，方便统一调用
#[async_trait]
impl Transport for ProviderPool {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, ApiError> {
        self.execute_chat(request).await
    }

    async fn chat_stream(
        &self,
        mut request: ChatRequest,
        tx: UnboundedSender<ApiEvent>,
    ) -> Result<(), ApiError> {
        let entry = match self.next_healthy() {
            Some(e) => e,
            None => return Err(ApiError::RetryExhausted),
        };
        // 用选中 provider 的 model 替换（跨 provider 模型名不同）
        request.model = entry.transport.model_name();
        match entry.transport.chat_stream(request, tx).await {
            Ok(r) => {
                entry.breaker.record_success();
                Ok(r)
            }
            Err(e) => {
                entry.breaker.record_failure();
                Err(e)
            }
        }
    }

    async fn get_balance(&self) -> Result<f64, ApiError> {
        let entry = match self.next_healthy() {
            Some(e) => e,
            None => return Err(ApiError::RetryExhausted),
        };
        entry.transport.get_balance().await
    }

    fn model_name(&self) -> String {
        // 返回第一个健康 provider 的模型名
        for p in &self.providers {
            if p.is_healthy() {
                return p.transport.model_name();
            }
        }
        // 全部不可用也返回第一个（fallback）
        self.providers
            .first()
            .map(|p| p.transport.model_name())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn set_model(&self, model: &str) {
        for p in &self.providers {
            p.transport.set_model(model);
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用 Transport 桩：只关心身份标识（model_name），网络方法不被调用
    struct StubTransport {
        name: &'static str,
    }

    #[async_trait::async_trait]
    impl Transport for StubTransport {
        async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, ApiError> {
            Err(ApiError::RetryExhausted)
        }

        async fn chat_stream(
            &self,
            _request: ChatRequest,
            _tx: UnboundedSender<ApiEvent>,
        ) -> Result<(), ApiError> {
            Err(ApiError::RetryExhausted)
        }

        async fn get_balance(&self) -> Result<f64, ApiError> {
            Ok(0.0)
        }

        fn model_name(&self) -> String {
            self.name.to_string()
        }

        fn set_model(&self, _model: &str) {}
    }

    fn stub(name: &'static str) -> Arc<dyn Transport> {
        Arc::new(StubTransport { name })
    }

    /// 记录一次选择命中的节点标识
    fn pick_once(pool: &ProviderPool) -> Option<String> {
        pool.next_healthy().map(|e| e.transport.model_name())
    }

    /// 权重比例：w=[5,1] 两节点，平滑 WRR 每 total_weight=6 次为完整周期，
    /// 60 次 = 10 个周期，应严格命中 A 50 次 / B 10 次（确定性断言，无容差）
    #[test]
    fn test_weighted_ratio_smooth_wrr() {
        let pool = ProviderPool::with_providers(vec![(stub("a"), 5), (stub("b"), 1)], 3, 30);
        let mut count_a = 0usize;
        let mut count_b = 0usize;
        for _ in 0..60 {
            match pick_once(&pool) {
                Some(name) if name == "a" => count_a += 1,
                Some(_) => count_b += 1,
                None => panic!("存在健康节点时不应返回 None"),
            }
        }
        assert_eq!(count_a, 50, "权重 5 应得 5/6 流量");
        assert_eq!(count_b, 10, "权重 1 应得 1/6 流量");
    }

    /// 单节点池：无论调多少次始终返回该节点（single 场景走零开销快路径）
    #[test]
    fn test_single_provider_always_selected() {
        let pool = ProviderPool::single(stub("only"), 3, 30);
        for _ in 0..10 {
            assert_eq!(pick_once(&pool).as_deref(), Some("only"));
        }
    }

    /// 全部节点熔断时降级为 None（上层返回 RetryExhausted，降级行为不变）
    #[test]
    fn test_all_broken_returns_none() {
        let pool = ProviderPool::with_providers(vec![(stub("a"), 5), (stub("b"), 1)], 3, 30);
        // 冷却 30s，测试期内不会半开试探
        for entry in &pool.providers {
            for _ in 0..3 {
                entry.breaker.record_failure();
            }
        }
        assert!(pool.next_healthy().is_none());
    }

    /// weight=0 的节点不参与分流：流量全落有权重节点；全 0 权重池返回 None
    #[test]
    fn test_zero_weight_excluded() {
        let pool = ProviderPool::with_providers(vec![(stub("a"), 3), (stub("zero"), 0)], 3, 30);
        for _ in 0..20 {
            assert_eq!(pick_once(&pool).as_deref(), Some("a"));
        }

        let all_zero = ProviderPool::with_providers(vec![(stub("a"), 0), (stub("b"), 0)], 3, 30);
        assert!(all_zero.next_healthy().is_none());
    }
}
