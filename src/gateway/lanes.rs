//! 渠道分车道（key → lane）任务管理
//!
//! 设计目标（审查 B3/B10，S2-R1/M-8 补强）：
//! - **同 key 串行**：同一会话 key 的消息由同一条 lane 任务按到达顺序处理；
//! - **异 key 并发**：不同用户/通道互不阻塞；
//! - **有界队列**：每 lane 的队列有容量上限，满了返回 [`DispatchOutcome::QueueFull`]；
//! - **空闲回收**：lane 连续 `idle_timeout` 无消息则退出任务并从表中移除；
//! - **取消当前回合**：每 lane 一个 `watch<bool>` 取消信号，`cancel(key)` 置位；
//!   runner 收到 [`CancelToken`] 后**自己**决定在哪里打断（例如在 `turn.run()` 外层
//!   `select!`），lane 不会 drop 整个 runner —— 这样 gateway 的 `finish_turn` 一定
//!   会执行（会话落库/折叠账本/取消标志都能正常收尾）。

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

/// 派发结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// 已入队
    Sent,
    /// lane 队列已满（消息未入队）
    QueueFull,
    /// lane 已关闭，已重建并重新入队成功
    Recreated,
}

/// 传给 runner 的取消令牌（每次派发一个新的 receiver）
pub struct CancelToken {
    rx: watch::Receiver<bool>,
}

impl CancelToken {
    /// 等待「取消」置位（已置位则立即返回）
    pub async fn cancelled(&mut self) {
        loop {
            if *self.rx.borrow_and_update() {
                return;
            }
            if self.rx.changed().await.is_err() {
                return;
            }
        }
    }

}

struct Lane<M> {
    tx: mpsc::Sender<M>,
    /// 取消信号：true = 请求取消当前回合；每条消息开始前复位为 false
    cancel: Arc<watch::Sender<bool>>,
    /// 最近使用时间：容量满时按它淘汰最久未用的会话（真 LRU）
    last_used: std::time::Instant,
}

/// lane 上限：超出时淘汰最久未使用的空闲 lane
const MAX_SESSIONS: usize = 8;

/// key → lane 的任务表
pub struct LaneHub<M> {
    lanes: HashMap<String, Lane<M>>,
    capacity: usize,
    idle_timeout: Duration,
}

impl<M> LaneHub<M>
where
    M: Send + 'static,
{
    /// `capacity`：每条 lane 的队列容量；`idle_timeout`：空闲多久后回收 lane
    pub fn new(capacity: usize, idle_timeout: Duration) -> Self {
        Self {
            lanes: HashMap::new(),
            capacity: capacity.max(1),
            idle_timeout,
        }
    }

    /// 当前活跃 lane 数量（顺带清理已关闭的 lane；测试/诊断用）
    #[allow(dead_code)]
    pub fn lane_count(&mut self) -> usize {
        self.prune();
        self.lanes.len()
    }

    /// 移除已结束（接收端关闭）的 lane
    fn prune(&mut self) {
        self.lanes.retain(|_, lane| !lane.tx.is_closed());
    }

    /// 取消某个 key 当前正在执行的回合（lane 存在返回 true）
    ///
    /// 只置位取消信号：真正的打断由 runner 内的 `select!` 完成，
    /// 因此回合结束的清理（finish_turn）不会被跳过。
    pub fn cancel(&self, key: &str) -> bool {
        if let Some(lane) = self.lanes.get(key) {
            let _ = lane.cancel.send(true);
            return true;
        }
        false
    }

    /// 派发一条消息到 key 对应的 lane；lane 不存在/已关闭时自动重建
    pub fn dispatch<F, Fut>(&mut self, key: &str, msg: M, runner: F) -> DispatchOutcome
    where
        F: Fn(M, CancelToken) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = ()> + Send,
    {
        self.prune();

        let needs_lane = self
            .lanes
            .get(key)
            .map(|lane| lane.tx.is_closed())
            .unwrap_or(true);
        let mut recreated = false;
        if needs_lane {
            // 会话上限：按 last_used 淘汰最久未用的空闲会话（不是任意一个）
            while self.lanes.len() >= MAX_SESSIONS {
                let Some(oldest) = self
                    .lanes
                    .iter()
                    .min_by_key(|(_, lane)| lane.last_used)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.lanes.remove(&oldest);
            }
            self.lanes
                .insert(key.to_string(), self.spawn_lane(key.to_string(), runner.clone()));
            recreated = true;
        }
        if let Some(lane) = self.lanes.get_mut(key) {
            lane.last_used = std::time::Instant::now();
        }

        let Some(lane) = self.lanes.get(key) else {
            return DispatchOutcome::QueueFull;
        };
        match lane.tx.try_send(msg) {
            Ok(()) => {
                if recreated {
                    DispatchOutcome::Recreated
                } else {
                    DispatchOutcome::Sent
                }
            }
            Err(mpsc::error::TrySendError::Full(_)) => DispatchOutcome::QueueFull,
            Err(mpsc::error::TrySendError::Closed(msg)) => {
                // 竞争：刚 prune 后 lane 又退出 → 重建一次再发
                let lane = self.spawn_lane(key.to_string(), runner);
                let outcome = match lane.tx.try_send(msg) {
                    Ok(()) => DispatchOutcome::Recreated,
                    Err(_) => DispatchOutcome::QueueFull,
                };
                self.lanes.insert(key.to_string(), lane);
                outcome
            }
        }
    }

    /// 建一条 lane 任务：串行消费队列；空闲超时或通道关闭即退出
    fn spawn_lane<F, Fut>(&self, key: String, runner: F) -> Lane<M>
    where
        F: Fn(M, CancelToken) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let (tx, mut rx) = mpsc::channel::<M>(self.capacity);
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let cancel = Arc::new(cancel_tx);
        let idle_timeout = self.idle_timeout;
        let cancel_for_task = Arc::clone(&cancel);
        let key_for_task = key.clone();

        tokio::spawn(async move {
            loop {
                let received = tokio::time::timeout(idle_timeout, rx.recv()).await;
                match received {
                    Ok(Some(msg)) => {
                        // 每条消息开始前复位取消信号；runner 自己等待 token
                        let _ = cancel_for_task.send(false);
                        let token = CancelToken {
                            rx: cancel_for_task.subscribe(),
                        };
                        runner(msg, token).await;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        tracing::debug!(
                            "[Gateway] lane {key_for_task} 空闲 {:?}，回收",
                            idle_timeout
                        );
                        break;
                    }
                }
            }
        });

        Lane {
            tx,
            cancel,
            last_used: std::time::Instant::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc as test_mpsc;

    /// 同 key 串行：两条消息不会并发执行
    #[tokio::test]
    async fn test_same_key_is_serialized() {
        let hub = Arc::new(tokio::sync::Mutex::new(LaneHub::<String>::new(
            8,
            Duration::from_secs(5),
        )));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        let runner = {
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            let order = Arc::clone(&order);
            move |msg: String, _cancel: CancelToken| {
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                let order = Arc::clone(&order);
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    order.lock().unwrap().push(msg);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
        };

        {
            let mut hub = hub.lock().await;
            hub.dispatch("k", "one".into(), runner.clone());
            hub.dispatch("k", "two".into(), runner.clone());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(max_active.load(Ordering::SeqCst), 1, "同 key 不应并发");
        assert_eq!(
            order.lock().unwrap().as_slice(),
            &["one".to_string(), "two".to_string()]
        );
        assert_eq!(hub.lock().await.lane_count(), 1);
    }

    #[tokio::test]
    async fn test_different_keys_run_concurrently() {
        let mut hub = LaneHub::<String>::new(8, Duration::from_secs(5));
        let runner = |_msg: String, _cancel: CancelToken| async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let started = std::time::Instant::now();
        hub.dispatch("a", "x".into(), runner);
        hub.dispatch("b", "y".into(), runner);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            started.elapsed() < Duration::from_millis(450),
            "异 key 应并发（实际 {:?}）",
            started.elapsed()
        );
        assert_eq!(hub.lane_count(), 2);
    }

    #[tokio::test]
    async fn test_idle_lane_is_reclaimed() {
        let mut hub = LaneHub::<String>::new(8, Duration::from_millis(80));
        let counter = Arc::new(AtomicUsize::new(0));
        let runner = {
            let counter = Arc::clone(&counter);
            move |_msg: String, _cancel: CancelToken| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }
        };
        hub.dispatch("k", "m1".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(hub.lane_count(), 0, "空闲 lane 应被回收");

        hub.dispatch("k", "m2".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(counter.load(Ordering::SeqCst), 2, "重建后仍能执行");
    }

    #[tokio::test]
    async fn test_queue_full_is_reported() {
        let mut hub = LaneHub::<String>::new(1, Duration::from_secs(5));
        let (gate_tx, gate_rx) = test_mpsc::channel::<()>(1);
        let gate_rx = Arc::new(tokio::sync::Mutex::new(gate_rx));
        let runner = {
            let gate_rx = Arc::clone(&gate_rx);
            move |_msg: String, _cancel: CancelToken| {
                let gate_rx = Arc::clone(&gate_rx);
                async move {
                    let mut rx = gate_rx.lock().await;
                    let _ = rx.recv().await;
                }
            }
        };
        assert_eq!(
            hub.dispatch("k", "first".into(), runner.clone()),
            DispatchOutcome::Recreated
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            hub.dispatch("k", "second".into(), runner.clone()),
            DispatchOutcome::Sent
        );
        assert_eq!(
            hub.dispatch("k", "third".into(), runner.clone()),
            DispatchOutcome::QueueFull
        );
        gate_tx.send(()).await.ok();
    }

    /// S2-R1/M-8：取消信号送达 runner；runner 正常结束（不是被 lane drop），
    /// 因此 runner 里的收尾逻辑一定执行；队列后续消息继续处理。
    #[tokio::test]
    async fn test_cancel_delivered_and_runner_finishes() {
        let mut hub = LaneHub::<String>::new(8, Duration::from_secs(5));
        let finished = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicUsize::new(0));
        let runner = {
            let finished = Arc::clone(&finished);
            let cancelled = Arc::clone(&cancelled);
            move |msg: String, mut cancel: CancelToken| {
                let finished = Arc::clone(&finished);
                let cancelled = Arc::clone(&cancelled);
                async move {
                    if msg == "slow" {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                cancelled.fetch_add(1, Ordering::SeqCst);
                            }
                            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                        }
                    }
                    // 收尾（对应 gateway 的 finish_turn）：取消后也必须执行
                    finished.fetch_add(1, Ordering::SeqCst);
                }
            }
        };
        hub.dispatch("k", "slow".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(hub.cancel("k"), "lane 存在时应能取消");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(cancelled.load(Ordering::SeqCst), 1, "runner 应收到取消");
        assert_eq!(finished.load(Ordering::SeqCst), 1, "取消后收尾必须执行");

        hub.dispatch("k", "fast".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(finished.load(Ordering::SeqCst), 2, "后续消息继续处理");
        assert!(!hub.cancel("missing"), "未知 key 返回 false");
    }
}

#[cfg(test)]
mod lru_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// N6：容量满时淘汰最久未用的 lane（LRU），而不是任意一个
    #[tokio::test]
    async fn test_evicts_least_recently_used_lane() {
        let mut hub = LaneHub::<String>::new(8, Duration::from_secs(5));
        let hits = Arc::new(AtomicUsize::new(0));
        let runner = {
            let hits = Arc::clone(&hits);
            move |_m: String, _c: CancelToken| {
                let hits = Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                }
            }
        };

        // 填满 8 个 lane（a..h）
        for k in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            hub.dispatch(k, "m".into(), runner.clone());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 让 "a" 变成最近使用：再派一条消息（touch last_used）
        hub.dispatch("a", "m2".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(20)).await;

        // 插入第 9 个 → 应淘汰 last_used 最旧的 "b"（而不是 "a"）
        hub.dispatch("i", "m".into(), runner.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(hub.lanes.contains_key("a"), "最近用过的 a 不该被淘汰");
        assert!(!hub.lanes.contains_key("b"), "最久未用的 b 应被淘汰");
        assert_eq!(hub.lanes.len(), MAX_SESSIONS);
        let _ = hits;
    }
}
