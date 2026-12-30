//! ChannelManager — 管理多个 Channel 的生命周期

use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::channel::{Channel, ChannelStatus, InboundMessage};

/// 通道管理器
///
/// 持有多个 Channel 实例，统一管理启动/停止生命周期。
/// 所有 Channel 的入站消息汇聚到同一个 `inbound_rx` 供 Agent 消费。
pub struct ChannelManager {
    /// 已注册的通道列表
    channels: Vec<Arc<dyn Channel>>,
    /// 入站消息发送端（Agent 消费 rx 端）
    inbound_tx: mpsc::UnboundedSender<InboundMessage>,
    /// 入站消息接收端
    inbound_rx: mpsc::UnboundedReceiver<InboundMessage>,
    /// 关闭广播信号
    shutdown_tx: broadcast::Sender<()>,
    /// 每个 channel 的后台任务句柄（名字 + JoinHandle），便于 shutdown 时 join
    ///
    /// 包在 `std::sync::Mutex` 里（只在取/放句柄的瞬间持锁，不跨 await），
    /// 这样 `shutdown_and_wait(&self)` 能通过 `Arc<ChannelManager>` 在退出路径调用。
    tasks: Mutex<Vec<(String, tokio::task::JoinHandle<()>)>>,
}

impl ChannelManager {
    /// 创建新的 ChannelManager
    pub fn new() -> Self {
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, _) = broadcast::channel(16);
        Self {
            channels: Vec::new(),
            inbound_tx,
            inbound_rx,
            shutdown_tx,
            tasks: Mutex::new(Vec::new()),
        }
    }

    /// 注册一个 Channel（调用 start 前注册）
    pub fn register(&mut self, channel: Arc<dyn Channel>) {
        self.channels.push(channel);
    }

    /// 启动所有已注册的 Channel
    ///
    /// 每个 Channel 在自己的 tokio task 中运行，
    /// 通过共享的 inbound_tx 向 Agent 投递消息。
    pub fn start_all(&mut self) {
        let inbound_tx = self.inbound_tx.clone();
        let shutdown_tx = self.shutdown_tx.clone();
        for ch in &self.channels {
            let ch_name = ch.name();
            let ch_clone = ch.clone();
            let tx = inbound_tx.clone();
            let rx = shutdown_tx.subscribe();
            let task = tokio::spawn(async move {
                tracing::info!("Channel[{ch_name}] 已启动");
                let handle = ch_clone.start(tx, rx);
                match handle.await {
                    Ok(()) => tracing::info!("Channel[{ch_name}] 已停止"),
                    // panic 也走这里（JoinError::is_panic）；不再被 .ok() 吞掉
                    Err(e) => tracing::error!("Channel[{ch_name}] 任务异常结束: {e}"),
                }
            });
            crate::core::lock::lock_recover(&self.tasks).push((ch_name.to_string(), task));
        }
    }

    /// 获取入站消息接收端（供 Agent Loop 消费）
    pub fn inbound_rx(&mut self) -> &mut mpsc::UnboundedReceiver<InboundMessage> {
        &mut self.inbound_rx
    }

    /// 取出入站消息接收端（解除与 ChannelManager 的借用关系）
    /// 调用后 ChannelManager 不再能接收新消息
    pub fn take_inbound_rx(&mut self) -> mpsc::UnboundedReceiver<InboundMessage> {
        std::mem::replace(
            &mut self.inbound_rx,
            mpsc::unbounded_channel::<InboundMessage>().1,
        )
    }

    /// 向所有 Channel 广播消息
    pub async fn broadcast(&self, chat_id: &str, text: &str) {
        for ch in &self.channels {
            if let Err(e) = ch.send_message(chat_id, text).await {
                tracing::warn!("Channel[{}] 发送失败: {e}", ch.name());
            }
        }
    }

    /// 获取指定名称的 Channel（用于定向发送）
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Channel>> {
        self.channels.iter().find(|c| c.name() == name)
    }

    /// 发送关闭信号，停止所有 Channel（不等待退出）
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(());
    }

    /// 发送关闭信号并等待所有 channel 任务退出（每个最多等 5s；`&self` 可通过 Arc 调用）
    pub async fn shutdown_and_wait(&self) {
        let _ = self.shutdown_tx.send(());
        let tasks = std::mem::take(&mut *crate::core::lock::lock_recover(&self.tasks));
        for (name, handle) in tasks {
            match tokio::time::timeout(std::time::Duration::from_secs(5), handle).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::error!("Channel[{name}] 退出异常: {e}"),
                Err(_) => tracing::warn!("Channel[{name}] 5s 内未退出（已放弃等待）"),
            }
        }
    }

    /// 后台任务数量（测试/诊断用）
    pub fn task_count(&self) -> usize {
        crate::core::lock::lock_recover(&self.tasks).len()
    }

    /// 获取入站消息发送端（供外部注入消息）
    pub fn inbound_tx(&self) -> mpsc::UnboundedSender<InboundMessage> {
        self.inbound_tx.clone()
    }

    /// 获取所有通道的运行时状态
    pub fn all_status(&self) -> Vec<ChannelStatus> {
        self.channels.iter().map(|ch| ch.status()).collect()
    }

    /// 将所有通道状态写入 JSON 文件（供 gateway status 命令读取）
    pub fn write_status_file(&self, path: &std::path::Path) {
        let statuses = self.all_status();
        let json = serde_json::json!({
            "channels": statuses,
            "updated_at": chrono::Utc::now().to_rfc3339(),
        });
        if let Err(e) = std::fs::write(
            path,
            serde_json::to_string_pretty(&json).unwrap_or_default(),
        ) {
            tracing::warn!("写入通道状态文件失败: {e}");
        }
    }

    /// 已注册的通道数量
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// 获取所有已注册通道的引用
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Channel>> {
        self.channels.iter()
    }
}

#[cfg(test)]
mod m_tests {
    use super::*;
    use crate::channel::ChannelError;

    /// 最小 Channel 实现：收到 shutdown 广播就退出
    struct DummyChannel;

    #[async_trait::async_trait]
    impl Channel for DummyChannel {
        fn start(
            self: Arc<Self>,
            _inbound_tx: mpsc::UnboundedSender<InboundMessage>,
            mut shutdown_rx: broadcast::Receiver<()>,
        ) -> tokio::task::JoinHandle<()> {
            tokio::spawn(async move {
                let _ = shutdown_rx.recv().await;
            })
        }

        async fn send_message(&self, _chat_id: &str, _text: &str) -> Result<(), ChannelError> {
            Ok(())
        }

        fn name(&self) -> &'static str {
            "dummy"
        }
    }

    /// M-5：start_all 保存 JoinHandle；shutdown_and_wait 能 join 到任务退出
    #[tokio::test]
    async fn test_start_all_tracks_and_joins_tasks() {
        let mut mgr = ChannelManager::new();
        mgr.register(Arc::new(DummyChannel));
        mgr.start_all();
        assert_eq!(mgr.task_count(), 1, "应保存后台任务句柄");

        // 不退出时 shutdown_and_wait 必须等到广播生效（Dummy 立即返回）
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            mgr.shutdown_and_wait(),
        )
        .await
        .expect("shutdown 应能 join 到 channel 任务");
        assert_eq!(mgr.task_count(), 0, "join 后应清空句柄");
    }

    /// 无通道时 shutdown 也是安全的 no-op
    #[tokio::test]
    async fn test_shutdown_without_channels() {
        let mut mgr = ChannelManager::new();
        mgr.start_all();
        assert_eq!(mgr.task_count(), 0);
        mgr.shutdown_and_wait().await;
    }

    /// L-11：退出路径持 `Arc<ChannelManager>` 也能 shutdown_and_wait（&self，join 后清空句柄）
    #[tokio::test]
    async fn test_shutdown_and_wait_via_shared_arc() {
        let mut mgr = ChannelManager::new();
        mgr.register(Arc::new(DummyChannel));
        mgr.start_all();
        let shared = Arc::new(mgr);
        assert_eq!(shared.task_count(), 1);
        tokio::time::timeout(std::time::Duration::from_secs(5), shared.shutdown_and_wait())
            .await
            .expect("Arc 上的 shutdown_and_wait 应能在 5s 内等完任务退出");
        assert_eq!(shared.task_count(), 0, "join 后应清空句柄");
        // 重复调用是安全 no-op
        shared.shutdown_and_wait().await;
    }
}
