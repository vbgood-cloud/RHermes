//! Provider Pool —— 熔断器 + 加权轮询
//!
//! 管理多个 Transport 实例，自动跳过故障 Provider，
//! 支持加权轮询调度和熔断恢复。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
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
    /// provider 名（config.providers 的 key，如 magpie/deepseek；主 provider 用其名）
    name: String,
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
    /// 粘性 provider 下标（usize::MAX = 无粘性）。
    ///
    /// 上次成功响应的 provider 会被粘住：同一会话/Agent Loop 的后续请求
    /// （尤其是工具轮的多轮请求）继续打到同一 provider——中途换模型会导致
    /// 上下文理解断裂（不同模型对 tool_calls 的支持与风格不同）。
    /// 仅当粘性节点失败（record_failure 清除粘性）或熔断后才走 WRR 换人。
    /// 取舍：多 provider 分摊限流的负载均衡语义退化为"主备"——对单用户
    /// Agent 这是正确语义；需要分摊时给各节点配相近 weight，粘性只在
    /// "上次成功者持续健康"期间生效，失败即轮换，不损失 failover。
    sticky: AtomicUsize,
}

/// 无粘性哨兵值
const NO_STICKY: usize = usize::MAX;

impl ProviderPool {
    /// 从单个 Transport 创建 Pool（最常用）
    pub fn single(
        name: &str,
        transport: Arc<dyn Transport>,
        threshold: u32,
        cooldown_secs: u64,
    ) -> Self {
        Self {
            providers: vec![ProviderEntry {
                name: name.to_string(),
                transport,
                breaker: CircuitBreaker::new(threshold, cooldown_secs),
                weight: 1,
            }],
            current_weights: Mutex::new(vec![0]),
            sticky: AtomicUsize::new(NO_STICKY),
        }
    }

    /// 添加多个 Transport（用于多 Provider 场景）；元组 = (名字, transport, 权重)
    pub fn with_providers(
        transports: Vec<(String, Arc<dyn Transport>, u32)>,
        threshold: u32,
        cooldown_secs: u64,
    ) -> Self {
        let providers: Vec<ProviderEntry> = transports
            .into_iter()
            .map(|(name, t, w)| ProviderEntry {
                name,
                transport: t,
                breaker: CircuitBreaker::new(threshold, cooldown_secs),
                weight: w,
            })
            .collect();
        let n = providers.len();
        Self {
            providers,
            current_weights: Mutex::new(vec![0; n]),
            sticky: AtomicUsize::new(NO_STICKY),
        }
    }

    /// 重试次数（来自配置）
    pub fn max_retries(&self) -> u32 {
        3 // 可配置化
    }

    // ---- provider 查询/切换（/model 交互）----

    /// 池内全部 provider 名（按配置顺序）
    pub fn provider_names(&self) -> Vec<String> {
        self.providers.iter().map(|p| p.name.clone()).collect()
    }

    /// 当前粘性（上次成功/显式切换）的 provider 名；无粘性时 None
    pub fn current_provider(&self) -> Option<String> {
        let idx = self.sticky.load(Ordering::SeqCst);
        if idx == NO_STICKY || idx >= self.providers.len() {
            return None;
        }
        Some(self.providers[idx].name.clone())
    }

    /// 显式切换主 provider：重置其熔断状态并建立粘性。
    ///
    /// 切换语义与"主备"一致：新 provider 被粘住承接后续请求（含工具轮），
    /// 若其失败则照常走 WRR failover 到其余节点。返回 false = 名字不存在。
    pub fn set_provider(&self, name: &str) -> bool {
        for (idx, e) in self.providers.iter().enumerate() {
            if e.name == name {
                // 重置熔断：显式切换是用户意图，给目标节点干净起点
                e.breaker.record_success();
                self.sticky.store(idx, Ordering::SeqCst);
                tracing::info!("[pool] 显式切换 provider → {name}（粘性）");
                return true;
            }
        }
        false
    }

    // ---- 私有辅助 ----

    /// 清除粘性（仅当当前粘性仍指向 idx 时——旧请求的迟到失败
    /// 不得清掉后来者建立的新粘性）
    fn clear_sticky_if(&self, idx: usize) {
        self.sticky.compare_exchange(
            idx,
            NO_STICKY,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ).ok();
    }

    /// 选择下一个健康的 Provider（粘性优先 + 平滑加权轮询 + 熔断降级）
    ///
    /// 1. 粘性：上次成功的节点仍健康且 weight>0 → 直接复用（不消耗 WRR 状态）。
    ///    保证 Agent Loop 的多轮请求（工具轮）不中途换 provider/模型。
    /// 2. 否则 nginx smooth weighted round-robin：每轮对全部候选执行
    ///    `current_weight += weight`，选 current_weight 最大者，选中者
    ///    `current_weight -= total_weight`。流量严格按 weight 比例分配，且
    ///    高权重节点均匀散布（无突发）；weight=0 的节点不参与。
    ///    选中即设为新的粘性节点。
    /// 3. 全部节点熔断（或全部 weight=0）时返回 None，上层降级行为不变。
    fn next_healthy(&self) -> Option<(usize, &ProviderEntry)> {
        let len = self.providers.len();
        if len == 0 {
            return None;
        }

        // 粘性快路径：上次成功者仍健康且参与分流 → 复用
        let sticky_idx = self.sticky.load(Ordering::SeqCst);
        if sticky_idx != NO_STICKY && sticky_idx < len {
            let e = &self.providers[sticky_idx];
            if e.weight > 0 && e.is_healthy() {
                return Some((sticky_idx, e));
            }
            // 粘性节点已熔断/被摘除 → 失效，走 WRR 重建
            self.clear_sticky_if(sticky_idx);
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
            self.sticky.store(candidates[0], Ordering::SeqCst);
            return self.providers.get(candidates[0]).map(|e| (candidates[0], e));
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
        // WRR 换人即建立新粘性（旧粘性已失效才走到这里）
        self.sticky.store(best, Ordering::SeqCst);
        self.providers.get(best).map(|e| (best, e))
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

            let (idx, entry) = match self.next_healthy() {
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
                    // 失败清除粘性 → 下一次选择（含重试）走 WRR 换人
                    self.clear_sticky_if(idx);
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
        // 与 execute_chat 同语义的重试循环（此前流式路径单发单选：
        // 每个请求轮换 provider，Agent Loop 工具轮中途换模型导致上下文断裂）
        let max_retries = self.max_retries();
        let mut last_error = ApiError::RetryExhausted;

        for attempt in 0..=max_retries {
            if attempt > 0 {
                let delay = Duration::from_millis(500 * 2u64.pow(attempt.saturating_sub(1)));
                tokio::time::sleep(delay).await;
            }

            let (idx, entry) = match self.next_healthy() {
                Some(e) => e,
                None => return Err(ApiError::RetryExhausted),
            };
            // 用选中 provider 的 model 替换（跨 provider 模型名不同）
            request.model = entry.transport.model_name();
            match entry.transport.chat_stream(request.clone(), tx.clone()).await {
                Ok(r) => {
                    entry.breaker.record_success();
                    return Ok(r);
                }
                Err(e) => {
                    if !e.is_retryable() {
                        return Err(e);
                    }
                    entry.breaker.record_failure();
                    self.clear_sticky_if(idx);
                    last_error = e;
                    // P4 可见性：重试事件上屏（此前只写日志，用户在 TUI 侧
                    // 只能看到 ⏳ 卡住，不知道正在重试/换了 provider）
                    let _ = tx.send(crate::api::ApiEvent::Status(format!(
                        "⚠ 请求失败（{}），第 {}/{} 次重试（provider: {}）…",
                        last_error,
                        attempt + 1,
                        max_retries,
                        entry.name
                    )));
                    tracing::debug!("流式 API 调用失败（将重试）: {}", last_error);
                }
            }
        }

        Err(last_error)
    }

    async fn get_balance(&self) -> Result<f64, ApiError> {
        let (_idx, entry) = match self.next_healthy() {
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

    /// /model use 支持：按名切换粘性 provider
    fn set_provider(&self, name: &str) -> bool {
        ProviderPool::set_provider(self, name)
    }

    /// /model list 支持：池内 provider 名单
    fn provider_names(&self) -> Vec<String> {
        ProviderPool::provider_names(self)
    }

    /// 当前生效（粘性）的 provider 名
    fn current_provider(&self) -> Option<String> {
        ProviderPool::current_provider(self)
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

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

    /// 可编程 stub：chat_stream 按开关返回可重试失败（503）或成功
    struct FlakyStub {
        name: &'static str,
        fail: AtomicBool,
        stream_calls: AtomicU32,
    }

    #[async_trait::async_trait]
    impl Transport for FlakyStub {
        async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, ApiError> {
            Err(ApiError::RetryExhausted)
        }

        async fn chat_stream(
            &self,
            _request: ChatRequest,
            _tx: UnboundedSender<ApiEvent>,
        ) -> Result<(), ApiError> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                Err(ApiError::HttpStatus(503, "stub down".into()))
            } else {
                Ok(())
            }
        }

        async fn get_balance(&self) -> Result<f64, ApiError> {
            Ok(0.0)
        }

        fn model_name(&self) -> String {
            self.name.to_string()
        }

        fn set_model(&self, _model: &str) {}
    }

    fn flaky(name: &'static str, fail: bool) -> Arc<FlakyStub> {
        Arc::new(FlakyStub {
            name,
            fail: AtomicBool::new(fail),
            stream_calls: AtomicU32::new(0),
        })
    }

    /// 最小 ChatRequest（字段公开，字面量构造）
    fn tiny_request() -> ChatRequest {
        ChatRequest {
            model: "test".into(),
            messages: vec![],
            stream: true,
            max_tokens: None,
            temperature: None,
            tools: None,
            reasoning_effort: None,
        }
    }

    /// 记录一次选择命中的节点标识（并清除粘性——用于验证纯 WRR 语义）
    fn pick_once(pool: &ProviderPool) -> Option<String> {
        let name = pool.next_healthy().map(|(_, e)| e.transport.model_name());
        pool.sticky.store(NO_STICKY, Ordering::SeqCst);
        name
    }

    /// 粘性语义下的选择（不清粘性）
    fn pick_sticky(pool: &ProviderPool) -> Option<String> {
        pool.next_healthy().map(|(_, e)| e.transport.model_name())
    }

    /// 权重比例：w=[5,1] 两节点，平滑 WRR 每 total_weight=6 次为完整周期，
    /// 60 次 = 10 个周期，应严格命中 A 50 次 / B 10 次（确定性断言，无容差）。
    /// 每次选择后清除粘性：粘性语义下流量会钉在上次成功者，
    /// 纯 WRR 比例需在"每次选择都是冷启动"的前提下验证。
    #[test]
    fn test_weighted_ratio_smooth_wrr() {
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)], 3, 30);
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
        let pool = ProviderPool::single("only", stub("only"), 3, 30);
        for _ in 0..10 {
            assert_eq!(pick_once(&pool).as_deref(), Some("only"));
        }
    }

    /// 全部节点熔断时降级为 None（上层返回 RetryExhausted，降级行为不变）
    #[test]
    fn test_all_broken_returns_none() {
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)], 3, 30);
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
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 3), ("zero".into(), stub("zero"), 0)], 3, 30);
        for _ in 0..20 {
            assert_eq!(pick_once(&pool).as_deref(), Some("a"));
        }

        let all_zero = ProviderPool::with_providers(vec![("a".into(), stub("a"), 0), ("b".into(), stub("b"), 0)], 3, 30);
        assert!(all_zero.next_healthy().is_none());
    }

    /// 粘性：首次选中后持续复用同一节点（Agent Loop 工具轮不中途换 provider）
    #[test]
    fn test_sticky_keeps_last_selection() {
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)], 3, 30);
        let first = pick_sticky(&pool).expect("应有健康节点");
        // 5:1 的 WRR 在 60 次冷启动选择中 b 会命中 10 次；粘性下后续全钉 first
        for _ in 0..60 {
            assert_eq!(
                pick_sticky(&pool).as_deref(),
                Some(first.as_str()),
                "粘性期间应持续复用同一节点，不得按 WRR 比例轮换"
            );
        }
    }

    /// 粘性 + 熔断切换：粘性节点熔断后换到剩余节点并建立新粘性
    #[test]
    fn test_sticky_failover_on_breaker_open() {
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)], 3, 30);
        // 5:1 WRR 首选必是 a
        assert_eq!(pick_sticky(&pool).as_deref(), Some("a"));
        // a 连续失败 3 次（阈值）→ 熔断
        for _ in 0..3 {
            pool.providers[0].breaker.record_failure();
        }
        // 粘性节点熔断 → 换到 b 并钉住 b
        for _ in 0..10 {
            assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
        }
    }

    /// 迟到的失败清理不得清掉后来者建立的新粘性
    #[test]
    fn test_late_failure_keeps_new_sticky() {
        let pool = ProviderPool::with_providers(vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)], 3, 30);
        assert_eq!(pick_sticky(&pool).as_deref(), Some("a"));
        // a 熔断 → 粘性切到 b
        for _ in 0..3 {
            pool.providers[0].breaker.record_failure();
        }
        assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
        // 旧请求（a 的 idx=0）的迟到失败清理：不应影响 b 的粘性
        pool.clear_sticky_if(0);
        for _ in 0..5 {
            assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
        }
    }

    /// 流式路径重试：粘性节点可重试失败（503）→ 清粘性换到健康 fallback 成功
    #[tokio::test]
    async fn test_chat_stream_retries_over_to_fallback() {
        let a = flaky("a", true); // 恒 503（可重试）
        let b = flaky("b", false); // 恒成功
        let pool = ProviderPool::with_providers(
            vec![
                ("a".into(), a.clone() as Arc<dyn Transport>, 5),
                ("b".into(), b.clone() as Arc<dyn Transport>, 1),
            ],
            3,
            30,
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = pool.chat_stream(tiny_request(), tx).await;
        assert!(result.is_ok(), "应重试后经 fallback 成功: {:?}", result.err());
        // WRR 5:1 前三次重试仍按权重选中 a，a 连续失败 3 次（熔断阈值）后
        // attempt3 候选只剩 b → 成功
        assert_eq!(
            a.stream_calls.load(Ordering::SeqCst),
            3,
            "a 应被尝试到熔断阈值（3 次）"
        );
        assert_eq!(b.stream_calls.load(Ordering::SeqCst), 1, "b 应接住重试");
        // b 成功后成为新粘性
        assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
    }

    /// 流式路径重试耗尽：单节点恒可重试失败 → 失败次数达熔断阈值后
    /// 候选清空，提前返回 RetryExhausted（不再空转剩余重试）
    #[tokio::test]
    async fn test_chat_stream_retry_exhausted_after_breaker() {
        let bad = flaky("bad", true); // 恒 503（可重试）
        let pool = ProviderPool::single("bad", bad.clone() as Arc<dyn Transport>, 3, 30);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = pool.chat_stream(tiny_request(), tx).await;
        assert!(result.is_err(), "全部尝试失败应返回错误");
        assert_eq!(
            bad.stream_calls.load(Ordering::SeqCst),
            3,
            "失败达熔断阈值（3）后候选清空，不再继续空转重试"
        );
    }

    /// P4 可见性：流式重试路径经 tx 发送 Status 事件（TUI 侧可见重试过程）
    #[tokio::test]
    async fn test_chat_stream_retry_emits_status_events() {
        let a = flaky("a", true); // 恒 503（可重试）
        let b = flaky("b", false); // 恒成功
        let pool = ProviderPool::with_providers(
            vec![
                ("a".into(), a.clone() as Arc<dyn Transport>, 5),
                ("b".into(), b.clone() as Arc<dyn Transport>, 1),
            ],
            3,
            30,
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let result = pool.chat_stream(tiny_request(), tx).await;
        assert!(result.is_ok(), "应重试后经 fallback 成功");
        let mut statuses: Vec<String> = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::api::ApiEvent::Status(text) = ev {
                statuses.push(text);
            }
        }
        let failures = a.stream_calls.load(Ordering::SeqCst);
        assert!(
            !statuses.is_empty(),
            "a 失败 {failures} 次应至少发出一条 Status 事件"
        );
        assert!(
            statuses.iter().all(|s| s.contains('a') || s.contains('b')),
            "Status 应包含 provider 名: {:?}",
            statuses.first()
        );
    }

    // ---- /model use 显式切换 ----

    /// set_provider 按名切换并建立粘性；未知名返回 false 不影响现状态
    #[test]
    fn test_set_provider_switches_sticky() {
        let pool = ProviderPool::with_providers(
            vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)],
            3,
            30,
        );
        // 初始 WRR 5:1 → 首选 a
        assert_eq!(pick_sticky(&pool).as_deref(), Some("a"));
        // 显式切到 b
        assert!(pool.set_provider("b"));
        assert_eq!(pool.current_provider().as_deref(), Some("b"));
        assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
        // 未知名：返回 false，粘性不变
        assert!(!pool.set_provider("nope"));
        assert_eq!(pool.current_provider().as_deref(), Some("b"));
    }

    /// set_provider 重置目标节点熔断状态：熔断的节点被显式切换后立即恢复可用
    #[test]
    fn test_set_provider_resets_breaker() {
        let pool = ProviderPool::with_providers(
            vec![("a".into(), stub("a"), 5), ("b".into(), stub("b"), 1)],
            3,
            30,
        );
        // a 熔断（阈值 3）→ 候选只剩 b
        for _ in 0..3 {
            pool.providers[0].breaker.record_failure();
        }
        assert_eq!(pick_sticky(&pool).as_deref(), Some("b"));
        // 显式切回 a → 熔断被重置，a 立即恢复并粘住
        assert!(pool.set_provider("a"));
        assert_eq!(pick_sticky(&pool).as_deref(), Some("a"));
        assert_eq!(pool.current_provider().as_deref(), Some("a"));
    }

    /// provider_names 返回配置顺序的名单；current_provider 反映显式切换
    #[test]
    fn test_provider_names_and_current() {
        let pool = ProviderPool::with_providers(
            vec![("x".into(), stub("x"), 1), ("y".into(), stub("y"), 1)],
            3,
            30,
        );
        assert_eq!(
            pool.provider_names(),
            vec!["x".to_string(), "y".to_string()]
        );
        assert!(pool.set_provider("y"));
        assert_eq!(pool.current_provider().as_deref(), Some("y"));
    }
}
