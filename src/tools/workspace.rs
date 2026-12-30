//! 工作目录边界校验（workspace 解析、allowed/canonical roots）

use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// 工作目录边界校验
// ---------------------------------------------------------------------------

/// 纯字符串的 lexical normalize：消解 `.` 与 `..`，不触碰文件系统
///
/// 用于校验**尚不存在**的目标路径（写文件时常见），此时无法 canonicalize。
pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;

    // 保留 Windows 盘符 / UNC 前缀与根分隔符
    //（注意：Prefix 与 RootDir 是两个独立 component，只 push Prefix 会丢掉 `\`
    //  导致 `C:/ws/src` 被拼成 `C:ws\src` —— 相对当前盘的路径）
    let mut root = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => root.push(std::path::MAIN_SEPARATOR.to_string()),
            _ => break,
        }
    }
    let mut segments: Vec<std::ffi::OsString> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            // `..` 只在已有段时回退，不可弹到根之上（弹掉即视为越界）
            Component::ParentDir => {
                segments.pop();
            }
            Component::Normal(seg) => segments.push(seg.to_os_string()),
        }
    }
    let mut out = root;
    for seg in segments {
        out.push(seg);
    }
    out
}

/// 大小写与分隔符无关的「是否位于 base 之内」判断
///
/// 不用 `Path::starts_with`：它在 Windows 上大小写敏感，且 `E:\lab` 会被
/// `E:\lab2` 误判为子路径。
pub(crate) fn path_within(base: &Path, target: &Path) -> bool {
    let b = base.to_string_lossy().replace('\\', "/").to_lowercase();
    let t = target.to_string_lossy().replace('\\', "/").to_lowercase();
    let b = b.trim_end_matches('/').to_string();
    t == b || t.starts_with(&format!("{b}/"))
}

/// 当前会话工作区：task-local 会话作用域优先，回退启动期全局默认
///
/// 多会话并发（ACP 多 cwd / 网关多用户）时，每个 dispatcher 子任务
/// 绑定自己的作用域；未绑定作用域的旧路径继续使用 `GLOBAL_WORKSPACE`。
pub fn current_workspace() -> Option<String> {
    crate::core::current_workspace().or_else(|| GLOBAL_WORKSPACE.get().cloned())
}

/// 归一化工作区路径：相对路径拼 cwd，统一正斜杠
pub fn normalize_workspace(path: String) -> String {
    let ws_abs = if Path::new(&path).is_absolute() {
        path
    } else {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        format!(
            "{}/{}",
            cwd.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    };
    ws_abs.replace('\\', "/")
}

/// 当前允许 Agent 读写的根目录：工作目录 + 可移动模式的 data_root(home/)
///
/// 放行 data_root 是因为知识库落盘资料（sources/）、图谱、bento 等属于应用自有数据。
/// `include_data_root=false` 时只返回工作目录 —— 写类工具（write_file / office）
/// 沿用原有的更严边界，不因本次修复被意外放宽。
pub(crate) fn allowed_roots(include_data_root: bool) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(ws) = current_workspace() {
        roots.push(lexical_normalize(Path::new(&ws)));
    }
    if include_data_root {
        roots.push(lexical_normalize(
            crate::core::PathManager::detect().data_root(),
        ));
    }
    roots
}

/// 根目录的 canonical 形式
///
/// 根目录自身可能是 junction / 符号链接（Windows 上工作区常经 subst 或链接指向别处），
/// 目标路径 canonicalize 后得到的是**真实路径**，若拿真实路径去比对 lexical 形式的根目录
/// 会误判越界。因此两侧都必须归一到同一空间再比较。
pub(crate) fn canonical_roots(include_data_root: bool) -> Vec<PathBuf> {
    allowed_roots(include_data_root)
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .collect()
}

/// 将用户/模型给出的路径解析为「确认落在允许根目录内」的绝对路径
///
/// 双重校验（对应 `wasm_host_functions::is_path_allowed` 的思路，但覆盖尚不存在的目标）：
/// 1. **lexical normalize** 消解 `..` —— 拦住 `<ws>/../../etc/passwd` 这类纯字符串穿越；
/// 2. **canonicalize 已存在的最深祖先** —— 拦住 Windows junction、8.3 短名、符号链接
///    指向根目录之外的情况。
///
/// 早期实现只做字符串 `starts_with` 检查、却用未规范化的原始路径实际读盘，
/// 存在可复现的路径逃逸。
pub fn resolve_within_workspace(path: &str) -> Result<PathBuf, String> {
    resolve_within_roots(path, true)
}

/// 同 [`resolve_within_workspace`]，但可选择是否放行 data_root(home/)
///
/// 写类工具（write_file / office / liteparse）历史上只允许工作目录，
/// 传 `include_data_root = false` 以保持该边界，不因本次修复被放宽。
pub fn resolve_within_roots(path: &str, include_data_root: bool) -> Result<PathBuf, String> {
    let roots = allowed_roots(include_data_root);
    if roots.is_empty() {
        return Err("工作目录未初始化，无法校验路径边界".into());
    }

    let raw = Path::new(path);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        let ws = match current_workspace() {
            Some(ws) => ws,
            None => return Err("工作目录未初始化，无法校验路径边界".into()),
        };
        Path::new(&ws).join(raw)
    };
    let resolved = lexical_normalize(&abs);

    if !roots.iter().any(|r| path_within(r, &resolved)) {
        return Err(format!("⛔ 安全策略: 路径 '{path}' 超出允许的工作目录范围"));
    }

    // 目标或其最深祖先若真实存在，再做一次 canonicalize 校验（防链接逃逸）
    let canon_roots = canonical_roots(include_data_root);
    let mut probe = resolved.clone();
    loop {
        if let Ok(real) = probe.canonicalize() {
            let ok = roots.iter().any(|r| path_within(r, &real))
                || canon_roots.iter().any(|r| path_within(r, &real));
            if !ok {
                return Err(format!(
                    "⛔ 安全策略: 路径 '{path}' 经链接解析后超出允许的工作目录范围"
                ));
            }
            break;
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }

    Ok(resolved)
}

/// 进程级默认工作目录（启动时由 main/init 设置）
///
/// 入参为空字符串时自动取 `std::env::current_dir()` 作为默认值，
/// 确保 GLOBAL_WORKSPACE 始终有值，避免边界检查静默跳过。
/// D26 P2 起仅作无会话作用域时的回退；会话内以 task-local 作用域优先。
pub static GLOBAL_WORKSPACE: OnceLock<String> = OnceLock::new();

/// 设置全局工作目录（启动时由 main.rs / gateway 调用）
///
/// 返回实际使用的工作目录路径（归一化为正斜杠）。
pub fn set_workspace(path: String) -> String {
    let ws = if path.is_empty() {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string());
        tracing::info!("工作目录未配置，默认使用当前目录: {cwd}");
        cwd
    } else {
        path
    };
    // 相对路径解析为绝对路径（拼接 cwd，确保绝对路径检查不会误拒）
    let normalized = normalize_workspace(ws);
    let _ = GLOBAL_WORKSPACE.set(normalized.clone());
    normalized
}
