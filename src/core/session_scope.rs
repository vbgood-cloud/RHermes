//! 会话作用域（D26 P2：全局单例 → 按会话路由）
//!
//! 历史上 `GLOBAL_WORKSPACE` / `GLOBAL_CONTEXT` 都是进程级单例，多会话并发时
//! 后建会话会覆盖先建会话（ACP 多 cwd、网关多用户都受影响）。本模块用
//! `tokio::task_local!` 承载「当前会话」的工作区与 Context：
//!
//! - 工具在 dispatcher 内执行时，自动读取所属会话的作用域；
//! - 并行批次通过 `JoinSet` 派生的子任务不会自动继承 task-local，
//!   `ToolDispatcher` 会在派生时显式复制作用域；
//! - 未处于会话作用域时（TUI 启动期 / 旧测试 / 单例路径）回退到进程级
//!   全局槽位，保持既有行为不变。

use std::future::Future;
use std::sync::{Arc, Mutex};

use crate::core::Context;

// ---------------------------------------------------------------------------
// 会话作用域
// ---------------------------------------------------------------------------

/// 一个会话的作用域：工具工作区 + 折叠账本 Context
#[derive(Clone)]
pub struct SessionScope {
    /// 会话工作区（正斜杠归一化的绝对路径）
    pub workspace: String,
    /// 会话 Context（与 `AgentSession` 持有的是同一个 Arc）
    pub context: Arc<Mutex<Context>>,
}

tokio::task_local! {
    /// 当前任务所属的会话作用域（未设置时由调用方回退全局单例）
    static SESSION_SCOPE: Arc<SessionScope>;
}

/// 在指定会话作用域内执行 future
///
/// 作用域随 future 的每次 poll 生效，返回后自动恢复外层值；因此同一个
/// 任务里用 `join!` 交错轮询多个作用域也是安全的。
pub async fn with_session_scope<F, T>(scope: Arc<SessionScope>, f: F) -> T
where
    F: Future<Output = T>,
{
    SESSION_SCOPE.scope(scope, f).await
}

/// 取当前任务绑定的会话作用域
///
/// 不在 Tokio 任务内（如同步单测）或未设置作用域时返回 `None`。
pub fn current_scope() -> Option<Arc<SessionScope>> {
    // `task_local!` 的访问依赖当前任务上下文；同步代码里直接跳过，
    // 由调用方回退进程级全局槽位。
    if tokio::runtime::Handle::try_current().is_err() {
        return None;
    }
    SESSION_SCOPE.try_with(Arc::clone).ok()
}

/// 当前会话工作区（仅作用域，不含全局回退）
pub fn current_workspace() -> Option<String> {
    current_scope().map(|scope| scope.workspace.clone())
}

// ---------------------------------------------------------------------------
// Context 访问（作用域优先，全局回退）
// ---------------------------------------------------------------------------

/// 在当前会话的 Context 上执行可写闭包
///
/// 会话作用域优先；未设置时回退 `context_fold::with_global_context`。
/// 锁纪律与全局版本一致：先克隆 Arc 释放作用域，再锁内层 Mutex。
pub fn with_session_context<R>(f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    if let Some(scope) = current_scope() {
        return Some(lock_and_apply_mut(&scope.context, f));
    }
    crate::core::with_global_context(f)
}

/// 在当前会话的 Context 上执行只读闭包
pub fn with_session_context_read<R>(f: impl FnOnce(&Context) -> R) -> Option<R> {
    if let Some(scope) = current_scope() {
        return Some(lock_and_apply(&scope.context, f));
    }
    crate::core::with_global_context_read(f)
}

/// 锁内层 Mutex 并执行可写闭包（中毒恢复，Context 为纯内存态）
fn lock_and_apply_mut<R>(ctx: &Arc<Mutex<Context>>, f: impl FnOnce(&mut Context) -> R) -> R {
    let mut guard = match ctx.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("会话 Context 互斥锁中毒，恢复数据继续");
            poisoned.into_inner()
        }
    };
    f(&mut guard)
}

/// 锁内层 Mutex 并执行只读闭包（中毒恢复）
fn lock_and_apply<R>(ctx: &Arc<Mutex<Context>>, f: impl FnOnce(&Context) -> R) -> R {
    let guard = match ctx.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("会话 Context 互斥锁中毒，恢复数据继续");
            poisoned.into_inner()
        }
    };
    f(&guard)
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Message;
    use crate::tui::Role;

    fn ctx_with(marker: &str) -> Arc<Mutex<Context>> {
        let mut ctx = Context::new("scope test system");
        ctx.push_to_log(Message::new(Role::User, marker));
        Arc::new(Mutex::new(ctx))
    }

    fn scope(ws: &str, marker: &str) -> Arc<SessionScope> {
        Arc::new(SessionScope {
            workspace: ws.to_string(),
            context: ctx_with(marker),
        })
    }

    /// 作用域内可见，退出后不泄漏
    #[tokio::test]
    async fn test_scope_visible_inside_and_cleared_outside() {
        assert!(current_scope().is_none(), "测试开始前不应有残留作用域");

        let inside = with_session_scope(scope("/ws/a", "A"), async {
            (current_workspace(), current_scope().is_some())
        })
        .await;

        assert_eq!(inside.0.as_deref(), Some("/ws/a"));
        assert!(inside.1);
        assert!(current_scope().is_none(), "作用域不得泄漏到 future 之外");
    }

    /// 两个作用域的 Context 互不串扰（并发任务）
    #[tokio::test]
    async fn test_two_scopes_isolate_context() {
        let a = scope("/ws/a", "only-A");
        let b = scope("/ws/b", "only-B");

        let ta = tokio::spawn(with_session_scope(a, async {
            with_session_context(|ctx| {
                let text = ctx
                    .messages()
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                (current_workspace(), text)
            })
        }));
        let tb = tokio::spawn(with_session_scope(b, async {
            with_session_context(|ctx| {
                let text = ctx
                    .messages()
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                (current_workspace(), text)
            })
        }));

        let (ra, rb) = tokio::join!(ta, tb);
        let (wa, text_a) = ra.expect("任务 A 不应 panic").expect("作用域 A 应命中");
        let (wb, text_b) = rb.expect("任务 B 不应 panic").expect("作用域 B 应命中");

        assert_eq!(wa.as_deref(), Some("/ws/a"));
        assert_eq!(wb.as_deref(), Some("/ws/b"));
        assert!(text_a.contains("only-A") && !text_a.contains("only-B"));
        assert!(text_b.contains("only-B") && !text_b.contains("only-A"));
    }

    /// 同一任务里交错轮询两个作用域（join!）也不串扰
    #[tokio::test]
    async fn test_join_interleaved_scopes() {
        let a = scope("/ws/a", "join-A");
        let b = scope("/ws/b", "join-B");
        let (wa, wb) = tokio::join!(
            with_session_scope(a, async {
                with_session_context(|ctx| {
                    let text = ctx
                        .messages()
                        .first()
                        .map(|m| m.content.clone())
                        .unwrap_or_default();
                    (current_workspace().unwrap_or_default(), text)
                })
                .expect("作用域 A 应命中")
            }),
            with_session_scope(b, async {
                with_session_context(|ctx| {
                    let text = ctx
                        .messages()
                        .first()
                        .map(|m| m.content.clone())
                        .unwrap_or_default();
                    (current_workspace().unwrap_or_default(), text)
                })
                .expect("作用域 B 应命中")
            }),
        );
        assert_eq!(wa, ("/ws/a".to_string(), "join-A".to_string()));
        assert_eq!(wb, ("/ws/b".to_string(), "join-B".to_string()));
    }
}
