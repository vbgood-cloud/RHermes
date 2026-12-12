//! Office 文档处理工具
//!
//! 支持 Excel(.xlsx)、Word(.docx) 的读取和写入，以及 PowerPoint(.pptx) 的读取。
//! - Excel: calamine (读) + rust_xlsxwriter (写)
//! - Word: docx-rs (读写)
//! - PPTX: zip + quick-xml (只读)

mod excel;
mod pptx;
mod word;

pub use excel::{ReadExcel, WriteExcel};
pub use pptx::ReadPptx;
pub use word::{ReadDocx, WriteDocx};

/// 检查路径是否在工作目录边界内
///
/// 复用 builtin.rs 中的 GLOBAL_WORKSPACE 沙箱策略。
/// 返回 Ok(绝对路径) 或 Err(错误消息)。
fn check_workspace(path: &str) -> Result<String, String> {
    // 统一走 builtin::resolve_within_roots：
    // lexical normalize 消解 `..` + 已存在祖先 canonicalize（防 junction/短名/符号链接逃逸）
    // 传 false 保持原语义：只允许工作目录，不放行 data_root(home/)
    crate::tools::builtin::resolve_within_roots(path, false)
        .map(|p| p.to_string_lossy().to_string())
}

/// 确保目标文件的父目录存在（与 `write_file` 的行为一致）
///
/// 必须在 `check_workspace` **之后**调用：先做边界校验，建目录不会放宽工作目录限制。
async fn ensure_parent_dir(path: &str) -> Result<(), crate::tools::ToolError> {
    let parent = match std::path::Path::new(path).parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => return Ok(()),
    };
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(crate::tools::ToolError::Io)
}

// ---- 测试辅助：确定落在允许根内的临时目录 ----

#[cfg(test)]
use workspace_test_util::test_workspace_dir;

#[cfg(test)]
mod workspace_test_util {
    use crate::tools::builtin::GLOBAL_WORKSPACE;

    /// 返回一个**确定落在允许根内**的临时目录（`include_data_root=false` 语义）。
    ///
    /// `check_workspace` 走 `resolve_within_roots(path, false)`，其允许根**只有**
    /// `GLOBAL_WORKSPACE`。早期测试直接在 cwd 下建临时目录、且从不初始化该全局量，
    /// 一旦其它模块（如 dispatcher / builtin 的用例）抢先把它设成别处，本模块的
    /// roundtrip 测试就被边界校验拒绝 —— 表现即「单独跑全过、混在全量跑必挂」。
    ///
    /// 处理：未初始化时显式 `set_workspace(cwd)`（幂等）；然后**一律以全局量当前值
    /// 为基址**（它就是边界校验的准绳，用它建临时目录必然合法），目录不存在则创建。
    /// cwd 仅作全局量缺失时的兜底。
    pub(super) fn test_workspace_dir() -> std::io::Result<tempfile::TempDir> {
        let cwd = std::env::current_dir()?;
        if GLOBAL_WORKSPACE.get().is_none() {
            let _ = crate::tools::set_workspace(cwd.to_string_lossy().to_string());
        }
        let base = match GLOBAL_WORKSPACE.get() {
            Some(ws) => std::path::PathBuf::from(ws),
            None => cwd,
        };
        if !base.exists() {
            std::fs::create_dir_all(&base)?;
        }
        tempfile::tempdir_in(base)
    }
}
