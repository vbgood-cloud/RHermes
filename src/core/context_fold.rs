//! D23 折叠账本 —— FoldStore 持久化 + 全局 Context 句柄
//!
//! [`FoldStore`] 是折叠块的 append-only JSONL 台账：
//! `home/sessions/<session_id>/blocks.jsonl`，每行一条
//! `{block, original_entries}` 记录。折叠时追加（含原文），解压时
//! 内存缓存缺失则从此处按块 id 加载。同 id 重复行以后行为准
//! （加载按 id 去重）。
//!
//! 路径解析遵守 D22 铁律：一律经 `PathManager::detect()` 运行时
//! 锚定（可移动模式下为 exe 旁 `home/`），绝不把绝对路径烙进任何
//! 配置或存储字段。
//!
//! 全局句柄供 tools 层（如 acp_* / context 状态查询工具）在无
//! session 直接引用的场景操作当前 Context：session 启动时
//! `set_global_context` 注入，工具经 `with_global_context` 闭包式
//! 访问，返回 `Option<R>`（未注入时 None）。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::core::context::{Context, ContextEntry, FoldBlock};
use crate::core::PathManager;

// ---------------------------------------------------------------------------
// FoldStore
// ---------------------------------------------------------------------------

/// blocks.jsonl 单行记录：块元数据 + 被折叠的原文条目
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FoldRecord {
    /// 块元数据（id / 区间 / 摘要 / tier / created_at）
    block: FoldBlock,
    /// 被折叠的原文条目（按 seq 升序）
    original_entries: Vec<ContextEntry>,
}

/// 折叠块持久化台账（append-only JSONL）
///
/// - `append()`：折叠成功后追加一行（失败仅告警，不阻断折叠）
/// - `load()`：全量加载，同 id 去重（后行覆盖），按 seq_start 升序返回
/// - `load_originals(block_id)`：按块 id 取原文（decompress 兜底）
#[derive(Debug, Clone)]
pub struct FoldStore {
    /// 台账文件路径（由 PathManager 解析或测试直接注入）
    path: PathBuf,
}

impl FoldStore {
    /// 生产入口：`home/sessions/<session_id>/blocks.jsonl`
    ///
    /// D22 铁律：路径经 `PathManager::detect()` 解析，绝不烙绝对路径。
    pub fn for_session(session_id: &str) -> Result<Self, String> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err("session_id 为空".into());
        }
        // 防路径穿越：session_id 不得包含分隔符或 ".."
        if sid.contains('/') || sid.contains('\\') || sid.contains("..") {
            return Err(format!("非法 session_id（含路径成分）: {session_id}"));
        }
        let pm = PathManager::detect();
        Ok(Self {
            path: pm.sessions_dir().join(sid).join("blocks.jsonl"),
        })
    }

    /// 直接路径注入（测试 / 特殊部署用，绕过 PathManager）
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 台账文件路径
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条折叠记录（append-only；目录不存在则自动创建）
    pub fn append(
        &self,
        block: &FoldBlock,
        original_entries: &[ContextEntry],
    ) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建 FoldStore 目录失败: {e}"))?;
        }
        let record = FoldRecord {
            block: block.clone(),
            original_entries: original_entries.to_vec(),
        };
        let line = serde_json::to_string(&record)
            .map_err(|e| format!("序列化折叠记录失败: {e}"))?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("打开 blocks.jsonl 失败: {e}"))?;
        writeln!(f, "{line}").map_err(|e| format!("写入折叠记录失败: {e}"))
    }

    /// 全量加载：同 id 去重（后行覆盖前行），按 seq_start 升序返回
    ///
    /// 损坏行跳过并告警（一行坏数据不应拖垮整个台账）；文件不存在
    /// 视为空台账。
    pub fn load(&self) -> Result<Vec<(FoldBlock, Vec<ContextEntry>)>, String> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(&self.path)
            .map_err(|e| format!("打开 {} 失败: {e}", self.path.display()))?;
        let mut map: HashMap<String, (FoldBlock, Vec<ContextEntry>)> = HashMap::new();
        let mut order: Vec<String> = Vec::new(); // 首次出现顺序
        for (n, line) in BufReader::new(file).lines().enumerate() {
            let line = line
                .map_err(|e| format!("读取 {} 第 {} 行失败: {e}", self.path.display(), n + 1))?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<FoldRecord>(&line) {
                Ok(rec) => {
                    if !map.contains_key(&rec.block.id) {
                        order.push(rec.block.id.clone());
                    }
                    map.insert(rec.block.id.clone(), (rec.block, rec.original_entries));
                }
                Err(e) => {
                    tracing::warn!("跳过 {} 损坏行 {}: {e}", self.path.display(), n + 1);
                }
            }
        }
        let mut out: Vec<(FoldBlock, Vec<ContextEntry>)> = order
            .into_iter()
            .filter_map(|id| map.remove(&id))
            .collect();
        out.sort_by_key(|(b, _)| b.seq_start);
        Ok(out)
    }

    /// 按块 id 加载原文（内存缓存缺失时的兜底；未命中返回空 Vec）
    ///
    /// 同 id 多行时后行为准（与 `load` 去重语义一致）。
    pub fn load_originals(&self, block_id: &str) -> Result<Vec<ContextEntry>, String> {
        Ok(self
            .load()?
            .into_iter()
            .find(|(b, _)| b.id == block_id)
            .map(|(_, es)| es)
            .unwrap_or_default())
    }
}

// ---------------------------------------------------------------------------
// 全局 Context 句柄
// ---------------------------------------------------------------------------

/// 全局 Context 句柄（session 启动时注入；工具层经 with_global_context 访问）
///
/// 外层 RwLock 保护"哪个 Context"的替换，内层 Mutex 保护 Context 本身的
/// 并发修改。与 tools 层 `set_global_*` 单例模式保持一致。
static GLOBAL_CONTEXT: RwLock<Option<Arc<Mutex<Context>>>> = RwLock::new(None);

/// 注入全局 Context 句柄（session 启动时调用；重复调用覆盖旧值）
pub fn set_global_context(ctx: Arc<Mutex<Context>>) {
    match GLOBAL_CONTEXT.write() {
        Ok(mut guard) => *guard = Some(ctx),
        Err(_) => tracing::error!("全局 Context 槽位锁中毒，set_global_context 失败"),
    }
}

/// 在全局 Context 上执行闭包（未注入时返回 None）
///
/// 实现细节：先在 read 锁内 clone 出 Arc 再释放锁，之后才锁内层
/// Mutex —— 避免持有 RwLock 读锁的同时等待内层锁形成环。
/// 内层 Mutex 中毒时恢复数据继续（Context 自身操作均为内存态）。
pub fn with_global_context<R>(f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    // 读锁内克隆 Arc，立即释放外层锁
    let ctx_arc: Option<Arc<Mutex<Context>>> = {
        let guard = GLOBAL_CONTEXT.read().ok()?;
        guard.as_ref().cloned()
    };
    let ctx_arc = ctx_arc?;
    let mut ctx = match ctx_arc.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("全局 Context 互斥锁中毒，恢复数据继续");
            poisoned.into_inner()
        }
    };
    Some(f(&mut ctx))
}

/// 在全局 Context 上执行只读闭包（未注入时返回 None）
///
/// TUI footer 等只读展示使用；锁纪律与 [`with_global_context`] 一致。
pub fn with_global_context_read<R>(f: impl FnOnce(&Context) -> R) -> Option<R> {
    let ctx_arc: Option<Arc<Mutex<Context>>> = {
        let guard = GLOBAL_CONTEXT.read().ok()?;
        guard.as_ref().cloned()
    };
    let ctx_arc = ctx_arc?;
    let ctx = match ctx_arc.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("全局 Context 互斥锁中毒，恢复数据继续");
            poisoned.into_inner()
        }
    };
    Some(f(&ctx))
}

/// 清空全局句柄（会话关闭 / 测试隔离）
pub fn clear_global_context() {
    if let Ok(mut guard) = GLOBAL_CONTEXT.write() {
        *guard = None;
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::context::{Context, ContextEntry, FoldBlock};
    use crate::tui::Role;

    /// 构造测试用块
    fn test_block(id: &str, seq_start: u64, seq_end: u64, summary: &str) -> FoldBlock {
        FoldBlock {
            id: id.into(),
            seq_start,
            seq_end,
            summary: summary.into(),
            tier: 1,
            created_at: "2026-11-27T12:00:00+08:00".into(),
        }
    }

    /// 构造测试用条目（seq 1..=n）
    fn test_entries(n: u64) -> Vec<ContextEntry> {
        (1..=n)
            .map(|i| ContextEntry {
                seq: i,
                msg: crate::core::context::Message::new(Role::User, format!("消息{i}")),
            })
            .collect()
    }

    #[test]
    fn test_fold_store_roundtrip_tempfile() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("blocks.jsonl");
        let store = FoldStore::new(path.clone());

        let b1 = test_block("b1", 1, 3, "第一段摘要");
        let b2 = test_block("b2", 5, 9, "第二段摘要");
        let e1 = test_entries(3);
        let e2 = test_entries(5);
        store.append(&b1, &e1).expect("追加 b1 失败");
        store.append(&b2, &e2).expect("追加 b2 失败");
        assert!(path.exists(), "append 后台账文件应存在");

        // 全新实例（模拟重启）加载
        let store2 = FoldStore::new(path.clone());
        let loaded = store2.load().expect("加载失败");
        assert_eq!(loaded.len(), 2);
        // 按 seq_start 升序
        assert_eq!(loaded[0].0, b1);
        assert_eq!(loaded[0].1, e1, "原文条目应逐条相等");
        assert_eq!(loaded[1].0, b2);
        assert_eq!(loaded[1].1, e2);

        // 按 id 取原文
        let orig = store2.load_originals("b2").expect("按 id 加载失败");
        assert_eq!(orig, e2);
    }

    #[test]
    fn test_fold_store_dedup_last_wins() {
        // 同 id 追加两行（版本升级场景）：加载后行覆盖前行
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = FoldStore::new(dir.path().join("blocks.jsonl"));
        let v1 = test_block("b1", 1, 3, "v1 摘要");
        let v2 = test_block("b1", 1, 3, "v2 摘要（覆盖）");
        let e_old = test_entries(3);
        store.append(&v1, &e_old).unwrap();
        store.append(&v2, &e_old).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1, "同 id 必须去重");
        assert_eq!(loaded[0].0.summary, "v2 摘要（覆盖）");
    }

    #[test]
    fn test_fold_store_missing_file_load_empty() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = FoldStore::new(dir.path().join("not_exist.jsonl"));
        assert!(store.load().unwrap().is_empty(), "文件不存在应为空台账");
        assert!(store.load_originals("b1").unwrap().is_empty());
    }

    #[test]
    fn test_fold_store_corrupt_line_skipped() {
        // 一行坏数据不应拖垮整个台账
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("blocks.jsonl");
        let store = FoldStore::new(path.clone());
        store.append(&test_block("b1", 1, 2, "好块"), &test_entries(2)).unwrap();
        // 手写一行损坏 JSON + 一行空行
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{{broken json").unwrap();
        writeln!(f).unwrap();
        store.append(&test_block("b2", 5, 6, "仍是好块"), &test_entries(2)).unwrap();

        let loaded = store.load().expect("坏行应被跳过而非报错");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].0.id, "b1");
        assert_eq!(loaded[1].0.id, "b2");
    }

    #[test]
    fn test_for_session_rejects_bad_session_id() {
        assert!(FoldStore::for_session("").is_err(), "空 session_id 应报错");
        assert!(FoldStore::for_session("   ").is_err(), "空白 session_id 应报错");
        assert!(FoldStore::for_session("a/b").is_err(), "路径穿越应报错");
        assert!(FoldStore::for_session("a\\b").is_err(), "反斜杠应报错");
        assert!(FoldStore::for_session("..").is_err(), ".. 应报错");
    }

    #[test]
    fn test_global_context_roundtrip() {
        // set → with 修改 → 校验闭包返回值；并行套件可能操作同一全局，
        // 失败即重试（最多 5 次）
        let mut ok = false;
        for _ in 0..5 {
            let ctx = Arc::new(Mutex::new(Context::new("全局测试")));
            set_global_context(ctx);
            let ret = with_global_context(|c| {
                c.push_to_log(crate::core::context::Message::new(Role::User, "全局写入"));
                c.scratch_count()
            });
            if let Some(n) = ret {
                assert_eq!(n, 1, "闭包应看到注入的写入");
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ok, "set_global_context 后 with_global_context 必须命中");
        clear_global_context();
    }
}
