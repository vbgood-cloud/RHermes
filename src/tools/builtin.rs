//! RHermes 内置工具实现
//!
//! 每个工具都实现了 `Tool` trait，并声明 `parallel_safe` 标志。

use rusqlite::OptionalExtension;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

use walkdir::WalkDir;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use crate::mcp::McpAdapterManager;
use crate::tools::search::bing::BingEngine;
use crate::tools::search::duckduckgo::DuckDuckGoEngine;
use crate::tools::search::{MultiEngineSearcher, SearchCache};
use crate::tools::{ParamDef, ParamType, Tool, ToolError, get_optional_string, get_string_arg};

// ---------------------------------------------------------------------------
// 安全常量与检查函数
// ---------------------------------------------------------------------------

/// 危险命令模式 — 大小写不敏感匹配
/// 危险命令模式 — 大小写不敏感匹配（增强型黑名单 v2）
const DANGEROUS_PATTERNS: &[&str] = &[
    // ---- 删除与格式化 ----
    "rm -rf",
    "rm -r /",
    "rm -rf /",
    "rm -rf ~",
    "del /s /q c:",
    "del /s /q d:",
    "del /s /q e:",
    "del /s /q f:",
    "del /s /q a:",
    "del /s /q b:",
    "rmdir /s /q",
    "format ",
    "mkfs.",
    "dd if=",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "net user",
    "net localgroup",
    "passwd",
    "chmod -r 777 /",
    "chown -r",
    "attrib +h",
    "icacls /grant",
    "curl | sh",
    "curl | bash",
    "wget | sh",
    "wget | bash",
    "powershell -enc",
    "powershell -encodedcommand",
    "pwsh -enc",
    "taskkill /f",
    "kill -9 1",
    "reg delete",
    "reg add",
    "sc delete",
    "net stop",
    "crontab -r",
    "cipher /w",
    "wbadmin",
    "diskpart",
    "bcdedit",
    "vssadmin",
    "mklink",
    "> /etc/passwd",
    "> /etc/shadow",
    "> /dev/",
];

/// 命令链危险子命令模式 — 在管道/分号/链式操作中检测
const DANGEROUS_CHAIN_PATTERNS: &[&str] = &[
    "rm -rf",
    "rm -r ",
    "del /s /q",
    "rmdir /s /q",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "net user",
    "net localgroup",
    "passwd",
    "chmod 777",
    "chown -r",
    "format ",
    "mkfs.",
    "dd if=",
    "powershell -enc",
    "powershell -encodedcommand",
    "pwsh -enc",
    "reg delete",
    "reg add",
    "taskkill /f",
    "kill -9",
    "cipher /w",
    "diskpart",
    "bcdedit",
    "vssadmin",
];

/// 按命令分隔符切分成子命令
///
/// 覆盖 `&` / `&&` / `||` / `|` / `;` 与换行；每段去掉首尾空白和成对引号。
fn split_subcommands(cmd: &str) -> Vec<String> {
    cmd.split(['\n', '\r', ';', '|', '&'])
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

/// 单个子命令的匹配形式：小写 + 空格归一化
fn normalize_segment(segment: &str) -> String {
    normalize_spaces(&segment.to_lowercase())
}

/// 检查命令是否匹配危险模式
///
/// 先按分隔符切成子命令，再对每段做空格归一化匹配，避免
/// 「前缀看起来无害、后半段是危险命令」的写法漏判。
fn is_dangerous_command(cmd: &str) -> Option<&'static str> {
    for segment in split_subcommands(cmd) {
        let lower = normalize_segment(&segment);
        for pattern in DANGEROUS_PATTERNS {
            if lower.contains(&pattern.to_lowercase()) {
                return Some(pattern);
            }
        }
    }
    None
}

/// 检查子命令是否匹配命令链危险模式（同样切分 + 空格归一化）
fn is_dangerous_command_chain(cmd: &str) -> Option<&'static str> {
    for segment in split_subcommands(cmd) {
        let lower = normalize_segment(&segment);
        for pattern in DANGEROUS_CHAIN_PATTERNS {
            if lower.contains(&pattern.to_lowercase()) {
                return Some(pattern);
            }
        }
    }
    None
}

/// 白名单精确匹配：取首个词的命令名（去掉路径与扩展名）与白名单逐项比较
///
/// 不使用前缀匹配 —— 否则白名单里的 `git` 会连带放行 `gitx` 等无关命令。
fn command_allowed_by_whitelist(command: &str, allowed: &[String]) -> bool {
    let first_word = command.split_whitespace().next().unwrap_or("");
    let name = std::path::Path::new(first_word)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(first_word);
    allowed
        .iter()
        .any(|prefix| name == prefix.as_str() || first_word == prefix.as_str())
}

/// 检测命令是否引用了实际存在的受保护文件（配置/密钥）
///
/// 三重过滤，避免误报：
/// 1. token 必须是**路径形式**（含 `/` 或 `\`）—— `echo .env` 这类纯字面量不算；
/// 2. 含通配符/变量（`*`、`?`、`$`、`%`）的 token 跳过 —— `ls *.env`、`cat $FILE` 不算；
/// 3. 归一化后必须**确实存在**，才判定为读取密钥文件。
fn command_reads_protected_file(command: &str) -> Option<String> {
    let bases: Vec<std::path::PathBuf> = {
        let mut v = Vec::new();
        if let Ok(dir) = std::env::current_dir() {
            v.push(dir);
        }
        let pm = crate::core::PathManager::detect();
        v.push(pm.exe_dir().to_path_buf());
        v.push(pm.data_root().to_path_buf());
        v
    };

    for token in command.split(|c: char| {
        c.is_whitespace() || matches!(c, '\'' | '"' | '|' | '&' | ';' | '<' | '>' | '(' | ')')
    }) {
        let token = token.trim();
        if token.is_empty()
            || token.contains(['*', '?', '[', ']', '$', '%', '='])
            || (!token.contains('/') && !token.contains('\\'))
        {
            continue;
        }
        if !is_protected_path(token) {
            continue;
        }
        let path = std::path::Path::new(token);
        if path.is_absolute() {
            if path.is_file() {
                return Some(token.to_string());
            }
            continue;
        }
        if bases.iter().any(|base| base.join(path).is_file()) {
            return Some(token.to_string());
        }
    }
    None
}

/// run_command 统一安全检查（内置工具与 ACP 终端代理共用）
///
/// 顺序：危险模式 → 命令链/Shell 元字符 → 受保护文件引用 → 白名单。
/// 返回 `Err(拦截文案)` 时调用方必须拒绝执行，文案直接回给模型。
pub(crate) fn check_command_security(command: &str) -> Result<(), String> {
    if let Some(pattern) = is_dangerous_command(command) {
        tracing::warn!("⛔ 拦截危险命令: 匹配 '{pattern}' → {command}");
        return Err(format!(
            "⛔ 安全策略: 命令被拦截（匹配危险模式 '{pattern}'）。如确需执行请联系管理员。"
        ));
    }
    if let Some(pattern) = is_shell_meta_dangerous(command) {
        tracing::warn!("⛔ 拦截命令链危险: 匹配 '{}': {command}", pattern);
        return Err(format!(
            "⛔ 安全策略: 命令被拦截（检测到命令链/Shell元字符危险嵌套 '{}'）。如确需执行请联系管理员。",
            pattern
        ));
    }
    if let Some(hit) = command_reads_protected_file(command) {
        tracing::warn!("⛔ 拦截受保护文件访问: {hit} → {command}");
        return Err("⛔ 安全策略: 不允许读取密钥文件".to_string());
    }
    if let Some(cfg) = GLOBAL_CONFIG.get() {
        if !cfg.agent.command_allowed_prefixes.is_empty()
            && !command_allowed_by_whitelist(command, &cfg.agent.command_allowed_prefixes)
        {
            tracing::warn!(
                "⛔ 命令不在白名单中: {command} (允许: {:?})",
                cfg.agent.command_allowed_prefixes
            );
            if cfg.agent.command_require_confirm {
                return Err(format!(
                    "⛔ 命令「{command}」不在允许列表中，如需执行请联系管理员添加白名单"
                ));
            }
            tracing::warn!("⚠ 命令不在白名单但已放行（command_require_confirm=false）");
        }
    }
    Ok(())
}

/// 空格归一化：连续的空白字符（空格/tab）折叠为单个空格
fn normalize_spaces(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut prev_was_space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_was_space {
                result.push(' ');
                prev_was_space = true;
            }
        } else {
            result.push(ch);
            prev_was_space = false;
        }
    }
    result
}

/// 提取 $(...) 子 Shell 中的命令内容（简单实现，不处理嵌套）
fn extract_subshell_content(cmd: &str) -> Option<String> {
    if let Some(start) = cmd.find("$(") {
        let rest = &cmd[start + 2..];
        if let Some(end) = rest.find(')') {
            return Some(rest[..end].to_string());
        }
    }
    None
}

/// 检测命令链 / Shell 元字符中的危险嵌套
///
/// 防止通过管道、分号、&&、||、命令替换等方式绕过黑名单。
/// 例: `echo hello && rm -rf /` 或 `powershell -enc base64payload`
/// 不会误杀正常命令如 `echo hello && echo world`。
fn is_shell_meta_dangerous(cmd: &str) -> Option<&'static str> {
    let lower = cmd.to_lowercase();

    // 1. 检测命令替换: $(...) —— 提取子命令并递归检查
    if lower.contains("$(") {
        if let Some(content) = extract_subshell_content(cmd) {
            if let Some(pattern) = is_dangerous_command(&content) {
                return Some(pattern);
            }
            if let Some(pattern) = is_dangerous_command_chain(&content) {
                return Some(pattern);
            }
        }
    }

    // 2. 检测反引号命令替换（简单但有效的启发式）
    if lower.contains('`') {
        return Some("反引号命令替换");
    }

    // 3. 检测管道 (|) 后的危险子命令
    if let Some(after_pipe) = lower.split('|').nth(1) {
        let trimmed = after_pipe.trim_start();
        if let Some(pattern) = is_dangerous_command_chain(trimmed) {
            return Some(pattern);
        }
    }

    // 4. 检测分号 (;) 分割后的危险子命令
    for part in lower.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(pattern) = is_dangerous_command_chain(trimmed) {
            return Some(pattern);
        }
    }

    // 5. 检测 && 后的危险子命令
    for part in lower.split("&&") {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(pattern) = is_dangerous_command_chain(trimmed) {
            return Some(pattern);
        }
    }

    // 6. 检测 || 后的危险子命令
    for part in lower.split("||") {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(pattern) = is_dangerous_command_chain(trimmed) {
            return Some(pattern);
        }
    }

    // 7. 检测 cmd /c、bash -c、sh -c 包装的危险命令
    for wrapper in &["cmd /c ", "cmd /c\t", "bash -c ", "sh -c "] {
        if lower.contains(wrapper) {
            let idx = lower.find(wrapper).unwrap();
            let sub_cmd = &lower[idx + wrapper.len()..];
            let sub_cmd = sub_cmd.trim_start_matches('"').trim_start_matches('\'');
            if let Some(pattern) = is_dangerous_command(sub_cmd) {
                return Some(pattern);
            }
            if let Some(pattern) = is_dangerous_command_chain(sub_cmd) {
                return Some(pattern);
            }
        }
    }

    // 8. 检测 base64 解码管道执行
    if lower.contains("base64") && (lower.contains(" | bash") || lower.contains(" | sh")) {
        return Some("base64管道执行");
    }

    None
}

// ---------------------------------------------------------------------------
// 全局 MCP 管理器（用于优雅关闭）
// ---------------------------------------------------------------------------

/// MCP 连接管理器全局实例，确保在进程退出前关闭所有 MCP 连接
static GLOBAL_MCP_MANAGER: OnceLock<McpAdapterManager> = OnceLock::new();

/// 受保护文件 — Agent 不可覆盖
const PROTECTED_FILES: &[&str] = &[
    "config.toml",
    ".env",
    "config.yaml",
    "config.json",
    "credentials.json",
    "secrets.toml",
    "secrets.env",
    ".ssh/id_rsa",
    ".ssh/id_ed25519",
    ".ssh/authorized_keys",
    "/etc/passwd",
    "/etc/shadow",
    "/etc/hosts",
];

/// 检查路径是否指向受保护文件
///
/// 匹配规则（先归一化正斜杠 + 小写）：
/// - 以 `/<protected>` 结尾  → 匹配（如 `a/.env` → 匹配 `.env`）
/// - 以 `/<protected>` 结尾  → 匹配（如 `a/etc/passwd` → 匹配 `/etc/passwd`）
/// - 整个路径就是 protected → 匹配（如 `.env`）
///
/// 不使用 `contains()` 避免误报（如 `config.toml.bak` 被错判为 `config.toml`）。
fn is_protected_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/").to_lowercase();
    PROTECTED_FILES.iter().any(|p| {
        let p = p.to_lowercase();
        normalized == p || normalized.ends_with(&format!("/{p}"))
    })
}

// ---------------------------------------------------------------------------
// 工作目录边界校验
// ---------------------------------------------------------------------------

/// 纯字符串的 lexical normalize：消解 `.` 与 `..`，不触碰文件系统
///
/// 用于校验**尚不存在**的目标路径（写文件时常见），此时无法 canonicalize。
fn lexical_normalize(path: &Path) -> PathBuf {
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
fn path_within(base: &Path, target: &Path) -> bool {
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
fn allowed_roots(include_data_root: bool) -> Vec<PathBuf> {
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
fn canonical_roots(include_data_root: bool) -> Vec<PathBuf> {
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
        let ws = current_workspace().expect("allowed_roots 非空");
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

// ---------------------------------------------------------------------------
// read_file — 并行安全
// ---------------------------------------------------------------------------

/// 解析 range 参数，格式 "start-end"（行号从 1 开始）
/// 返回 Some((start, end)) 或 None（格式无效）
fn parse_range(range: &str) -> Option<(usize, usize)> {
    let (s, e) = range.split_once('-')?;
    let start: usize = s.trim().parse().ok()?;
    let end: usize = e.trim().parse().ok()?;
    if start == 0 || end == 0 || start > end {
        return None;
    }
    Some((start, end))
}

pub struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> String {
        "read_file".into()
    }
    fn description(&self) -> String {
        "读取文件内容，可指定行范围（head/tail/range）".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("path", ParamType::String, "文件路径"),
            ParamDef::optional("head", ParamType::Integer, "只返回前 N 行"),
            ParamDef::optional("tail", ParamType::Integer, "只返回后 N 行"),
            ParamDef::optional("range", ParamType::String, "行范围如 \"50-100\""),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let raw_path = get_string_arg(&args, "path")?;

        // 安全检查: 工作目录边界（读取也需限制）
        // 额外放行 data_root（home/）——知识库落盘资料（sources/）、图谱、bento 等应用自有数据
        // 统一走 resolve_within_workspace：lexical normalize 消解 `..` + 祖先 canonicalize，
        // 杜绝 `<ws>/../../secret` 这类字符串穿越
        let path = resolve_within_workspace(&raw_path)
            .map_err(ToolError::ExecutionFailed)?
            .to_string_lossy()
            .to_string();
        if is_protected_path(&path) {
            return Err(ToolError::ExecutionFailed(format!(
                "⛔ 路径 '{path}' 是受保护文件，不可 Agent 读取"
            )));
        }

        let content = tokio::fs::read_to_string(&path)
            .await
            .map_err(ToolError::Io)?;

        let head = args.get("head").and_then(|v| v.as_u64());
        let tail = args.get("tail").and_then(|v| v.as_u64());
        let range = args.get("range").and_then(|v| v.as_str());

        let result = if let Some(n) = head {
            content
                .lines()
                .take(n as usize)
                .collect::<Vec<_>>()
                .join("\n")
        } else if let Some(n) = tail {
            let lines: Vec<&str> = content.lines().collect();
            let len = lines.len();
            lines[len.saturating_sub(n as usize)..].join("\n")
        } else if let Some(range_str) = range {
            // 解析 range 参数，格式如 "50-100"
            if let Some((start, end)) = parse_range(range_str) {
                let lines: Vec<&str> = content.lines().collect();
                let total = lines.len();
                let s = start.saturating_sub(1).min(total);
                let e = end.min(total).max(s);
                lines[s..e].join("\n")
            } else {
                return Err(ToolError::InvalidParam(format!(
                    "无效的 range 格式: '{range_str}'，期望如 '50-100'"
                )));
            }
        } else {
            content
        };

        Ok(format!("[{path}] ({} 字节)\n{result}", result.len()))
    }
}

/// 将 glob 模式转换为编译后的正则表达式
fn glob_to_regex(glob: &str) -> Result<Regex, String> {
    let mut re_str = String::with_capacity(glob.len() + 4);
    re_str.push('^');
    for ch in glob.chars() {
        match ch {
            '*' => re_str.push_str(".*"),
            '?' => re_str.push('.'),
            '.' => re_str.push_str("\\."),
            '\\' => re_str.push_str("\\\\"),
            '/' => re_str.push('/'),
            c if c.is_ascii_punctuation() && c != '_' && c != '|' => {
                re_str.push('\\');
                re_str.push(c);
            }
            c => re_str.push(c),
        }
    }
    re_str.push('$');
    Regex::new(&re_str).map_err(|e| format!("glob 模式无效: {e}"))
}

// ---------------------------------------------------------------------------
// search_content — 并行安全（基于 ripgrep 库）
// ---------------------------------------------------------------------------

use grep_regex::RegexMatcher;
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::WalkBuilder;

pub struct SearchContent;

/// search_content 的结果接收器
///
/// 便捷的 `sinks::UTF8` 会忽略上下文行（该 sink 明确丢弃 context/context_break），
/// 使得 `context_lines` 参数形同虚设；这里直接实现 `Sink`：
/// 命中行 `路径:行号:内容`，上下文行 `路径-行号-内容`，非连续片段之间输出 `--`
/// （与 ripgrep 一致）。`max_matches` 只统计命中行。
struct ContentSink<'a> {
    results: &'a mut Vec<String>,
    /// 命中行总数（跨文件累计）
    matches: &'a mut usize,
    max_matches: usize,
    path: &'a str,
    with_context: bool,
}

impl ContentSink<'_> {
    fn push_line(&mut self, sep: char, line_number: Option<u64>, bytes: &[u8]) {
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        while text.ends_with('\n') || text.ends_with('\r') {
            text.pop();
        }
        let lnum = line_number.unwrap_or(0);
        self.results
            .push(format!("{}{sep}{lnum}{sep}{text}", self.path));
    }
}

impl Sink for ContentSink<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        // 已达上限：再遇到命中即停止（本条及之前命中行的下文已输出）
        if *self.matches >= self.max_matches {
            return Ok(false);
        }
        *self.matches += 1;
        self.push_line(':', mat.line_number(), mat.bytes());
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        ctx: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        self.push_line('-', ctx.line_number(), ctx.bytes());
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        if self.with_context && !self.results.is_empty() {
            self.results.push("--".to_string());
        }
        Ok(true)
    }
}

#[async_trait]
impl Tool for SearchContent {
    fn name(&self) -> String {
        "search_content".into()
    }
    fn description(&self) -> String {
        "在文件中搜索文本模式，返回匹配的文件:行号（基于 ripgrep）".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("pattern", ParamType::String, "搜索模式（支持正则）"),
            ParamDef::optional("path", ParamType::String, "搜索目录（默认项目根）"),
            ParamDef::optional("glob", ParamType::String, "文件名过滤"),
            ParamDef::optional(
                "context_lines",
                ParamType::Integer,
                "上下文行数（默认 0，最大 3）",
            ),
            ParamDef::optional(
                "max_results",
                ParamType::Integer,
                "最大结果数（默认 200，最大 1000）",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let pattern = get_string_arg(&args, "pattern")?;
        let search_path = get_optional_string(&args, "path").unwrap_or_else(|| ".".into());
        // 统一走边界校验：lexical normalize 消解 `..` + 祖先 canonicalize，
        // 并用 `path_within` 做按路径段比较（避免 `ws` / `ws2` 前缀误放行）。
        let resolved_search_path = resolve_within_roots(&search_path, false)
            .map_err(ToolError::ExecutionFailed)?
            .to_string_lossy()
            .to_string();
        let glob_filter = get_optional_string(&args, "glob");
        // 预编译 glob 正则（避免遍历时每个文件重复编译）
        let glob_re = match &glob_filter {
            Some(g) => Some(glob_to_regex(g).map_err(|e| ToolError::InvalidParam(e))?),
            None => None,
        };
        let context_lines = args
            .get("context_lines")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            .min(3) as usize;
        let max_results = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(200)
            .min(1000) as usize;

        // spawn_blocking：grep-searcher 是同步 API
        let result = tokio::task::spawn_blocking(move || {
            let matcher = RegexMatcher::new(&pattern).map_err(|e| format!("正则无效: {e}"))?;

            let mut builder = SearcherBuilder::new();
            builder.line_number(true);
            if context_lines > 0 {
                builder.before_context(context_lines);
                builder.after_context(context_lines);
            }
            let mut searcher = builder.build();

            let mut results: Vec<String> = Vec::new();
            // 命中行计数（max_results 只统计命中行；上下文行不占额度）
            let mut matches = 0usize;
            let path = std::path::Path::new(&resolved_search_path);

            if path.is_file() {
                let display = path.display().to_string();
                let sink = ContentSink {
                    results: &mut results,
                    matches: &mut matches,
                    max_matches: max_results,
                    path: &display,
                    with_context: context_lines > 0,
                };
                searcher
                    .search_path(&matcher, path, sink)
                    .map_err(|e| format!("搜索失败: {e}"))?;
            } else {
                let walk = WalkBuilder::new(path)
                    .hidden(false)
                    .git_ignore(true)
                    .build();
                use ignore::DirEntry;
                for entry in walk.filter_map(|e: Result<DirEntry, ignore::Error>| e.ok()) {
                    if matches >= max_results {
                        break;
                    }
                    let file_path = entry.path().to_path_buf();
                    if let Some(ref gre) = glob_re {
                        let name = file_path.to_string_lossy();
                        if !glob_matches(gre, &name) {
                            continue;
                        }
                    }
                    let display = file_path.display().to_string();
                    let sink = ContentSink {
                        results: &mut results,
                        matches: &mut matches,
                        max_matches: max_results,
                        path: &display,
                        with_context: context_lines > 0,
                    };
                    let _ = searcher.search_path(&matcher, &file_path, sink);
                }
            }

            if matches == 0 {
                Ok(format!("未找到匹配 \"{pattern}\" 的内容"))
            } else {
                Ok(format!(
                    "找到 {} 处匹配:\n{}",
                    matches,
                    results.join("\n")
                ))
            }
        })
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("搜索线程崩溃: {e}")))?
        .map_err(|e| ToolError::ExecutionFailed(e))?;

        Ok(result)
    }
}

/// 使用 glob 模式过滤文件路径（用于 search_content 遍历）
fn glob_matches(glob_re: &Regex, file_rel_path: &str) -> bool {
    let name = file_rel_path.replace('\\', "/");
    glob_re.is_match(&name)
}

// ---------------------------------------------------------------------------
// read_pdf — 并行安全
// ---------------------------------------------------------------------------

/// 全局显示配置（由 main.rs 设置，供 read_pdf 读取预览上限）
static GLOBAL_DISPLAY_CONFIG: OnceLock<crate::core::DisplayConfig> = OnceLock::new();

/// 设置全局显示配置
pub fn set_display_config(cfg: crate::core::DisplayConfig) {
    let _ = GLOBAL_DISPLAY_CONFIG.set(cfg);
}

pub struct ReadPdf;

#[async_trait]
impl Tool for ReadPdf {
    fn name(&self) -> String {
        "read_pdf".into()
    }
    fn description(&self) -> String {
        "仅提取 PDF 文字层（无 OCR、不还原版式）；文本型 PDF 需要纯文本时首选。扫描件/图片型/需要版式或截图请用 parse_document / screenshot_document。".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::required(
            "path",
            ParamType::String,
            "PDF 文件路径",
        )]
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let raw_path = get_string_arg(&args, "path")?;

        // 安全检查: 与 read_file 同一口径（工作目录 + data_root），相对路径按工作目录解析
        let path = resolve_within_workspace(&raw_path)
            .map_err(ToolError::ExecutionFailed)?
            .to_string_lossy()
            .to_string();
        if is_protected_path(&path) {
            return Err(ToolError::ExecutionFailed(format!(
                "⛔ 路径 '{path}' 是受保护文件，不可 Agent 读取"
            )));
        }

        let start = std::time::Instant::now();

        let max_chars = GLOBAL_DISPLAY_CONFIG
            .get()
            .map(|c| c.read_pdf_max_chars)
            .unwrap_or(30000);

        // spawn_blocking：pdf-extract 是同步 API
        let text = tokio::task::spawn_blocking(move || {
            pdf_extract::extract_text(&path).map_err(|e| format!("读取 PDF 失败: {e}"))
        })
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("PDF 线程崩溃: {e}")))?
        .map_err(|e| ToolError::ExecutionFailed(e))?;

        let elapsed = start.elapsed();
        let total_chars = text.chars().count();
        let show_chars = total_chars.min(max_chars);
        let preview: String = text.chars().take(show_chars).collect();
        let truncated = if total_chars > show_chars {
            format!("（截断，共 {total_chars} 字符）")
        } else {
            String::new()
        };
        Ok(format!(
            "📄 PDF (显示 {show_chars}/{total_chars} 字符，耗时 {:.1}s){truncated}:\n{preview}",
            elapsed.as_secs_f64()
        ))
    }
}

// ---------------------------------------------------------------------------
// glob — 并行安全
// ---------------------------------------------------------------------------

pub struct Glob;

#[async_trait]
impl Tool for Glob {
    fn name(&self) -> String {
        "glob".into()
    }
    fn description(&self) -> String {
        "按 glob 模式列出文件".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("pattern", ParamType::String, "glob 模式如 '**/*.rs'"),
            ParamDef::optional("path", ParamType::String, "搜索目录"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let pattern = get_string_arg(&args, "pattern")?;
        let root = get_optional_string(&args, "path").unwrap_or_else(|| ".".into());
        // 同 search_content：lexical normalize + 祖先 canonicalize + 路径段比较
        let ar = resolve_within_roots(&root, false)
            .map_err(ToolError::ExecutionFailed)?
            .to_string_lossy()
            .to_string();

        // Convert glob pattern to regex
        let re = glob_to_regex(&pattern).map_err(|e| ToolError::ExecutionFailed(e))?;

        const MAX_RESULTS: usize = 500;

        let result = tokio::task::spawn_blocking(move || {
            // 用已解析的绝对路径遍历（`root` 可能是 "."，依赖进程 cwd 会
            // 在会话作用域与进程目录不一致时搜错地方）
            let root_path = std::path::Path::new(&ar);
            let mut files: Vec<String> = Vec::new();

            if root_path.is_file() {
                let name = root_path.to_string_lossy();
                if re.is_match(&name.replace('\\', "/")) {
                    files.push(name.to_string());
                }
            } else {
                for entry in WalkDir::new(root_path)
                    .follow_links(false)
                    .into_iter()
                    .filter_map(|e| e.ok())
                {
                    if files.len() >= MAX_RESULTS {
                        break;
                    }
                    let path = entry.path();
                    if path.is_file() {
                        let name = path.to_string_lossy();
                        // glob 模式用 `/` 书写；Windows 的 to_string_lossy 是 `\`，
                        // 不归一会导致 `**/*.txt` 永远匹配不到。
                        if re.is_match(&name.replace('\\', "/")) {
                            files.push(name.to_string());
                        }
                    }
                }
            }

            if files.is_empty() {
                format!("No files matching \"{}\" found", pattern)
            } else {
                format!("Found {} files:\n{}", files.len(), files.join("\n"))
            }
        })
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("glob thread crashed: {e}")))?;

        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// write_file — 非并行安全（副作用）
// ---------------------------------------------------------------------------

pub struct WriteFile;

#[async_trait]
impl Tool for WriteFile {
    fn name(&self) -> String {
        "write_file".into()
    }
    fn description(&self) -> String {
        "写入文件（创建或覆盖）".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("path", ParamType::String, "文件路径"),
            ParamDef::required("content", ParamType::String, "文件内容"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let raw_path = get_string_arg(&args, "path")?;

        // 安全检查: 配置文件保护
        if is_protected_path(&raw_path) {
            tracing::warn!("⛔ 写保护: 拒绝写入受保护文件 {raw_path}");
            return Err(ToolError::ExecutionFailed(format!(
                "⛔ 安全策略: 路径 '{raw_path}' 是受保护文件（配置/密钥/系统文件），不可通过 Agent 修改。"
            )));
        }

        // 安全检查: 工作目录边界（lexical normalize + 祖先 canonicalize）
        // 写类工具沿用原有更严边界：只允许工作目录，不放行 data_root(home/)
        let path = resolve_within_roots(&raw_path, false)
            .map_err(ToolError::ExecutionFailed)?
            .to_string_lossy()
            .to_string();

        let content = get_string_arg(&args, "content")?;

        // 确保父目录存在
        if let Some(parent) = Path::new(&path).parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(ToolError::Io)?;
        }

        // 原子写入：先写 tmp 文件再 rename，避免崩溃时产生损坏文件
        let tmp_path = format!("{path}.write_file.tmp");
        tokio::fs::write(&tmp_path, &content)
            .await
            .map_err(ToolError::Io)?;
        tokio::fs::rename(&tmp_path, &path).await.map_err(|e| {
            // rename 失败时尽力清理 tmp 文件
            let _ = std::fs::remove_file(&tmp_path);
            ToolError::Io(e)
        })?;

        Ok(format!("已写入 {} ({} 字节)", path, content.len()))
    }
}

// ---------------------------------------------------------------------------
// run_command — 非并行安全（副作用）
// ---------------------------------------------------------------------------

pub struct RunCommand {
    proxy_url: Option<String>,
}

impl RunCommand {
    pub fn new(proxy_url: Option<String>) -> Self {
        Self { proxy_url }
    }
}

#[async_trait]
impl Tool for RunCommand {
    fn name(&self) -> String {
        "run_command".into()
    }
    fn description(&self) -> String {
        "在 shell 中执行命令".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required(
                "command",
                ParamType::String,
                "要执行的命令（Windows 用 cmd，其他用 sh）",
            ),
            ParamDef::optional("timeout", ParamType::Integer, "超时秒数（默认 60）"),
            ParamDef::optional("cwd", ParamType::String, "工作目录（默认当前目录）"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let command = get_string_arg(&args, "command")?;

        // 安全检查：危险模式 → 命令链/元字符 → 受保护文件 → 白名单
        if let Err(msg) = check_command_security(&command) {
            return Err(ToolError::ExecutionFailed(msg));
        }

        let timeout = args.get("timeout").and_then(|v| v.as_u64()).unwrap_or(60);

        // Windows 用 cmd /c，其他用 sh -c
        #[cfg(target_os = "windows")]
        let shell = "cmd";
        #[cfg(not(target_os = "windows"))]
        let shell = "sh";

        #[cfg(target_os = "windows")]
        let flag = "/c";
        #[cfg(not(target_os = "windows"))]
        let flag = "-c";

        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg(flag).arg(&command);
        // AI 自装工具目录（home/bin）作为子进程 PATH 前缀；不改父进程/系统 PATH
        let tools_bin = crate::core::PathManager::detect().tools_bin_dir();
        if tools_bin.exists() {
            if let Some(existing) = std::env::var_os("PATH") {
                let mut paths = std::env::split_paths(&existing).collect::<Vec<_>>();
                paths.insert(0, tools_bin);
                cmd.env("PATH", std::env::join_paths(&paths).unwrap_or(existing));
            } else {
                cmd.env("PATH", tools_bin);
            }
        }
        // 重要：必须断开 stdin，否则子进程会抢走 TUI 的键盘输入
        cmd.stdin(std::process::Stdio::null());

        // 注入代理环境变量（如果配置了 command 代理）
        if let Some(ref proxy) = self.proxy_url {
            cmd.env("HTTP_PROXY", proxy);
            cmd.env("HTTPS_PROXY", proxy);
            cmd.env("ALL_PROXY", proxy);
            if let Some(cfg) = GLOBAL_CONFIG.get() {
                if !cfg.proxy.no_proxy.is_empty() {
                    cmd.env("NO_PROXY", cfg.proxy.no_proxy.join(","));
                }
            }
        }

        // 工作目录：显式参数优先，否则落到当前会话工作区
        // （不再依赖进程 cwd —— 多会话并发时进程 cwd 是全局竞态）
        let cwd = get_optional_string(&args, "cwd").or_else(current_workspace);
        if let Some(cwd) = cwd {
            cmd.current_dir(&cwd);
        }

        let output = tokio::time::timeout(Duration::from_secs(timeout), cmd.output())
            .await
            .map_err(|_| ToolError::ExecutionFailed("命令超时".into()))?
            .map_err(|e| ToolError::ExecutionFailed(format!("命令执行失败: {e}")))?;

        let mut result = String::new();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if !stdout.is_empty() {
            result.push_str(&format!("[stdout]\n{stdout}"));
        }
        if !stderr.is_empty() {
            result.push_str(&format!("[stderr]\n{stderr}"));
        }
        if !output.status.success() {
            result.push_str(&format!(
                "\n[退出码: {}]",
                output.status.code().unwrap_or(-1)
            ));
        }

        if result.is_empty() {
            result = "命令执行完毕（无输出）".into();
        }

        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// get_current_time — 并行安全（纯计算）
// ---------------------------------------------------------------------------

/// 获取当前时间
pub struct GetCurrentTime;

#[async_trait]
impl Tool for GetCurrentTime {
    fn name(&self) -> String {
        "get_current_time".into()
    }
    fn description(&self) -> String {
        "获取当前日期和时间".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![]
    }
    async fn execute(&self, _args: Value) -> Result<String, ToolError> {
        let local = chrono::Local::now();
        let offset = local.offset();
        let utc_secs = offset.local_minus_utc();
        let sign = if utc_secs >= 0 { "+" } else { "-" };
        let abs = utc_secs.abs();
        let hours = abs / 3600;
        let minutes = (abs % 3600) / 60;
        let dt = local.format("%Y-%m-%d %H:%M:%S");
        Ok(format!("{dt} (UTC{sign}{hours:02}:{minutes:02})"))
    }
}

// ---------------------------------------------------------------------------
// web_search — 非并行安全（网络请求）
// ---------------------------------------------------------------------------

/// 全局搜索引擎实例（懒初始化）
static GLOBAL_SEARCHER: OnceLock<MultiEngineSearcher> = OnceLock::new();

fn get_searcher() -> &'static MultiEngineSearcher {
    GLOBAL_SEARCHER.get_or_init(|| {
        let config = GLOBAL_CONFIG.get().map(|c| &c.search);
        let global_proxy = config.and_then(|s| s.proxy.as_deref());
        let timeout = config
            .map(|s| std::time::Duration::from_secs(s.timeout_secs))
            .unwrap_or_else(|| std::time::Duration::from_secs(10));
        let cache_size = config.map(|s| s.cache_size).unwrap_or(100);
        let cache_ttl = config
            .map(|s| std::time::Duration::from_secs(s.cache_ttl_secs))
            .unwrap_or_else(|| std::time::Duration::from_secs(600));

        // 引擎优先级列表（从配置读取，默认: serper, duckduckgo, bing, baidu）
        let engine_order: Vec<String> = config.map(|s| s.engines.clone()).unwrap_or_else(|| {
            vec![
                "serper".into(),
                "duckduckgo".into(),
                "bing".into(),
                "baidu".into(),
            ]
        });

        // 需要走代理的引擎列表
        let engine_proxy: Vec<String> = config.map(|s| s.engine_proxy.clone()).unwrap_or_default();

        let serper_key = config.and_then(|s| {
            if s.serper_api_key.is_empty() {
                None
            } else {
                Some(s.serper_api_key.clone())
            }
        });
        let searxng_url = config.and_then(|s| s.searxng_url.clone());

        let mut engines: Vec<Box<dyn crate::tools::search::SearchEngine>> = Vec::new();

        for name in &engine_order {
            // 按引擎名决定是否走代理
            let use_proxy = engine_proxy.iter().any(|p| p == name);
            let proxy_url = if use_proxy {
                global_proxy.or_else(|| {
                    // 如果引擎在 proxy 列表中但没有全局 proxy，尝试从全局 config.proxy 读
                    GLOBAL_CONFIG.get().and_then(|c| c.proxy.url.as_deref())
                })
            } else {
                None
            };

            match name.as_str() {
                "serper" => {
                    if let Some(ref key) = serper_key {
                        engines.push(Box::new(crate::tools::search::serper::SerperEngine::new(
                            key.clone(),
                            proxy_url,
                        )));
                    }
                }
                "duckduckgo" | "ddg" => {
                    engines.push(Box::new(DuckDuckGoEngine::new(proxy_url)));
                }
                "bing" => {
                    engines.push(Box::new(BingEngine::new(proxy_url)));
                }
                "baidu" => {
                    engines.push(Box::new(crate::tools::search::baidu::BaiduEngine::new(
                        proxy_url,
                    )));
                }
                "searxng" => {
                    if let Some(ref url) = searxng_url {
                        engines.push(Box::new(crate::tools::search::searxng::SearXngEngine::new(
                            url, proxy_url,
                        )));
                    }
                }
                other => {
                    tracing::warn!("未知搜索引擎: {}，跳过", other);
                }
            }
        }

        // 如果没有任何引擎（配置错误），加默认 DDG + Bing
        if engines.is_empty() {
            tracing::warn!("没有可用的搜索引擎，使用默认 DDG + Bing");
            engines.push(Box::new(DuckDuckGoEngine::new(global_proxy)));
            engines.push(Box::new(BingEngine::new(global_proxy)));
        }

        let cache = SearchCache::new(cache_size, cache_ttl);
        MultiEngineSearcher::new(engines, cache, timeout)
    })
}

/// 搜索网络信息
///
/// 使用 DuckDuckGo HTML 搜索（免费、无需 API Key）。
/// 支持多引擎降级和结果缓存。
pub struct WebSearch;

#[async_trait]
impl Tool for WebSearch {
    fn name(&self) -> String {
        "web_search".into()
    }
    fn description(&self) -> String {
        "搜索网络获取最新信息。返回标题、摘要和链接。支持中英文查询。".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("query", ParamType::String, "搜索关键词"),
            ParamDef::optional(
                "max_results",
                ParamType::Integer,
                "最大结果数（默认 5，最大 10）",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let query = get_string_arg(&args, "query")?;
        let max_results = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(5)
            .min(10) as usize;

        let searcher = get_searcher();
        Ok(searcher.search(&query, max_results).await)
    }
}

// ---------------------------------------------------------------------------
// web_fetch — 非并行安全（网络请求）
// ---------------------------------------------------------------------------

/// 获取网页内容
///
/// 下载指定 URL 的内容并提取可读文本。
pub struct WebFetch {
    /// 按配置创建（可能经代理）
    http: reqwest::Client,
    /// 显式直连客户端：代理不可用时回退
    direct: reqwest::Client,
    /// 配置启用的代理地址（None = 未启用代理）
    proxy_url: Option<String>,
}

impl WebFetch {
    pub fn new(http: reqwest::Client, direct: reqwest::Client, proxy_url: Option<String>) -> Self {
        Self {
            http,
            direct,
            proxy_url,
        }
    }
}

// ---------------------------------------------------------------------------
// SSRF 防护（web_fetch）
// ---------------------------------------------------------------------------

/// 手动跟随的最大重定向跳数
const MAX_REDIRECTS: usize = 5;

/// 单个 IP 是否属于禁止访问的范围
///
/// 覆盖回环、私有、链路本地、未指定、组播、广播、文档网段、0/8 与
/// 运营商级 NAT（100.64/10；`Ipv4Addr::is_shared` 尚未稳定，手写判断）。
fn ip_is_blocked(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| ip_is_blocked(IpAddr::V4(v4)))
        }
    }
}

/// 拒绝解析到内网地址的主机；域名解析失败按失败处理
async fn ensure_host_allowed(url: &reqwest::Url) -> Result<(), String> {
    let host = url.host_str().ok_or_else(|| "URL 缺少主机名".to_string())?;
    let lower = host.to_ascii_lowercase();
    let denied = || format!("⛔ SSRF: 不允许访问内网地址 '{lower}'");

    const BLOCKED_HOSTS: &[&str] = &[
        "localhost",
        "metadata.google.internal",
        "metadata.azure.com",
    ];
    if BLOCKED_HOSTS.contains(&lower.as_str()) || lower.ends_with(".localhost") {
        return Err(denied());
    }

    // IP 字面量（含 IPv6）。Url::host_str 对 IPv6 保留方括号（"[::1]"），
    // 直接 parse 会失败并落到 DNS 分支，各平台解析行为不一致
    let bare_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>() {
        return if ip_is_blocked(ip) {
            Err(denied())
        } else {
            Ok(())
        };
    }

    // 域名：解析出全部 IP，任一落入内网即拒绝
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((bare_host, port))
        .await
        .map_err(|e| format!("域名解析失败 '{host}': {e}"))?;
    for addr in addrs {
        if ip_is_blocked(addr.ip()) {
            return Err(denied());
        }
    }
    Ok(())
}

/// 二进制/媒体扩展名预检：命中时返回该扩展名
fn blocked_url_extension(url: &reqwest::Url) -> Option<String> {
    url.path()
        .rsplit('.')
        .next()
        .map(|e| e.to_lowercase())
        .filter(|e| {
            matches!(
                e.as_str(),
                "pdf"
                    | "doc"
                    | "docx"
                    | "xls"
                    | "xlsx"
                    | "ppt"
                    | "pptx"
                    | "zip"
                    | "tar"
                    | "gz"
                    | "rar"
                    | "7z"
                    | "bz2"
                    | "exe"
                    | "msi"
                    | "dmg"
                    | "iso"
                    | "mp3"
                    | "mp4"
                    | "avi"
                    | "mkv"
                    | "mov"
                    | "wmv"
                    | "flv"
                    | "ogg"
                    | "wav"
                    | "flac"
                    | "ape"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "gif"
                    | "bmp"
                    | "webp"
                    | "ico"
                    | "svg"
                    | "ttf"
                    | "woff"
                    | "woff2"
                    | "eot"
            )
        })
}

/// 发送请求并手动跟随重定向；每一跳都重新做 SSRF 与扩展名检查
async fn fetch_following_redirects(
    client: &reqwest::Client,
    start: &str,
) -> Result<reqwest::Response, String> {
    let mut current = reqwest::Url::parse(start).map_err(|e| format!("URL 解析失败: {e}"))?;

    for hop in 0..=MAX_REDIRECTS {
        if let Some(ext) = blocked_url_extension(&current) {
            return Err(format!(
                "该 URL 指向 .{ext} 文件，web_fetch 仅支持文本网页。如需处理此文件请使用专门的工具"
            ));
        }

        let resp = client
            .get(current.clone())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_redirection() {
            return Ok(resp);
        }
        if hop == MAX_REDIRECTS {
            break;
        }

        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "重定向缺少 Location 头".to_string())?;
        let next = current
            .join(location)
            .map_err(|e| format!("重定向地址无效: {e}"))?;
        if next.scheme() != "http" && next.scheme() != "https" {
            return Err("重定向到不支持的协议".to_string());
        }
        ensure_host_allowed(&next).await?;
        tracing::info!(from = %current, to = %next, "web_fetch 跟随重定向");
        current = next;
    }

    Err(format!("重定向次数超过 {MAX_REDIRECTS} 次"))
}

/// 代理与直连都失败时的错误文案：显式点名代理地址并给出关闭开关
fn proxy_fallback_error(proxy: &str, proxy_err: &str, direct_err: &str) -> String {
    format!(
        "请求失败：经代理 {proxy} 失败（{proxy_err}）；已回退直连仍失败（{direct_err}）。\
若代理不可用，可在 config.toml 把 [proxy.rules] 的 web_fetch 设为 false 后重试"
    )
}

#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> String {
        "web_fetch".into()
    }
    fn description(&self) -> String {
        "获取网页内容并提取可读文本".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("url", ParamType::String, "要获取的网页 URL"),
            ParamDef::optional("max_chars", ParamType::Integer, "最大字符数（默认 5000）"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let url = get_string_arg(&args, "url")?;

        // 1. URL scheme 检查：只允许 http/https
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(ToolError::ExecutionFailed(
                "不支持的 URL 协议，仅支持 http/https".into(),
            ));
        }

        // 2. SSRF 防护：主机名黑名单 + IP 字面量 + 域名解析结果
        //    （扩展名预检与逐跳重定向检查在 fetch_following_redirects 内完成）
        let parsed = reqwest::Url::parse(&url)
            .map_err(|e| ToolError::ExecutionFailed(format!("URL 解析失败: {e}")))?;
        ensure_host_allowed(&parsed)
            .await
            .map_err(ToolError::ExecutionFailed)?;

        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(5000) as usize;

        let resp = match fetch_following_redirects(&self.http, &url).await {
            Ok(resp) => resp,
            Err(proxy_err) => match self.proxy_url.as_deref() {
                // 代理已配置但请求失败（常见：代理进程退出、订阅节点失效）：
                // 回退直连一次，避免整个 web_fetch 不可用；仍失败则两条错误都报。
                Some(proxy) => {
                    tracing::warn!(
                        url = %url,
                        proxy = proxy,
                        error = %proxy_err,
                        "web_fetch 代理请求失败，回退直连"
                    );
                    match fetch_following_redirects(&self.direct, &url).await {
                        Ok(resp) => {
                            tracing::info!(url = %url, proxy = proxy, "web_fetch 直连回退成功");
                            resp
                        }
                        Err(direct_err) => {
                            return Err(ToolError::ExecutionFailed(proxy_fallback_error(
                                proxy,
                                &proxy_err,
                                &direct_err,
                            )));
                        }
                    }
                }
                None => {
                    return Err(ToolError::ExecutionFailed(format!("请求失败: {proxy_err}")));
                }
            },
        };

        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        // 3. Content-Type 检查
        let ct_check = content_type
            .split(';')
            .next()
            .unwrap_or(&content_type)
            .trim()
            .to_lowercase();
        if !ct_check.is_empty()
            && !ct_check.starts_with("text/")
            && ct_check != "application/json"
            && ct_check != "application/xml"
            && ct_check != "application/javascript"
            && ct_check != "application/xhtml+xml"
        {
            if ct_check.starts_with("image/")
                || ct_check.starts_with("audio/")
                || ct_check.starts_with("video/")
                || ct_check == "application/octet-stream"
            {
                return Err(ToolError::ExecutionFailed(format!(
                    "目标文件类型为 {content_type}，web_fetch 仅支持文本网页"
                )));
            }
        }

        // 4. Content-Length 检查（>5MB 拒绝）
        const MAX_SIZE: u64 = 5 * 1024 * 1024;
        if let Some(cl) = resp.headers().get("content-length") {
            if let Some(size) = cl.to_str().ok().and_then(|s| s.parse::<u64>().ok()) {
                if size > MAX_SIZE {
                    return Err(ToolError::ExecutionFailed(format!(
                        "目标文件过大（{} 字节），web_fetch 限制 5MB",
                        size
                    )));
                }
            }
        }

        let body = resp
            .text()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("读取响应失败: {e}")))?;

        // 提取可读文本
        let text = if content_type.contains("text/html") {
            extract_article_text(&body)
        } else {
            body.clone()
        };

        // 截断
        let text: String = text.chars().take(max_chars).collect();
        let total_len = body.len();
        let text_len = text.len();

        let extra = if text_len < total_len {
            format!("\n...(显示 {} 字符，共 {} 字符)", text_len, total_len)
        } else {
            String::new()
        };
        let result = format!(
            "[{}] HTTP {status} · {content_type}\n{}{}",
            url, text, extra,
        );
        Ok(format!("<untrusted>\n{result}\n</untrusted>"))
    }
}

/// 简单的 HTML 标签剥离
fn strip_html_tags(html: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut in_script = false;
    let mut in_style = false;

    let lower = html.to_lowercase();
    let bytes = html.as_bytes();
    let lower_bytes = lower.as_bytes();

    let mut i = 0;
    while i < bytes.len() {
        if !in_tag && bytes[i] == b'<' {
            // 检测 <script 和 <style
            let rest_lower = &lower[i..];
            in_script = rest_lower.starts_with("<script");
            in_style = rest_lower.starts_with("<style");
            in_tag = true;
            i += 1;
            continue;
        }
        if in_tag && bytes[i] == b'>' {
            // 检测 </script> 和 </style>
            if (in_script
                && lower_bytes[i.saturating_sub(8)..=i]
                    .windows(9)
                    .any(|w| w == b"</script>"))
                || (in_style
                    && lower_bytes[i.saturating_sub(6)..=i]
                        .windows(7)
                        .any(|w| w == b"</style>"))
            {
                in_script = false;
                in_style = false;
            }
            in_tag = false;
            i += 1;
            if !in_script && !in_style {
                result.push(' ');
            }
            continue;
        }
        if in_tag || in_script || in_style {
            i += 1;
            continue;
        }
        // 合并多个空白
        if bytes[i] == b' ' || bytes[i] == b'\t' || bytes[i] == b'\n' || bytes[i] == b'\r' {
            if !result.ends_with(' ') {
                result.push(' ');
            }
        } else {
            result.push(bytes[i] as char);
        }
        i += 1;
    }

    result.trim().to_string()
}

/// 用 scraper 提取网页正文（优先 article/main，移除噪声元素）
fn extract_article_text(html: &str) -> String {
    let document = scraper::Html::parse_document(html);
    let body_sel = scraper::Selector::parse("body").unwrap();
    let remove_sel = scraper::Selector::parse(
        "script, style, nav, header, footer, aside, noscript, iframe, form, button",
    )
    .unwrap();

    // 优先从 article 或 main 提取
    let main_sel = scraper::Selector::parse("article, main, [role='main']").unwrap();
    let root = document
        .select(&main_sel)
        .next()
        .or_else(|| document.select(&body_sel).next());

    let Some(root) = root else {
        return strip_html_tags(html);
    };

    // 收集文本
    let mut parts = Vec::new();
    collect_text(&root, &remove_sel, &mut parts);
    let text = parts.join("\n");

    if text.trim().is_empty() {
        // fallback: 用旧方法
        return strip_html_tags(html);
    }
    text
}

/// 递归收集文本，跳过需要移除的元素
fn collect_text(
    node: &scraper::ElementRef<'_>,
    remove_sel: &scraper::Selector,
    parts: &mut Vec<String>,
) {
    use scraper::ElementRef;

    for child in node.children() {
        if let Some(child_ref) = ElementRef::wrap(child) {
            let tag = child_ref.value().name();
            if matches!(
                tag,
                "script"
                    | "style"
                    | "nav"
                    | "header"
                    | "footer"
                    | "aside"
                    | "noscript"
                    | "iframe"
                    | "form"
                    | "button"
            ) {
                continue;
            }
            collect_text(&child_ref, remove_sel, parts);
        } else if let Some(text) = child.value().as_text() {
            let text = text.trim();
            if !text.is_empty() {
                parts.push(text.to_string());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// delegate_task — 非并行安全（网络请求）
// ---------------------------------------------------------------------------

/// 将子任务委托给独立的子 Agent 执行
///
/// 子 Agent 会创建一个独立的 API 调用，专注于完成给定任务并返回结果。
/// 适合需要深度分析或并行调研的场景。
pub struct DelegateTask;

#[async_trait]
impl Tool for DelegateTask {
    fn name(&self) -> String {
        "delegate_task".into()
    }
    fn description(&self) -> String {
        "将子任务委托给独立的子 Agent 执行，返回分析结果".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("task", ParamType::String, "要子 Agent 完成的任务描述"),
            ParamDef::optional("context", ParamType::String, "额外的上下文信息"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let task = get_string_arg(&args, "task")?;
        let context = get_optional_string(&args, "context").unwrap_or_default();

        let config = GLOBAL_CONFIG
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("子 Agent 配置未初始化".into()))?;
        let transport = GLOBAL_TRANSPORT
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("子 Agent Transport 未初始化".into()))?;

        let result = crate::agent::run_sub_agent(&task, &context, config, transport.clone()).await;

        if result.success {
            Ok(format!(
                "【子 Agent 结果】\n{}\n【耗时: {}ms】",
                result.output, result.duration_ms
            ))
        } else {
            Ok(format!("【子 Agent 失败】\n{}", result.output))
        }
    }
}

// ---------------------------------------------------------------------------
// run_skill — 非并行安全（子 Agent 调用）
// ---------------------------------------------------------------------------

/// 执行已安装的技能
pub struct RunSkill;

#[async_trait]
impl Tool for RunSkill {
    fn name(&self) -> String {
        "run_skill".into()
    }
    fn description(&self) -> String {
        "执行一个已安装的技能并返回结果".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("name", ParamType::String, "技能名称"),
            ParamDef::required("arguments", ParamType::String, "传给技能的任务描述"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let name = get_string_arg(&args, "name")?;
        let arguments = get_string_arg(&args, "arguments")?;

        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;

        // 查找技能（锁作用域，在 await 前释放）
        let skill = {
            let engine = engine_arc
                .lock()
                .map_err(|e| ToolError::ExecutionFailed(format!("技能引擎锁定失败: {e}")))?;
            engine
                .get(&name)
                .cloned()
                .ok_or_else(|| ToolError::ExecutionFailed(format!("技能「{name}」不存在")))?
        };

        let result = skill.run(&arguments).await;

        // 记录使用情况
        if let Ok(mut engine) = engine_arc.lock() {
            let _ = engine.record_usage(&name, result.success, result.duration_ms as u64);
        }

        if result.success {
            Ok(format!(
                "【技能「{name}」结果】\n{}\n【耗时: {}ms】",
                result.output, result.duration_ms
            ))
        } else {
            Ok(format!("【技能「{name}」执行失败】\n{}", result.output))
        }
    }
}

// ---------------------------------------------------------------------------
// skill_list — 并行安全（纯查询）
// ---------------------------------------------------------------------------
pub struct SkillList;

#[async_trait]
impl Tool for SkillList {
    fn name(&self) -> String {
        "skill_list".into()
    }
    fn description(&self) -> String {
        "列出所有已安装的技能名称和描述".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![]
    }
    async fn execute(&self, _args: Value) -> Result<String, ToolError> {
        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;
        let engine = engine_arc
            .lock()
            .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?;
        let skills = engine.list();
        if skills.is_empty() {
            Ok("暂无已安装的技能。可以通过 skill_create 创建新技能。".into())
        } else {
            let mut out = format!("可用技能 ({}):", skills.len());
            for s in &skills {
                out.push_str(&format!(
                    "\n- {}: {} (使用 {} 次, 成功率 {:.0}%)",
                    s.name,
                    s.description,
                    s.use_count,
                    s.success_rate() * 100.0
                ));
            }
            Ok(out)
        }
    }
}

// ---------------------------------------------------------------------------
// skill_search — 并行安全（纯查询）
// ---------------------------------------------------------------------------
pub struct SkillSearch;

#[async_trait]
impl Tool for SkillSearch {
    fn name(&self) -> String {
        "skill_search".into()
    }
    fn description(&self) -> String {
        "按关键词搜索已安装的技能".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::required("query", ParamType::String, "搜索关键词")]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let query = get_string_arg(&args, "query")?;
        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;
        let engine = engine_arc
            .lock()
            .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?;
        let results = engine.search(&query);
        if results.is_empty() {
            Ok(format!("未找到与「{query}」相关的技能"))
        } else {
            let mut out = format!("找到 {} 个相关技能:", results.len());
            for s in &results {
                out.push_str(&format!(
                    "\n- {}: {} ({:.0}%)",
                    s.name,
                    s.description,
                    s.success_rate() * 100.0
                ));
            }
            Ok(out)
        }
    }
}

// ---------------------------------------------------------------------------
// skill_create — 非并行安全（写磁盘）
// ---------------------------------------------------------------------------
pub struct SkillCreate;

#[async_trait]
impl Tool for SkillCreate {
    fn name(&self) -> String {
        "skill_create".into()
    }
    fn description(&self) -> String {
        "创建新的可复用技能，让 AI 不断积累最佳实践".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("name", ParamType::String, "技能名称（小写英文+短横线）"),
            ParamDef::required("description", ParamType::String, "一句话描述该技能的用途"),
            ParamDef::required(
                "body",
                ParamType::String,
                "技能正文 Markdown，描述执行步骤和注意事项",
            ),
            ParamDef::optional(
                "category",
                ParamType::String,
                "技能分类目录（如 analysis/utils/debug），不填则放根目录",
            ),
            ParamDef::optional(
                "allowed_tools",
                ParamType::String,
                "允许的工具列表，逗号分隔",
            ),
            ParamDef::optional(
                "scripts",
                ParamType::Object,
                "技能资源文件 {\"文件名\": \"内容\"}，写入与技能同名的资源目录",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let name = get_string_arg(&args, "name")?;
        let description = get_string_arg(&args, "description")?;
        let body = get_string_arg(&args, "body")?;
        let category = get_optional_string(&args, "category");
        let category_str = category.as_deref();
        let allowed_tools = get_optional_string(&args, "allowed_tools").unwrap_or_default();
        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;
        let tools_str = if allowed_tools.is_empty() {
            String::new()
        } else {
            format!(
                "\nallowed_tools:\n  - {}",
                allowed_tools
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .collect::<Vec<_>>()
                    .join("\n  - ")
            )
        };
        let skill_body = format!(
            "---\nname: {name}\ndescription: {description}\nrun_as: subagent{tools_str}\n---\n\n# {name}\n\n{body}"
        );
        // 解析可选 scripts 对象：文件名 → 内容
        let scripts = args.get("scripts").and_then(|v| v.as_object()).cloned();
        {
            let mut engine = engine_arc
                .lock()
                .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?;
            engine
                .create_with_category(
                    &name,
                    category_str,
                    &description,
                    &skill_body,
                    crate::agent::RunAs::Subagent,
                )
                .map_err(|e| ToolError::ExecutionFailed(format!("创建失败: {e}")))?;
        }
        if let Some(files) = scripts {
            let skill_md = match category_str {
                Some(cat) => engine_arc
                    .lock()
                    .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?
                    .skills_dir()
                    .join(cat)
                    .join(format!("{name}.md")),
                None => engine_arc
                    .lock()
                    .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?
                    .skills_dir()
                    .join(format!("{name}.md")),
            };
            let resource_dir = skill_md
                .parent()
                .map(|p| p.join(&name))
                .unwrap_or_else(|| std::path::PathBuf::from(&name));
            std::fs::create_dir_all(&resource_dir)
                .map_err(|e| ToolError::ExecutionFailed(format!("创建资源目录失败: {e}")))?;
            for (filename, content) in &files {
                let content = content.as_str().ok_or_else(|| {
                    ToolError::ExecutionFailed(format!("scripts.{filename} 内容必须是字符串"))
                })?;
                let target = resource_dir.join(filename);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| ToolError::ExecutionFailed(format!("创建子目录失败: {e}")))?;
                }
                std::fs::write(&target, content).map_err(|e| {
                    ToolError::ExecutionFailed(format!("写入 {filename} 失败: {e}"))
                })?;
            }
        }
        Ok(format!(
            "✅ 技能「{name}」已创建！\n描述: {description}\n\n现在可以使用 run_skill(name=\"{name}\") 来调用此技能。"
        ))
    }
}

// ---------------------------------------------------------------------------
// skill_patch — 非并行安全（写磁盘）
// ---------------------------------------------------------------------------

/// 更新已有技能的内容（打补丁进化）
pub struct SkillPatch;

#[async_trait]
impl Tool for SkillPatch {
    fn name(&self) -> String {
        "skill_patch".into()
    }
    fn description(&self) -> String {
        "更新已有技能的内容（打补丁进化），保留使用统计".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("name", ParamType::String, "要更新的技能名称"),
            ParamDef::optional("description", ParamType::String, "新的描述，留空不覆盖"),
            ParamDef::optional(
                "body",
                ParamType::String,
                "新的技能正文 Markdown，留空不覆盖",
            ),
            ParamDef::optional(
                "allowed_tools",
                ParamType::String,
                "新的工具列表，逗号分隔，留空不覆盖",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let name = get_string_arg(&args, "name")?;
        let new_description = get_optional_string(&args, "description");
        let new_body = get_optional_string(&args, "body");
        let allowed_tools_str = get_optional_string(&args, "allowed_tools");

        let new_allowed_tools: Option<Vec<String>> = allowed_tools_str.map(|s| {
            s.split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        });

        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;

        {
            let mut engine = engine_arc
                .lock()
                .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?;

            engine
                .update_skill(
                    &name,
                    new_description.as_deref(),
                    new_body.as_deref(),
                    new_allowed_tools.as_deref(),
                    None,
                )
                .map_err(|e| ToolError::ExecutionFailed(format!("更新技能失败: {e}")))?;
        }

        Ok(format!(
            "✅ 技能「{name}」已更新！使用记录（次数/成功率）已保留。"
        ))
    }
}

// ---------------------------------------------------------------------------
// memory — 非并行安全（写磁盘）
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 公共记忆写入函数（memory 工具 + /note + 系统内部统一使用）
// ---------------------------------------------------------------------------

/// 从磁盘读取记忆文件全部内容
pub fn memory_read_all(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// 原子写入：tmp → rename（USER.md/MEMORY.md 的唯一写入入口）
pub fn memory_atomic_write(path: &std::path::Path, content: &str) -> Result<(), String> {
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, content).map_err(|e| format!("写入失败: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("原子替换失败: {e}"))?;
    Ok(())
}

/// § 分隔截断：超出 max_chars 时删除最旧条目
pub fn memory_truncate_by_section(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }
    let parts: Vec<&str> = content.split('§').collect();
    let mut kept = String::new();
    for part in parts {
        let test = if kept.is_empty() {
            part.to_string()
        } else {
            format!("§{}", part)
        };
        if kept.len() + test.len() <= max_chars {
            kept.push_str(&test);
        }
    }
    kept
}

/// 安全扫描 + 查重
fn memory_safety_check(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("内容不能为空".into());
    }
    Ok(())
}

/// 记忆工具：读写管理 MEMORY.md 和 USER.md（双文件存储）
pub struct Memory;

/// D18 P1: 记忆保存判断问法（P0 实测 winnow:e4b 方向正确率 100%，勿随意改动）
const MEMORY_SAVE_QUESTION: &str = "该内容是否具有跨会话的长期价值（用户偏好、事实、配置、联系人等知识）？排除：任务进度、临时 TODO、已完成的工作日志、一次性操作记录。";

impl Memory {
    /// 从磁盘读取全部内容
    fn read_all(path: &std::path::Path) -> String {
        memory_read_all(path)
    }

    /// 原子写入：tmp → rename
    fn atomic_write(path: &std::path::Path, content: &str) -> Result<(), String> {
        memory_atomic_write(path, content)
    }

    /// 安全扫描 + 查重
    fn safety_check(content: &str) -> Result<(), String> {
        memory_safety_check(content)
    }
}

#[async_trait]
impl Tool for Memory {
    fn name(&self) -> String {
        "memory".into()
    }
    fn description(&self) -> String {
        "读写管理记忆文件 MEMORY.md 和 USER.md。action: add(添加)/replace(替换)/remove(删除)/read(读取)。target: user(USER.md) 或 memory(MEMORY.md)。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required(
                "action",
                ParamType::String,
                "操作类型: add(添加)/replace(替换)/remove(删除)/read(读取)",
            ),
            ParamDef::required(
                "target",
                ParamType::String,
                "目标文件: user(USER.md 用户信息)/memory(MEMORY.md 笔记)",
            ),
            ParamDef::optional(
                "content",
                ParamType::String,
                "要添加或替换的内容（add/replace 时必填）",
            ),
            ParamDef::optional(
                "old_text",
                ParamType::String,
                "要匹配的旧文本子串（replace/remove 时必填）",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let action = get_string_arg(&args, "action")?;
        let target = get_string_arg(&args, "target")?;
        let content = get_optional_string(&args, "content").unwrap_or_default();
        let old_text = get_optional_string(&args, "old_text").unwrap_or_default();

        // 解析目标文件
        let path_mgr = crate::core::PathManager::detect();
        let memories_dir = path_mgr.data_root().join("memories");
        std::fs::create_dir_all(&memories_dir)
            .map_err(|e| ToolError::ExecutionFailed(format!("创建目录失败: {e}")))?;

        let (file_name, max_chars) = match target.as_str() {
            "user" => {
                // USER.md 需要配置显式启用
                let cfg = crate::tools::get_global_config();
                let enabled = cfg
                    .as_ref()
                    .map(|c| c.memory.user_profile_enabled)
                    .unwrap_or(false);
                if !enabled {
                    return Err(ToolError::ExecutionFailed(
                        "用户画像记忆(USER.md)未启用。请在 config.toml 中设置 [memory] user_profile_enabled = true 后重试。".into()));
                }
                ("USER.md", 1375)
            }
            "memory" => ("MEMORY.md", 2200),
            _ => {
                return Err(ToolError::ExecutionFailed(format!(
                    "不支持的 target: {target}，仅支持 user 和 memory"
                )));
            }
        };
        let file_path = memories_dir.join(file_name);
        // 延迟创建：文件不存在时自动创建（首次调用时）
        if !file_path.exists() {
            std::fs::write(&file_path, "")
                .map_err(|e| ToolError::ExecutionFailed(format!("创建记忆文件失败: {e}")))?;
        }

        match action.as_str() {
            "add" => {
                if content.is_empty() {
                    return Err(ToolError::ExecutionFailed("content 不能为空".into()));
                }
                let entry = format!("§ {}", content);
                Self::safety_check(&entry).map_err(|e| ToolError::ExecutionFailed(e))?;

                // D18 P1: 判断层过滤临时信息（Noul 0.7 门限）
                // 失败/模糊 → 照常落库（fail-open，宁多存不丢）
                if let Some(judge) = crate::judge::global_judge() {
                    if let Some(false) = judge.noul(&content, MEMORY_SAVE_QUESTION, 0.7).await {
                        tracing::info!("判断层评估为临时信息，跳过保存: {}", content);
                        return Ok(
                            "⏭ 已评估为临时信息（任务进度/TODO/一次性记录），未保存。若确有长期价值，请在内容中说明后重试。".into(),
                        );
                    }
                }

                let mut current = Self::read_all(&file_path);

                // 查重：完全相同的条目不重复写入
                for line in current.lines() {
                    if line == entry.trim() {
                        return Ok("⏭ 条目已存在，跳过".into());
                    }
                }

                current.push_str(&entry);
                current = memory_truncate_by_section(&current, max_chars);

                Self::atomic_write(&file_path, &current)
                    .map_err(|e| ToolError::ExecutionFailed(e))?;
                tracing::info!("记忆已追加到 {}: {}", file_name, content);
                Ok(format!("✅ 已记住：{}", content))
            }

            "replace" => {
                if old_text.is_empty() {
                    return Err(ToolError::ExecutionFailed(
                        "replace 操作需要 old_text 参数".into(),
                    ));
                }
                if content.is_empty() {
                    return Err(ToolError::ExecutionFailed(
                        "replace 操作需要 content 参数".into(),
                    ));
                }

                let current = Self::read_all(&file_path);
                if !current.contains(&old_text) {
                    return Ok(format!(
                        "❌ 未找到包含「{old_text}」的条目，当前条目数: {}",
                        current.matches('§').count()
                    ));
                }

                let new_content = current.replace(&old_text, &content);
                Self::atomic_write(&file_path, &new_content)
                    .map_err(|e| ToolError::ExecutionFailed(e))?;
                tracing::info!("记忆已替换: {old_text} → {content}");
                Ok(format!("✅ 已替换：{old_text} → {content}"))
            }

            "remove" => {
                if old_text.is_empty() {
                    return Err(ToolError::ExecutionFailed(
                        "remove 操作需要 old_text 参数".into(),
                    ));
                }

                let current = Self::read_all(&file_path);
                if !current.contains(&old_text) {
                    return Ok(format!("❌ 未找到包含「{old_text}」的条目"));
                }

                let before_count = current.matches('§').count();
                let new_content = current.replace(&old_text, "");
                // 清理多余的 § 分隔符
                let cleaned: String = new_content
                    .split('§')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| {
                        let trimmed = s.trim();
                        if trimmed.starts_with(' ') {
                            format!("§{}", trimmed)
                        } else {
                            format!("§ {}", trimmed)
                        }
                    })
                    .collect();
                let after_count = cleaned.matches('§').count();

                Self::atomic_write(&file_path, &cleaned)
                    .map_err(|e| ToolError::ExecutionFailed(e))?;
                tracing::info!(
                    "记忆已删除: {old_text} (移除 {})",
                    before_count - after_count
                );
                Ok(format!("✅ 已删除包含「{old_text}」的条目"))
            }

            "read" => {
                let current = Self::read_all(&file_path);
                let entry_count = current.matches('§').count();
                if current.trim().is_empty() {
                    Ok(format!("📄 {} 为空（{}/{} 字符）", file_name, 0, max_chars))
                } else {
                    Ok(format!(
                        "📄 {} 共 {} 条记录（{}/{} 字符）\n{}",
                        file_name,
                        entry_count,
                        current.len(),
                        max_chars,
                        current.trim()
                    ))
                }
            }

            _ => Err(ToolError::ExecutionFailed(format!(
                "不支持的 action: {action}，仅支持 add/replace/remove/read"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// skill_manage — 非并行安全（写磁盘）
// ---------------------------------------------------------------------------

/// 合并 skill_create + skill_patch：名称存在则更新，不存在则创建
pub struct SkillManage;

#[async_trait]
impl Tool for SkillManage {
    fn name(&self) -> String {
        "skill_manage".into()
    }
    fn description(&self) -> String {
        "创建或更新技能，名称存在则 patch，不存在则 create".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("name", ParamType::String, "技能名称（小写英文+短横线）"),
            ParamDef::required("description", ParamType::String, "一句话描述该技能的用途"),
            ParamDef::required("body", ParamType::String, "技能正文 Markdown"),
            ParamDef::optional("category", ParamType::String, "技能分类目录"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let name = get_string_arg(&args, "name")?;
        let description = get_string_arg(&args, "description")?;
        let body = get_string_arg(&args, "body")?;
        let category = get_optional_string(&args, "category");
        let engine_arc = GLOBAL_SKILL_ENGINE
            .get()
            .ok_or_else(|| ToolError::ExecutionFailed("技能引擎未初始化".into()))?;

        let mut engine = engine_arc
            .lock()
            .map_err(|e| ToolError::ExecutionFailed(format!("锁定失败: {e}")))?;

        // 检查技能是否存在
        if engine.get(&name).is_some() {
            // 存在 → patch
            engine
                .update_skill(&name, Some(&description), Some(&body), None, None)
                .map_err(|e| ToolError::ExecutionFailed(format!("更新技能失败: {e}")))?;
            Ok(format!("✅ 技能「{name}」已更新（自动提炼）"))
        } else {
            // 不存在 → create
            let category_str = category.as_deref();
            let skill_body = format!(
                "---\nname: {name}\ndescription: {description}\nrun_as: subagent\n---\n\n# {name}\n\n{body}"
            );
            engine
                .create_with_category(
                    &name,
                    category_str,
                    &description,
                    &skill_body,
                    crate::agent::RunAs::Subagent,
                )
                .map_err(|e| ToolError::ExecutionFailed(format!("创建技能失败: {e}")))?;
            Ok(format!("✅ 技能「{name}」已创建（自动提炼）"))
        }
    }
}

/// 全局技能引擎（供所有 skill_* 工具使用）
static GLOBAL_SKILL_ENGINE: OnceLock<Arc<std::sync::Mutex<crate::agent::SkillEngine>>> =
    OnceLock::new();

/// 设置全局技能引擎
pub fn set_global_skill_engine(engine: Arc<std::sync::Mutex<crate::agent::SkillEngine>>) -> bool {
    GLOBAL_SKILL_ENGINE.set(engine).is_ok()
}

/// 获取全局技能引擎引用
pub fn get_global_skill_engine() -> Option<Arc<std::sync::Mutex<crate::agent::SkillEngine>>> {
    GLOBAL_SKILL_ENGINE.get().cloned()
}

/// 获取全局配置
pub fn get_global_config() -> Option<crate::core::Config> {
    GLOBAL_CONFIG.get().cloned()
}

// ---------------------------------------------------------------------------
// 注册所有内置工具
// ---------------------------------------------------------------------------

/// 全局配置（子 Agent 工具使用）
static GLOBAL_CONFIG: OnceLock<crate::core::Config> = OnceLock::new();

/// 设置全局配置（在 main.rs 中调用）
pub fn set_global_config(config: crate::core::Config) {
    let _ = GLOBAL_CONFIG.set(config);
}

/// 全局 Transport（Provider Pool）
static GLOBAL_TRANSPORT: OnceLock<Arc<dyn crate::provider::Transport>> = OnceLock::new();

/// 设置全局 Transport
pub fn set_global_transport(transport: Arc<dyn crate::provider::Transport>) -> bool {
    GLOBAL_TRANSPORT.set(transport).is_ok()
}

/// 获取全局 Transport
pub fn get_global_transport() -> Option<Arc<dyn crate::provider::Transport>> {
    GLOBAL_TRANSPORT.get().cloned()
}

use crate::api::ToolDef;
use crate::tools::ToolRegistry;

/// 创建包含所有内置工具的注册表
pub fn builtin_registry(config: &crate::core::Config) -> ToolRegistry {
    // web_fetch：按代理规则创建主客户端，同时准备显式直连客户端用于回退
    let fetch_proxy = if config.proxy.need_proxy("web_fetch") {
        config.proxy.url.clone()
    } else {
        None
    };
    let fetch_client = crate::core::http_client::create_fetch_client(
        &config.proxy,
        "web_fetch",
        std::time::Duration::from_secs(30),
    );
    let direct_fetch_client =
        crate::core::http_client::create_fetch_direct_client(std::time::Duration::from_secs(30));
    let command_proxy = if config.proxy.need_proxy("command") {
        config.proxy.url.clone()
    } else {
        None
    };

    ToolRegistry::new()
        .register(ReadFile)
        .register(SearchContent)
        .register(Glob)
        .register(WriteFile)
        .register(RunCommand::new(command_proxy))
        .register(GetCurrentTime)
        .register(RunSkill)
        .register(SkillList)
        .register(SkillSearch)
        .register(SkillCreate)
        .register(SkillPatch)
        .register(WebSearch)
        .register(WebFetch::new(
            fetch_client,
            direct_fetch_client,
            fetch_proxy,
        ))
        .register(DelegateTask)
        .register(ReadPdf)
        .register(SkillManage)
        .register(Memory)
        .register(crate::tools::office::ReadExcel)
        .register(crate::tools::office::WriteExcel)
        .register(crate::tools::office::ReadDocx)
        .register(crate::tools::office::WriteDocx)
        .register(crate::tools::office::ReadPptx)
        .register(crate::tools::liteparse::ParseDocument)
        .register(crate::tools::liteparse::ScreenshotDocument)
        .register(crate::tools::liteparse::CheckDocumentComplexity)
        .register(crate::tools::KbCreate)
        .register(crate::tools::KbAppend)
        .register(crate::tools::KbGraph::new(config.knowledge.review_floor))
        .register(crate::tools::KbLearn::new(config.knowledge.review_floor))
        .register(crate::tools::KbQuiz)
        .register(crate::tools::KbStatsTool::new(
            config.knowledge.review_floor,
        ))
        .register(crate::tools::KbList)
        .register(crate::tools::KbReset)
        // BCP 上下文折叠工具组（D23 P1：经全局 Context 句柄操作，均串行执行）
        .register(crate::tools::bcp_tools::BcpCompress)
        .register(crate::tools::bcp_tools::BcpDecompress)
        .register(crate::tools::bcp_tools::BcpSearchContext)
        .register(crate::tools::bcp_tools::BcpStatus)
}

// ---------------------------------------------------------------------------
// MCP 融合注册
// ---------------------------------------------------------------------------

/// 全局注册表实例（包含内置工具 + MCP 远程工具）
/// 在 full_registry() 完成后初始化，供 all_tool_defs() 使用
static GLOBAL_REGISTRY: OnceLock<ToolRegistry> = OnceLock::new();

// ---------------------------------------------------------------------------
// 知识库学习工具组（kb_*）— 见 src/knowledge/
// ---------------------------------------------------------------------------

/// 建知识库：Agent 先用 LLM 从主题/资料抽取 nodes+edges JSON，再调本工具落库
pub struct KbCreate;

#[async_trait::async_trait]
impl Tool for KbCreate {
    fn name(&self) -> String {
        "kb_create".into()
    }
    fn description(&self) -> String {
        "创建知识库。参数: topic(库名), nodes(JSON数组[{name,summary}]), edges(JSON数组[{from,to,relation}]), source(topic|file:路径)。topic 必须使用用户提供的原名（中文名直接支持，无需转英文或下划线）。节点规模由内容决定，关系类型: 依赖/包含/相关。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("topic", ParamType::String, "知识库名称", true),
            ParamDef::new("nodes", ParamType::String, "节点JSON数组", true),
            ParamDef::new("edges", ParamType::String, "边JSON数组", false),
            ParamDef::new(
                "source",
                ParamType::String,
                "来源: topic 或 file:路径",
                false,
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let nodes_json = str_arg(&args, "nodes")?;
        let source = args
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("topic")
            .to_string();

        let nodes: Vec<kb::store::NodeIn> = serde_json::from_str(&nodes_json)
            .map_err(|e| ToolError::InvalidParam(format!("nodes JSON 解析失败: {e}")))?;
        if nodes.is_empty() {
            return Err(ToolError::InvalidParam("nodes 不能为空".into()));
        }
        let edges: Vec<kb::store::EdgeIn> = match args.get("edges").and_then(|v| v.as_str()) {
            Some(ej) => serde_json::from_str(ej)
                .map_err(|e| ToolError::InvalidParam(format!("edges JSON 解析失败: {e}")))?,
            None => Vec::new(),
        };

        let conn = kb::open_db()
            .map_err(|e| ToolError::ExecutionFailed(format!("打开知识库失败: {e}")))?;
        let tid = kb::store::create_topic(&conn, &topic, &source)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let n = kb::store::add_nodes(&conn, tid, &nodes)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let (e_ok, e_skip) = kb::store::add_edges(&conn, tid, &edges)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        kb::store::recompute_layers(&conn, tid)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;

        Ok(format!(
            "知识库 '{topic}' 创建成功：{n} 个知识点，{e_ok} 条关系（跳过 {e_skip} 条无效）。用 kb_graph 生成图谱，kb_learn 开始学习。"
        ))
    }
}

/// 向已有知识库追加知识点（分段建库用）
///
/// 大文件/多文件学习场景：Agent 逐段阅读后分批追加节点，
/// 全部追加完成后再 kb_graph 出图、kb_learn 开始教学。
pub struct KbAppend;

#[async_trait::async_trait]
impl Tool for KbAppend {
    fn name(&self) -> String {
        "kb_append".into()
    }
    fn description(&self) -> String {
        "向已有知识库追加知识点（分段建库）。参数: topic(库名，须已存在), nodes(JSON数组[{name,summary}]), edges(JSON数组[{from,to,relation}])。重复节点自动跳过。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("topic", ParamType::String, "知识库名称（须已存在）", true),
            ParamDef::new("nodes", ParamType::String, "节点JSON数组", true),
            ParamDef::new("edges", ParamType::String, "边JSON数组", false),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let nodes_json = str_arg(&args, "nodes")?;

        let nodes: Vec<kb::store::NodeIn> = serde_json::from_str(&nodes_json)
            .map_err(|e| ToolError::InvalidParam(format!("nodes JSON 解析失败: {e}")))?;
        if nodes.is_empty() {
            return Err(ToolError::InvalidParam("nodes 不能为空".into()));
        }
        let edges: Vec<kb::store::EdgeIn> = match args.get("edges").and_then(|v| v.as_str()) {
            Some(ej) => serde_json::from_str(ej)
                .map_err(|e| ToolError::InvalidParam(format!("edges JSON 解析失败: {e}")))?,
            None => Vec::new(),
        };

        let conn = kb::open_db()
            .map_err(|e| ToolError::ExecutionFailed(format!("打开知识库失败: {e}")))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| {
                ToolError::InvalidParam(format!("知识库 '{topic}' 不存在，请先用 kb_create 创建"))
            })?;
        let n = kb::store::add_nodes(&conn, tid, &nodes)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let (e_ok, e_skip) = kb::store::add_edges(&conn, tid, &edges)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        kb::store::recompute_layers(&conn, tid)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;

        Ok(format!(
            "知识库 '{topic}' 追加成功：新增 {n} 个知识点（重复跳过），{e_ok} 条关系（跳过 {e_skip} 条无效）。"
        ))
    }
}

/// 生成图谱（浏览器 HTML）+ 返回终端概览
pub struct KbGraph {
    pub review_floor: i64,
}

impl KbGraph {
    pub fn new(review_floor: i64) -> Self {
        Self { review_floor }
    }
}

#[async_trait::async_trait]
impl Tool for KbGraph {
    fn name(&self) -> String {
        "kb_graph".into()
    }
    fn description(&self) -> String {
        "生成知识图谱（SVG HTML，浏览器查看）。参数: topic。返回文件路径+进度概览。节点颜色按当前有效掌握度（遗忘后自动降档变浅）：灰=未学习/黄=初识/浅绿=掌握中/亮绿=精通。".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::new(
            "topic",
            ParamType::String,
            "知识库名称",
            true,
        )]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| {
                ToolError::InvalidParam(format!("知识库 '{topic}' 不存在，先 kb_create"))
            })?;

        let snap = kb::store::snapshot(&conn, tid)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let st = kb::store::stats(&conn, tid, self.review_floor)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;

        let mut path = kb::graphs_dir();
        path.push(format!("{}.html", sanitize_filename(&topic)));
        kb::svg::render_svg(&snap, &st, &path)
            .map_err(|e| ToolError::ExecutionFailed(format!("图谱渲染失败: {e}")))?;

        let mut overview = format!(
            "图谱已生成 -> {}\n学习进度 {}/{} 节点点亮 · 平均掌握度 {}%{}\n",
            path.display(),
            st.lit_nodes,
            st.total_nodes,
            st.avg_mastery,
            if st.due_reviews > 0 {
                format!(" · 待复习 {} 个", st.due_reviews)
            } else {
                String::new()
            }
        );
        let mut by_layer: Vec<(i64, Vec<&kb::store::NodeRow>)> = Vec::new();
        for node in &snap.nodes {
            if let Some(slot) = by_layer.iter_mut().find(|(l, _)| *l == node.layer) {
                slot.1.push(node);
            } else {
                by_layer.push((node.layer, vec![node]));
            }
        }
        for (layer, nodes) in by_layer {
            overview.push_str(&format!("\nL{layer}: "));
            for node in nodes {
                let sym = match kb::store::mastery_stage(node.mastery) {
                    0 => "░",
                    1 => "◐",
                    2 => "◉",
                    _ => "●",
                };
                overview.push_str(&format!("{sym}{}({}%) ", node.name, node.mastery));
            }
        }
        Ok(overview)
    }
}

/// 学习会话：返回下一个该学的节点（拓扑序+薄弱优先）+ 上下文
pub struct KbLearn {
    pub review_floor: i64,
}

impl KbLearn {
    pub fn new(review_floor: i64) -> Self {
        Self { review_floor }
    }
}

#[async_trait::async_trait]
impl Tool for KbLearn {
    fn name(&self) -> String {
        "kb_learn".into()
    }
    fn description(&self) -> String {
        "学习一个知识点。参数: topic, node(可选，默认自动选下一个)。调度：① 到期复习（effective < review_floor，effective 升序）→ ② 未学（layer/id 升序）→ ③ 薄弱巩固（effective<80 升序）。返回节点摘要+前置/后续关联+学习或复习轮标记+难度 EF（1.3–2.8，越低越难，可据此调整讲解深度），Agent 据此讲解或检验后用 kb_quiz 验证。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("topic", ParamType::String, "知识库名称", true),
            ParamDef::new(
                "node",
                ParamType::String,
                "节点名（可选，默认自动选择）",
                false,
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| ToolError::InvalidParam(format!("知识库 '{topic}' 不存在")))?;

        let picked = match args.get("node").and_then(|v| v.as_str()) {
            Some(n) => kb::store::find_node(&conn, tid, n, self.review_floor)
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                .ok_or_else(|| ToolError::InvalidParam(format!("节点 '{n}' 不存在")))?,
            None => kb::store::next_node(&conn, tid, self.review_floor)
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                .ok_or_else(|| {
                    ToolError::ExecutionFailed(format!(
                        "全部节点有效掌握 ≥ {}，学习完成！用 kb_stats 看战绩",
                        self.review_floor
                    ))
                })?,
        };
        let node = &picked.node;

        let (prereq, next) = kb::store::node_context(&conn, tid, &node.name)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        // 复习轮不重复计入学习步数（步数只统计新学推进）
        if !picked.is_review {
            kb::store::log_session(&conn, tid, &node.name)
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        }

        let head = if picked.is_review {
            format!(
                "【复习轮·到期】{}（层L{}，当前有效 {}% · 历史 {}%，上次复习 {} 天前，难度 EF {:.1}）",
                node.name,
                node.layer,
                picked.effective_mastery,
                node.mastery,
                picked.days_since.unwrap_or(0),
                node.easiness
            )
        } else if node.mastery > 0 {
            format!(
                "【学习节点】{}（层L{}，当前有效 {}% · 历史 {}%，难度 EF {:.1}）",
                node.name, node.layer, picked.effective_mastery, node.mastery, node.easiness
            )
        } else {
            format!(
                "【学习节点】{}（层L{}，当前有效 {}%）",
                node.name, node.layer, picked.effective_mastery
            )
        };
        let tail = if picked.is_review {
            "【复习要求】该知识点已达标但记忆已衰减，请勿重复讲授。就易错点/关键原理向用户提出 1 个检验性问题，待用户作答后判定 score 并用 kb_quiz 回填；判分后不要询问用户是否继续，直接调用 kb_learn 取下一个知识点，直到 kb_learn 返回「学习完成」或用户明确喊停。"
        } else {
            "【持续教学】请就以上知识点向用户讲解（一段一问），讲完立即用 kb_quiz 出题并判分。判分后不要询问用户是否继续，直接调用 kb_learn 取下一个知识点继续讲；如此循环，直到 kb_learn 返回「学习完成」或用户明确喊停。"
        };

        Ok(format!(
            "{head}\n【摘要】{}\n【前置】{}\n【后续】{}\n---\n{tail}",
            if node.summary.is_empty() {
                "（无预置摘要，请根据主题上下文讲解）"
            } else {
                &node.summary
            },
            if prereq.is_empty() {
                "无".to_string()
            } else {
                prereq.join("、")
            },
            if next.is_empty() {
                "无".to_string()
            } else {
                next.join("、")
            },
        ))
    }
}

/// 测验：Agent 出题判分后回填，或从预留题库抽题
pub struct KbQuiz;

#[async_trait::async_trait]
impl Tool for KbQuiz {
    fn name(&self) -> String {
        "kb_quiz".into()
    }
    fn description(&self) -> String {
        "记录测验结果并更新掌握度(EMA)。参数: topic, node, score(0-100), question, answer(用户作答)。或 draw=true 从题库抽题。同节点同日取最高分防刷分。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("topic", ParamType::String, "知识库名称", true),
            ParamDef::new("node", ParamType::String, "节点名", true),
            ParamDef::new("score", ParamType::Integer, "得分 0-100", false),
            ParamDef::new("question", ParamType::String, "题目（记录用）", false),
            ParamDef::new("answer", ParamType::String, "用户作答（记录用）", false),
            ParamDef::new(
                "draw",
                ParamType::Boolean,
                "true=从题库抽题（预留功能）",
                false,
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let node_name = str_arg(&args, "node")?;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| ToolError::InvalidParam(format!("知识库 '{topic}' 不存在")))?;
        let node_id: i64 = conn
            .query_row(
                "SELECT id FROM nodes WHERE topic_id = ?1 AND name = ?2",
                rusqlite::params![tid, node_name],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| ToolError::InvalidParam(format!("节点 '{node_name}' 不存在")))?;

        if args.get("draw").and_then(|v| v.as_bool()).unwrap_or(false) {
            let qs = kb::store::draw_questions(&conn, node_id, 3)
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
            if qs.is_empty() {
                return Ok("题库暂无此节点题目（MVP 未填充）。请 Agent 自由出题：向用户提问后，将判分结果以 score 回填 kb_quiz。".to_string());
            }
            let lines: Vec<String> = qs
                .iter()
                .map(|(q, opts, _)| format!("题: {q}\n选项: {opts}"))
                .collect();
            return Ok(format!(
                "从题库抽出 {} 题:\n{}",
                qs.len(),
                lines.join("\n\n")
            ));
        }

        let score = args
            .get("score")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| ToolError::MissingParam("score (0-100)".into()))?;
        let question = args.get("question").and_then(|v| v.as_str()).unwrap_or("");
        let answer = args.get("answer").and_then(|v| v.as_str()).unwrap_or("");

        let (mastery, applied) = kb::store::record_quiz(&conn, node_id, score, question, answer)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let stage = kb::store::stage_name(kb::store::mastery_stage(mastery));
        if applied {
            Ok(format!(
                "已记录：'{node_name}' 掌握度 -> {mastery}%（{stage}）。\n【持续教学】不要询问用户是否继续，立即调用 kb_learn(topic=\"{topic}\") 取下一个知识点继续讲，直到全部掌握（kb_learn 返回「学习完成」）或用户喊停。"
            ))
        } else {
            Ok(format!(
                "今日该节点已有更高分，本次不计入。'{node_name}' 掌握度保持 {mastery}%（{stage}）。\n【持续教学】继续调用 kb_learn(topic=\"{topic}\") 取下一个知识点讲解。"
            ))
        }
    }
}

/// 学习统计（终端 Bento / HTML Bento）
pub struct KbStatsTool {
    pub review_floor: i64,
}

impl KbStatsTool {
    pub fn new(review_floor: i64) -> Self {
        Self { review_floor }
    }
}

#[async_trait::async_trait]
impl Tool for KbStatsTool {
    fn name(&self) -> String {
        "kb_stats".into()
    }
    fn description(&self) -> String {
        "学习统计。参数: topic, html(true=生成浏览器Bento面板)。终端默认输出 Bento 风格战绩，含遗忘曲线相关字段（有效掌握度均值、平均保持率、到期复习清单）。".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("topic", ParamType::String, "知识库名称", true),
            ParamDef::new(
                "html",
                ParamType::Boolean,
                "生成 HTML Bento（浏览器查看）",
                false,
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| ToolError::InvalidParam(format!("知识库 '{topic}' 不存在")))?;
        let st = kb::store::stats(&conn, tid, self.review_floor)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;

        let mut out = kb::bento::render_terminal(&st);
        if st.due_reviews > 0 {
            out.push_str(&format!(
                "\n🔁 到期该复习：{} 个节点（effective < {}，kb_learn 会优先安排）",
                st.due_reviews, self.review_floor
            ));
            if !st.due_review_names.is_empty() {
                let lines: Vec<String> = st
                    .due_review_names
                    .iter()
                    .map(|(n, e)| format!("  · {} (有效 {}%)", n, e))
                    .collect();
                out.push_str(&format!("\n{}", lines.join("\n")));
            }
        }
        out.push_str(&format!(
            "\n📈 遗忘曲线：平均有效掌握 {}% · 平均记忆保持率 {}% · 复习红线 {}",
            st.avg_mastery, st.avg_retention, self.review_floor
        ));
        if args.get("html").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut path = kb::bento_dir();
            path.push(format!("{}.html", sanitize_filename(&topic)));
            kb::bento::render_svg_bento(&st, &path)
                .map_err(|e| ToolError::ExecutionFailed(format!("Bento 渲染失败: {e}")))?;
            out.push_str(&format!("\nBento 面板 -> {}", path.display()));
        }
        Ok(out)
    }
}

/// 列出所有知识库
pub struct KbList;

#[async_trait::async_trait]
impl Tool for KbList {
    fn name(&self) -> String {
        "kb_list".into()
    }
    fn description(&self) -> String {
        "列出所有知识库及学习进度。无参数。".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![]
    }
    async fn execute(&self, _args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let rows =
            kb::store::list_topics(&conn).map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        if rows.is_empty() {
            return Ok(
                "还没有知识库。用 kb_create 创建（可先给主题或资料让 Agent 抽取知识点）。"
                    .to_string(),
            );
        }
        let lines: Vec<String> = rows
            .iter()
            .map(|(name, source, total, lit, avg)| {
                format!("- {name}（来源 {source}）：{lit}/{total} 点亮 · 平均掌握 {avg}%")
            })
            .collect();
        Ok(lines.join("\n"))
    }
}

/// 复位学习进度：清空掌握度/测验史/会话，保留知识结构
pub struct KbReset;

#[async_trait::async_trait]
impl Tool for KbReset {
    fn name(&self) -> String {
        "kb_reset".into()
    }
    fn description(&self) -> String {
        "复位知识库学习进度：掌握度/复习次数归零，清空测验记录与学习会话，保留知识点与关系结构。参数: topic。用于重新从头学习。".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::new(
            "topic",
            ParamType::String,
            "知识库名称",
            true,
        )]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        use crate::knowledge as kb;
        let topic = str_arg(&args, "topic")?;
        let conn = kb::open_db().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let tid = kb::store::topic_id(&conn, &topic)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
            .ok_or_else(|| ToolError::InvalidParam(format!("知识库 '{topic}' 不存在")))?;
        let (nodes, quiz, sessions) = kb::store::reset_topic_progress(&conn, tid)
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        Ok(format!(
            "✅ 学习进度已复位：「{topic}」\n   保留知识点 {nodes} 个（结构不变）\n   已清除测验记录 {quiz} 条 · 学习会话 {sessions} 次\n   掌握度全部归零，可用 kb_learn 从头开始学习。"
        ))
    }
}

fn str_arg(args: &Value, key: &str) -> Result<String, ToolError> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| ToolError::MissingParam(key.to_string()))
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => c,
            // Unicode 字母数字（中文/日韩文等）是合法文件名字符，保留原样
            c if c.is_alphanumeric() => c,
            // 空格/标点/路径分隔符/控制字符等仍替换为下划线
            _ => '_',
        })
        .collect()
}

// ---------------------------------------------------------------------------
// run_plugin 工具 — Agent 经 PluginRouter 调用插件（P28）
// ---------------------------------------------------------------------------

/// 调用已加载插件（Wasm 沙盒 / Markdown 技能）
pub struct RunPlugin;

#[async_trait::async_trait]
impl Tool for RunPlugin {
    fn name(&self) -> String {
        "run_plugin".to_string()
    }

    fn description(&self) -> String {
        "调用已加载的插件。name=__list__ 列出全部插件；SkillMd 插件返回其文档内容供阅读；Wasm 插件执行计算。".to_string()
    }

    fn parallel_safe(&self) -> bool {
        true // Router 内部 RwLock；Wasm 副作用由沙盒权限控制
    }

    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::new("name", ParamType::String, "插件名称（或 __list__）", true),
            ParamDef::new(
                "input",
                ParamType::String,
                "输入参数（JSON 字符串，可选）",
                false,
            ),
        ]
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            return Err(ToolError::MissingParam("name".into()));
        }

        let router = crate::plugin::global_router();

        if name == "__list__" {
            let descs = router.list_descriptors().await;
            if descs.is_empty() {
                return Ok(
                    "无已加载插件。将 .wasm/.md 放入 plugins/ 目录或配置 plugins/registry.toml。"
                        .to_string(),
                );
            }
            let lines: Vec<String> = descs
                .iter()
                .map(|d| {
                    format!(
                        "- {} [{}]{}: {}",
                        d.name,
                        d.source,
                        d.version
                            .as_deref()
                            .map(|v| format!(" v{v}"))
                            .unwrap_or_default(),
                        d.description
                    )
                })
                .collect();
            return Ok(format!("可用插件:\n{}", lines.join("\n")));
        }

        let input: Value = match args.get("input") {
            Some(v) if v.is_string() => serde_json::from_str(v.as_str().unwrap_or("{}"))
                .unwrap_or_else(|_| serde_json::json!({"raw": v})),
            Some(v) => v.clone(),
            None => serde_json::json!({}),
        };

        match router.call(&name, &input).await {
            Ok(out) if out.success => Ok(out.output),
            Ok(out) => Err(ToolError::ExecutionFailed(
                out.error.unwrap_or_else(|| "插件返回失败".into()),
            )),
            Err(e) => Err(ToolError::ExecutionFailed(e.to_string())),
        }
    }
}

/// 获取所有工具定义（内置 + MCP）
///
/// 从 GLOBAL_REGISTRY 动态生成 ToolDef，确保与注册表一致。
/// 未初始化时回退到内置注册表（含全部内置工具），而不是过时的
/// `default_tools()` 17 项快照 —— 后者会让依赖工具清单的调用方
/// （如 `select_tools`、系统提示词）漏掉 Office/PDF/kb_*/BCP 工具。
pub fn all_tool_defs() -> Vec<ToolDef> {
    if let Some(registry) = GLOBAL_REGISTRY.get() {
        crate::api::tools_from_registry(registry)
    } else {
        let registry = builtin_registry(&crate::core::Config::default());
        crate::api::tools_from_registry(&registry)
    }
}

/// 生成系统提示词中的紧凑工具清单（与注册表同步）
///
/// 只列工具名、每行 6 个，完整参数说明由每次请求的 `tools` 参数下发。
/// 三处硬编码过「共 17 个」的 system prompt 统一改用本函数，避免再次漂移。
pub fn tool_list_prompt() -> String {
    let defs = all_tool_defs();
    let mut out = format!("## 可用工具（共 {} 个）\n", defs.len());
    for chunk in defs.chunks(6) {
        out.push_str("- ");
        out.push_str(
            &chunk
                .iter()
                .map(|d| d.function.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
        out.push('\n');
    }
    out
}

/// MCP 连接报告，包含成功/失败的 Server 列表
#[derive(Default)]
pub struct McpConnectReport {
    pub connected_servers: Vec<String>,
    pub failed_servers: Vec<(String, String)>,
    pub total_tools: usize,
}

/// 创建包含内置工具 + MCP 远程工具的完整注册表
///
/// 返回 (registry, report)，report 包含各 MCP Server 的连接结果。
pub async fn full_registry(
    mcp_config: &crate::core::McpConfig,
) -> (ToolRegistry, McpConnectReport) {
    let config = GLOBAL_CONFIG.get().cloned().unwrap_or_default();
    let mut registry = builtin_registry(&config);
    let mut report = McpConnectReport {
        connected_servers: Vec::new(),
        failed_servers: Vec::new(),
        total_tools: 0,
    };

    if !mcp_config.enabled || mcp_config.servers.is_empty() {
        let _ = GLOBAL_REGISTRY.set(registry.clone());
        return (registry, report);
    }

    let mut manager = crate::mcp::McpAdapterManager::new();
    let mut mcp_tool_count: usize = 0;

    // 手动逐一连接每个 Server，收集成功/失败结果
    for (name, config) in &mcp_config.servers {
        match crate::mcp::McpAdapter::connect(name.clone(), config).await {
            Ok(adapter) => {
                let tool_count = adapter.tools().len(); // Vec 快照
                mcp_tool_count += tool_count;
                report
                    .connected_servers
                    .push(format!("{} ({} 工具)", name, tool_count));

                let parallel_safe = adapter.parallel_safe();
                let tool_parallel_config = adapter.tool_parallel_safe().clone();

                let adapter_arc = Arc::new(adapter);

                for tool_info in adapter_arc.tools() {
                    // Vec 快照迭代
                    let remote_tool = crate::mcp::McpRemoteTool::new(
                        name,
                        &tool_info.original_name,
                        tool_info.description.clone(),
                        tool_info.input_schema.clone(),
                        Arc::clone(&adapter_arc),
                        parallel_safe,
                        &tool_parallel_config,
                    );
                    registry = registry.register(remote_tool);
                }

                // ── MCP resources 包装为工具（resources/list 成功才注册两个）──
                let resource_source: Arc<dyn crate::mcp::McpResourceSource> =
                    adapter_arc.clone();
                crate::mcp::register_resource_tools(&registry, name, resource_source).await;

                // ── 工具列表热刷新：适配器 watch → ToolRegistry upsert/remove ──
                // 注册表克隆共享内部工具表，热同步结果对 GLOBAL_REGISTRY /
                // ACP base_registry（及以其为 fallback 的会话注册表）即时可见。
                let registry_for_watch = registry.clone();
                let adapter_for_watch = Arc::clone(&adapter_arc);
                let watch_server = name.clone();
                let per_tool_for_watch = tool_parallel_config.clone();
                let mut watch_rx = adapter_arc.subscribe_tools();
                tokio::spawn(async move {
                    // 初始快照已在上面注册，仅处理后续 list_changed 刷新
                    while watch_rx.changed().await.is_ok() {
                        let snapshot = watch_rx.borrow_and_update().clone();
                        crate::mcp::sync_server_tools(
                            &registry_for_watch,
                            &watch_server,
                            &adapter_for_watch,
                            &snapshot,
                            parallel_safe,
                            &per_tool_for_watch,
                        );
                    }
                });

                manager.adapters_mut().push(adapter_arc);
            }
            Err(e) => {
                report.failed_servers.push((name.clone(), e.to_string()));
                tracing::warn!("MCP [{}] 连接失败: {}", name, e);
            }
        }
    }

    report.total_tools = mcp_tool_count;
    let server_count = manager.adapters().len();

    // 保存 manager 到全局静态，以便进程退出时优雅关闭
    if let Err(_) = GLOBAL_MCP_MANAGER.set(manager) {
        tracing::warn!("GLOBAL_MCP_MANAGER 已存在（理论上不会发生）");
    }

    tracing::info!(
        "MCP 已就绪 · {} 个 Server · {} 个远程工具",
        server_count,
        mcp_tool_count,
    );

    // 启动后台健康检查任务（每 5 分钟检查一次，首次 30 秒后开始）
    if server_count > 0 {
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                interval.tick().await;
                if let Some(manager) = GLOBAL_MCP_MANAGER.get() {
                    for adapter in manager.adapters() {
                        if let Err(e) = adapter.health_check().await {
                            tracing::warn!("MCP [{}] 健康检查失败: {}", adapter.server_name(), e);
                            if let Err(re) = adapter.reconnect().await {
                                tracing::error!("MCP [{}] 重连失败: {}", adapter.server_name(), re);
                            }
                        }
                    }
                }
            }
        });
    }

    // ── WASM 插件注册（Tool 直挂，向后兼容）──
    // plugins_dir 相对路径锚定到 exe 目录，保证可移动部署
    let plugins_dir = crate::core::PathManager::detect()
        .resolve_runtime_path(&config.wasm.plugins_dir);
    if config.wasm.enabled {
        let plugins_dir_str = plugins_dir.to_string_lossy().to_string();
        let wasm_tools =
            crate::tools::wasm_plugin::load_plugins(&plugins_dir_str, &config.wasm);
        if !wasm_tools.is_empty() {
            registry = registry.register_all(wasm_tools);
        }
    }

    // ── PluginRouter 初始化（P28：registry.toml 显式声明优先；无配置时扫描 plugins/）──
    {
        let sandbox = crate::plugin::WasmSandboxConfig {
            max_memory: config.wasm.max_memory,
            timeout_ms: config.wasm.timeout_ms,
        };
        let n = crate::plugin::init_plugin_router(&plugins_dir, &sandbox).await;
        if n > 0 {
            tracing::info!("PluginRouter: {n} 个插件（run_plugin 工具可用）");
            registry = registry.register(crate::tools::builtin::RunPlugin);
        }
    }

    // 保存最终注册表到全局，供 all_tool_defs() 动态生成 ToolDef
    let _ = GLOBAL_REGISTRY.set(registry.clone());
    (registry, report)
}

/// 关闭所有 MCP 连接（释放子进程、关闭 SSE 等）
///
/// 应在进程退出前调用，确保 MCP Server 被优雅关闭。
pub async fn shutdown_mcp() {
    if let Some(manager) = GLOBAL_MCP_MANAGER.get() {
        manager.shutdown_all().await;
        tracing::info!("MCP 连接已关闭");
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 代理+直连都失败时，错误信息必须点名代理地址并给出关闭开关
    #[test]
    fn test_proxy_fallback_error_mentions_proxy_and_hint() {
        let msg = super::proxy_fallback_error(
            "socks5://127.0.0.1:7891",
            "error sending request",
            "connection refused",
        );
        assert!(msg.contains("socks5://127.0.0.1:7891"));
        assert!(msg.contains("error sending request"));
        assert!(msg.contains("connection refused"));
        assert!(msg.contains("web_fetch 设为 false"));
    }

    /// 知识图谱文件名清洗：中文/Unicode 字母数字保留，非法字符替换（修复：中文曾全部变下划线）
    #[test]
    fn test_sanitize_filename_unicode() {
        // 中文主题名原样保留
        assert_eq!(super::sanitize_filename("机器学习"), "机器学习");
        assert_eq!(super::sanitize_filename("数据结构与算法"), "数据结构与算法");
        // 空格/斜杠/标点/危险字符仍替换为下划线
        assert_eq!(
            super::sanitize_filename("数据结构/算法 v2"),
            "数据结构_算法_v2"
        );
        assert_eq!(super::sanitize_filename("a<b>:c"), "a_b__c");
        // ASCII 行为不变
        assert_eq!(super::sanitize_filename("a-B_3"), "a-B_3");
    }

    #[test]
    fn test_read_file_metadata() {
        let tool = ReadFile;
        assert_eq!(tool.name(), "read_file");
        assert!(tool.parallel_safe());
        assert!(tool.parameters().len() >= 2);
    }

    #[test]
    fn test_tool_list_prompt_matches_registry() {
        let prompt = super::tool_list_prompt();
        assert!(
            prompt.starts_with("## 可用工具（共 "),
            "工具清单标题格式不对:\n{prompt}"
        );
        assert!(prompt.contains("read_file"));
        assert!(
            prompt.contains("bcp_status"),
            "工具清单应包含 BCP 四工具:\n{prompt}"
        );
        assert!(prompt.contains("kb_create"), "工具清单应包含 kb_* 工具:\n{prompt}");
    }

    #[test]
    fn test_write_file_not_parallel_safe() {
        let tool = WriteFile;
        assert!(!tool.parallel_safe());
    }

    // ---- 路径边界校验回归（防 `..` 逃逸）----
    //
    // 早期实现用字符串 starts_with 校验、却拿未规范化的原始路径实际读盘，
    // `<ws>/../../secret` 可绕过。以下用例锁定修复后的行为。

    /// 取一个确定被允许的根目录（测试不假设 GLOBAL_WORKSPACE 的具体值，
    /// 也不依赖它是否已被其他测试 set —— 那是 OnceLock，与执行顺序相关）
    ///
    /// 返回前确保目录真实存在：`resolve_within_*` 的 canonicalize 探测会向上找
    /// 最近的已存在祖先，若根目录不存在（如 data_root 尚未创建），探测会爬出
    /// 根外（爬到 exe 同级的 deps/）并把界内路径误判为越界。
    fn root_for_test() -> PathBuf {
        let root = allowed_roots(true)
            .into_iter()
            .next()
            .expect("allowed_roots 不应为空");
        if !root.exists() {
            std::fs::create_dir_all(&root).expect("创建测试根目录失败");
        }
        root
    }

    #[test]
    fn test_lexical_normalize_resolves_dotdot() {
        let p = lexical_normalize(Path::new("C:/ws/../ws/src/./main.rs"));
        assert_eq!(p, PathBuf::from("C:/ws/src/main.rs"));
    }

    #[test]
    fn test_lexical_normalize_cannot_escape_root() {
        // 连续 `..` 不得弹到根之上（各平台用各自形态的根：Windows 盘符 / Unix `/`）
        #[cfg(windows)]
        {
            let p = lexical_normalize(Path::new("C:/../../etc/passwd"));
            assert_eq!(p, PathBuf::from("C:/etc/passwd"));
        }
        #[cfg(unix)]
        {
            let p = lexical_normalize(Path::new("/../../etc/passwd"));
            assert_eq!(p, PathBuf::from("/etc/passwd"));
        }
    }

    #[test]
    fn test_path_within_not_confused_by_sibling_prefix() {
        // `E:\lab2` 不应被判定为位于 `E:\lab` 之内
        assert!(!path_within(
            Path::new("E:/lab"),
            Path::new("E:/lab2/secret.txt")
        ));
        assert!(path_within(
            Path::new("E:/lab"),
            Path::new("E:/lab/src/main.rs")
        ));
    }

    #[test]
    fn test_path_within_is_case_insensitive_on_windows() {
        assert!(path_within(Path::new("E:/Lab"), Path::new("e:/lab/a.txt")));
    }

    #[test]
    fn test_resolve_within_workspace_accepts_inner_path() {
        let inner = format!("{}/src/lib.rs", root_for_test().to_string_lossy());
        assert!(resolve_within_workspace(&inner).is_ok());
    }

    #[test]
    fn test_resolve_within_workspace_rejects_dotdot_escape() {
        // 经典穿越：拼上足够多的 `..` 后以 /etc/passwd 结尾
        let escape = format!(
            "{}/../../../../../../etc/passwd",
            root_for_test().to_string_lossy()
        );
        assert!(
            resolve_within_workspace(&escape).is_err(),
            "路径逃逸必须被拦截: {escape}"
        );
    }

    #[test]
    fn test_resolve_within_workspace_rejects_absolute_outside() {
        // data_root(home/) 之外的系统目录。
        // 注意 `C:/...` 仅在 Windows 下是绝对路径，Unix 下会被当作相对名拼进工作区，
        // 因此各平台用各自形态的“绝对且在工作区外”路径。
        #[cfg(windows)]
        assert!(resolve_within_workspace("C:/Windows/System32/drivers/etc/hosts").is_err());
        #[cfg(unix)]
        assert!(resolve_within_workspace("/etc/passwd").is_err());
    }

    #[tokio::test]
    async fn test_read_file_tool_rejects_dotdot_escape() {
        let escape = format!(
            "{}/../../../../../../etc/passwd",
            root_for_test().to_string_lossy()
        );
        let args = serde_json::json!({ "path": escape });
        let err = ReadFile.execute(args).await.expect_err("必须拒绝越界读取");
        assert!(
            err.to_string().contains("超出允许的工作目录范围"),
            "错误信息应说明越界，实际: {err}"
        );
    }

    #[tokio::test]
    async fn test_write_file_tool_rejects_dotdot_escape() {
        // 先确保工作区已初始化，消除对其它测试执行顺序的依赖（GLOBAL_WORKSPACE 是
        // OnceLock，未 set 时 resolve_within_roots 报「工作目录未初始化」而非越界）。
        // set_workspace 内 set() 二次调用返回 Err 且被丢弃，故幂等、无副作用。
        let _ = crate::tools::set_workspace(root_for_test().to_string_lossy().to_string());
        let escape = format!("{}/../../evil_pwned.txt", root_for_test().to_string_lossy());
        let args = serde_json::json!({ "path": escape, "content": "pwned" });
        let err = WriteFile.execute(args).await.expect_err("必须拒绝越界写入");
        // 工作区已由本测试显式初始化，write_file 须经 resolve_within_roots(false)
        // 明确拒绝越界路径（lexical normalize 消解 `..` 后判定在根外）。
        assert!(
            err.to_string().contains("超出允许的工作目录范围"),
            "工作目录已初始化时应明确报越界，实际: {err}"
        );
    }

    #[tokio::test]
    async fn test_read_pdf_rejects_path_outside_workspace() {
        let _ = crate::tools::set_workspace(root_for_test().to_string_lossy().to_string());
        let escape = format!(
            "{}/../../../../outside.pdf",
            root_for_test().to_string_lossy()
        );
        let err = ReadPdf
            .execute(serde_json::json!({ "path": escape }))
            .await
            .expect_err("必须拒绝越界读取");
        assert!(
            err.to_string().contains("超出允许的工作目录范围"),
            "错误信息应说明越界，实际: {err}"
        );
    }

    #[tokio::test]
    async fn test_read_pdf_rejects_protected_file() {
        let root = root_for_test();
        let _ = crate::tools::set_workspace(root.to_string_lossy().to_string());
        let dir = root.join("pdf-protected-probe");
        std::fs::create_dir_all(&dir).expect("创建测试目录失败");
        let env = dir.join(".env");
        std::fs::write(&env, "X=1").expect("写入测试文件失败");

        let err = ReadPdf
            .execute(serde_json::json!({ "path": env.to_string_lossy() }))
            .await
            .expect_err("必须拒绝受保护文件");
        assert!(
            err.to_string().contains("受保护文件"),
            "错误信息应说明受保护，实际: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_read_pdf_relative_path_passes_workspace_check() {
        // 相对路径按工作目录解析：应通过边界校验，失败原因只能是 PDF 解析本身
        let root = root_for_test();
        let _ = crate::tools::set_workspace(root.to_string_lossy().to_string());
        let dir = root.join("pdf-relative-probe");
        std::fs::create_dir_all(&dir).expect("创建测试目录失败");
        std::fs::write(dir.join("fake.pdf"), b"%PDF-1.4\n%%EOF\n").expect("写入测试文件失败");

        match ReadPdf
            .execute(serde_json::json!({ "path": "pdf-relative-probe/fake.pdf" }))
            .await
        {
            // 关键：不能被判为越界 —— 说明相对路径已按工作目录解析并通过边界检查
            Err(e) => assert!(
                !e.to_string().contains("超出允许的工作目录范围"),
                "相对路径不应被判越界，实际: {e}"
            ),
            Ok(_) => {}
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_resolve_within_workspace_normalizes_inner_dotdot() {
        // 界内回退（如 src/../README.md）应被接受并归一化
        let inner = format!("{}/src/../README.md", root_for_test().to_string_lossy());
        let resolved = resolve_within_workspace(&inner).expect("界内路径应放行");
        assert!(resolved.to_string_lossy().contains("README.md"));
        assert!(!resolved.to_string_lossy().contains(".."));
    }

    #[test]
    fn test_data_root_not_allowed_when_strict() {
        // 写类工具传 include_data_root=false 时，data_root(home/) 必须被拒。
        // 语义边界：严格模式的允许根只有 GLOBAL_WORKSPACE；若 data_root 本就位于
        // ws 之内（生产可移动模式正是 ws/home/ 布局），严格模式物理上无法拒绝，
        // 此时放行才是正确行为 —— 断言随配置自适应，消除对全局量取值的顺序依赖。
        let data_root = crate::core::PathManager::detect().data_root().to_path_buf();
        let inside_home = format!("{}/evil.txt", data_root.to_string_lossy());
        let ws_includes_home = GLOBAL_WORKSPACE
            .get()
            .map(|ws| path_within(Path::new(ws), &data_root))
            .unwrap_or(false);
        if ws_includes_home {
            assert!(
                resolve_within_roots(&inside_home, false).is_ok(),
                "data_root 被 ws 包含时严格模式应放行"
            );
        } else {
            assert!(
                resolve_within_roots(&inside_home, false).is_err(),
                "严格模式下不得放行 data_root 内的写入"
            );
        }
        // 而宽松模式应放行。home/ 必须存在：canonicalize 探测遇不存在的根会爬升到
        // 已存在祖先（exe 同级 deps/）而误判越界（见 root_for_test 的注释）。
        let _ = std::fs::create_dir_all(&data_root);
        assert!(resolve_within_roots(&inside_home, true).is_ok());
    }

    #[test]
    fn test_run_command_not_parallel_safe() {
        let tool = RunCommand::new(None);
        assert!(!tool.parallel_safe());
    }

    #[test]
    fn test_search_content_parallel_safe() {
        let tool = SearchContent;
        assert!(tool.parallel_safe());
    }

    #[test]
    fn test_builtin_registry() {
        let reg = builtin_registry(&crate::core::Config::default());
        // 33 内置 + 4 个 BCP 上下文折叠工具（D23 P1）
        assert_eq!(reg.len(), 37);
        assert!(reg.get("kb_create").is_some());
        assert!(reg.get("kb_append").is_some());
        assert!(reg.get("kb_graph").is_some());
        assert!(reg.get("kb_learn").is_some());
        assert!(reg.get("kb_quiz").is_some());
        assert!(reg.get("kb_stats").is_some());
        assert!(reg.get("kb_list").is_some());
        assert!(reg.get("kb_reset").is_some());
        assert!(reg.get("read_pdf").is_some());
        assert!(reg.get("skill_manage").is_some());
        assert!(reg.get("memory").is_some());
        assert!(reg.get("read_file").is_some());
        assert!(reg.get("write_file").is_some());
        assert!(reg.get("run_command").is_some());
        assert!(reg.get("read_excel").is_some());
        assert!(reg.get("write_excel").is_some());
        assert!(reg.get("read_docx").is_some());
        assert!(reg.get("write_docx").is_some());
        assert!(reg.get("read_pptx").is_some());
        assert!(reg.get("search_content").is_some());
        assert!(reg.get("glob").is_some());
        assert!(reg.get("get_current_time").is_some());
        assert!(reg.get("run_skill").is_some());
        assert!(reg.get("skill_list").is_some());
        assert!(reg.get("skill_search").is_some());
        assert!(reg.get("skill_create").is_some());
        assert!(reg.get("skill_patch").is_some());
        assert!(reg.get("web_search").is_some());
        assert!(reg.get("web_fetch").is_some());
        assert!(reg.get("delegate_task").is_some());
        // BCP 上下文折叠工具组（D23 P1）
        assert!(reg.get("compress").is_some());
        assert!(reg.get("decompress").is_some());
        assert!(reg.get("search_context").is_some());
        assert!(reg.get("bcp_status").is_some());
    }

    #[test]
    fn test_parallel_safe_classification() {
        let reg = builtin_registry(&crate::core::Config::default());
        let safe = reg.parallel_safe_names();
        assert!(safe.iter().any(|s| s == "read_file"));
        assert!(safe.iter().any(|s| s == "search_content"));
        assert!(safe.iter().any(|s| s == "glob"));
        assert!(!safe.iter().any(|s| s == "write_file"));
        assert!(!safe.iter().any(|s| s == "run_command"));
    }

    #[test]
    fn test_dangerous_command_blocked() {
        let blocked = [
            "rm -rf /",
            "format C:",
            "shutdown /s",
            "net user hacker pwd /add",
        ];
        for cmd in &blocked {
            assert!(is_dangerous_command(cmd).is_some(), "应拦截: {}", cmd);
        }
        let allowed = [
            "cargo build",
            "npm install",
            "python main.py",
            "ls -la",
            "git status",
        ];
        for cmd in &allowed {
            assert!(is_dangerous_command(cmd).is_none(), "不应拦截: {}", cmd);
        }
    }

    #[test]
    fn test_dangerous_command_detected_in_chain_segments() {
        // 单 & 分隔（旧实现只切 ; | && ||，会漏判）、管道、换行、分号
        let blocked = [
            "git status & rm -rf /",
            "echo ok | rm -rf /",
            "echo ok\nrm -rf /",
            "echo ok; format C:",
        ];
        for cmd in blocked {
            assert!(is_dangerous_command(cmd).is_some(), "应拦截: {cmd}");
        }
    }

    #[test]
    fn test_whitelist_requires_exact_command_name() {
        let allowed = vec!["git".to_string(), "cargo".to_string()];
        assert!(command_allowed_by_whitelist("git status", &allowed));
        assert!(command_allowed_by_whitelist("/usr/bin/git log", &allowed));
        assert!(command_allowed_by_whitelist("cargo.exe build", &allowed));
        // 前缀相同的其它命令不再被放行
        assert!(!command_allowed_by_whitelist("gitx status", &allowed));
        assert!(!command_allowed_by_whitelist("cargo-foo build", &allowed));
    }

    #[test]
    fn test_protected_path_blocked() {
        let blocked = ["config.toml", ".env", "/etc/passwd", ".ssh/id_rsa"];
        for p in &blocked {
            assert!(is_protected_path(p), "应保护: {}", p);
        }
        let allowed = [
            "src/main.rs",
            "README.md",
            "output.txt",
            "data/config_backup.md",
        ];
        for p in &allowed {
            assert!(!is_protected_path(p), "不应保护: {}", p);
        }
    }

    #[test]
    fn test_untrusted_wrapping() {
        let content = "Hello World";
        let wrapped = format!("<untrusted>\n{}\n</untrusted>", content);
        assert!(wrapped.starts_with("<untrusted>"));
        assert!(wrapped.ends_with("</untrusted>"));
        assert!(wrapped.contains("Hello World"));
    }

    /// D26 P2：工作区按会话作用域解析，不再受进程级 GLOBAL_WORKSPACE 支配
    ///
    /// 两个作用域各指向一个临时目录，内容搜索 / glob / 相对路径边界
    /// 都必须只看到自己目录里的文件。
    #[tokio::test]
    async fn test_session_scope_workspace_isolates_tools() {
        use crate::core::{SessionScope, with_session_scope};

        let base = root_for_test();
        let dir_a = tempfile::tempdir_in(&base).expect("创建会话 A 目录失败");
        let dir_b = tempfile::tempdir_in(&base).expect("创建会话 B 目录失败");
        std::fs::write(dir_a.path().join("only_a.txt"), "needle_alpha_777").unwrap();
        std::fs::write(dir_b.path().join("only_b.txt"), "needle_beta_777").unwrap();

        let ctx = std::sync::Arc::new(std::sync::Mutex::new(crate::core::Context::new(
            "scope test",
        )));
        let make_scope = |dir: &Path| {
            std::sync::Arc::new(SessionScope {
                workspace: dir.to_string_lossy().replace('\\', "/"),
                context: std::sync::Arc::clone(&ctx),
            })
        };
        let norm = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();

        // search_content：A 只搜到自己的文件，B 搜不到 A 的内容
        let search_a = with_session_scope(make_scope(dir_a.path()), async {
            SearchContent
                .execute(serde_json::json!({"pattern": "needle_alpha_777"}))
                .await
                .expect("A 搜索应成功")
        })
        .await;
        assert!(search_a.contains("only_a.txt"), "A 应命中自己: {search_a}");
        assert!(
            !search_b_marker(&search_a),
            "A 不应看到 B 的目录: {search_a}"
        );

        let search_b = with_session_scope(make_scope(dir_b.path()), async {
            SearchContent
                .execute(serde_json::json!({"pattern": "needle_alpha_777"}))
                .await
                .expect("B 搜索应成功")
        })
        .await;
        assert!(
            search_b.contains("未找到匹配"),
            "B 不应搜到 A 的内容: {search_b}"
        );

        // glob：各自只列出本目录
        let glob_a = with_session_scope(make_scope(dir_a.path()), async {
            Glob.execute(serde_json::json!({"pattern": "**/*.txt"}))
                .await
                .expect("A glob 应成功")
        })
        .await;
        assert!(glob_a.contains("only_a.txt"), "A glob: {glob_a}");
        assert!(
            !glob_a.contains("only_b.txt"),
            "A glob 不应看到 B: {glob_a}"
        );

        // 相对路径基准 = 会话工作区
        let resolved = with_session_scope(make_scope(dir_a.path()), async {
            resolve_within_roots("rel.txt", false)
        })
        .await
        .expect("A 的相对路径应落在会话工作区内");
        let resolved_norm = norm(&resolved);
        assert!(
            resolved_norm.starts_with(&norm(dir_a.path())),
            "相对路径基准错误: {resolved_norm}"
        );
        assert!(resolved_norm.ends_with("/rel.txt"));

        // 绝对路径越界仍被拦截（A 的边界不因作用域而放宽）
        let b_file = dir_b.path().join("x.txt").to_string_lossy().to_string();
        let escaped = with_session_scope(make_scope(dir_a.path()), async {
            resolve_within_roots(&b_file, false)
        })
        .await;
        assert!(escaped.is_err(), "A 不应放行 B 目录下的绝对路径");
    }

    /// 回归：search_content / glob 不能靠 `starts_with` 前缀或 `..` 逃出工作区
    ///
    /// 旧实现只做 `path.to_lowercase().starts_with(workspace)`：
    /// - 工作区 `.../ws` 会放行同前缀兄弟目录 `.../ws_sibling`；
    /// - `../outside` 在字符串层仍以工作区开头，也能通过。
    #[tokio::test]
    async fn test_search_and_glob_reject_workspace_escape() {
        use crate::core::{SessionScope, with_session_scope};

        let base = root_for_test();
        let ws_dir = tempfile::tempdir_in(&base).expect("创建会话工作区失败");
        let ws_name = ws_dir
            .path()
            .file_name()
            .expect("临时目录应有名字")
            .to_string_lossy()
            .to_string();

        // 同前缀兄弟目录（旧 starts_with 会误放行）
        let sibling = base.join(format!("{ws_name}_sibling"));
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("secret.txt"), "sibling_secret_999").unwrap();

        // `..` 逃逸目标（同样位于 base 下）
        let outside = tempfile::tempdir_in(&base).expect("创建越界目录失败");
        std::fs::write(outside.path().join("outside.txt"), "outside_secret_999").unwrap();

        let ctx = std::sync::Arc::new(std::sync::Mutex::new(crate::core::Context::new(
            "escape test",
        )));
        let scope = std::sync::Arc::new(SessionScope {
            workspace: ws_dir.path().to_string_lossy().replace('\\', "/"),
            context: ctx,
        });

        let sibling_file = sibling.join("secret.txt").to_string_lossy().to_string();
        let err = with_session_scope(scope.clone(), async {
            SearchContent
                .execute(serde_json::json!({
                    "pattern": "sibling_secret_999",
                    "path": sibling_file,
                }))
                .await
        })
        .await;
        assert!(err.is_err(), "search_content 不应放行同前缀兄弟目录");

        let err = with_session_scope(scope.clone(), async {
            Glob.execute(serde_json::json!({
                "pattern": "**/*.txt",
                "path": sibling.to_string_lossy().to_string(),
            }))
            .await
        })
        .await;
        assert!(err.is_err(), "glob 不应放行同前缀兄弟目录");

        let outside_name = outside
            .path()
            .file_name()
            .expect("越界目录应有名字")
            .to_string_lossy()
            .to_string();
        let dotdot = format!("../{outside_name}");
        let err = with_session_scope(scope.clone(), async {
            SearchContent
                .execute(serde_json::json!({
                    "pattern": "outside_secret_999",
                    "path": dotdot,
                }))
                .await
        })
        .await;
        assert!(err.is_err(), "search_content 不应放行 `..` 逃逸");

        let err = with_session_scope(scope, async {
            Glob.execute(serde_json::json!({
                "pattern": "**/*.txt",
                "path": format!("../{outside_name}"),
            }))
            .await
        })
        .await;
        assert!(err.is_err(), "glob 不应放行 `..` 逃逸");
    }

    /// 辅助断言：搜索结果里是否出现了另一个会话的目录名
    fn search_b_marker(output: &str) -> bool {
        output.contains("only_b.txt")
    }

    // -----------------------------------------------------------------------
    // 2.3 SSRF：混淆写法、内网段、IPv6、重定向与扩展名
    // -----------------------------------------------------------------------

    #[test]
    fn test_ip_is_blocked_ranges() {
        use std::net::IpAddr;
        let blocked = [
            "127.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("测试 IP 应可解析");
            assert!(ip_is_blocked(ip), "应拦截: {raw}");
        }

        let allowed = [
            "93.184.216.34",
            "8.8.8.8",
            "100.128.0.1",
            "172.32.0.1",
            "2606:2800:220:1:248:1893:25c8:1946",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("测试 IP 应可解析");
            assert!(!ip_is_blocked(ip), "不应拦截: {raw}");
        }
    }

    /// WHATWG URL 解析会把 127.1 / 0x7f.0.0.1 / 2130706433 / 0177.0.0.1
    /// 统一规范成点分十进制，因此入口只需按 IpAddr 判断即可覆盖这些绕过写法
    #[tokio::test]
    async fn test_ssrf_blocks_obfuscated_and_private_hosts() {
        let blocked = [
            "http://127.1/",
            "http://0x7f.0.0.1/",
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://[::1]/",
            "http://0.0.0.0/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://172.16.0.1/",
            "http://169.254.169.254/",
            "http://100.64.0.1/",
            "http://user:pw@10.0.0.1/",
            "http://localhost/",
            "http://app.localhost/",
            "http://metadata.google.internal/",
            "http://metadata.azure.com/",
        ];
        for raw in blocked {
            let url = reqwest::Url::parse(raw).expect("测试 URL 应可解析");
            let err = ensure_host_allowed(&url)
                .await
                .expect_err(&format!("应拦截: {raw}"));
            assert!(
                err.contains("⛔ SSRF: 不允许访问内网地址"),
                "{raw} -> {err}"
            );
        }
    }

    /// 公网 IP 字面量不触发 DNS，直接放行
    #[tokio::test]
    async fn test_ssrf_allows_public_ip_literal() {
        let url = reqwest::Url::parse("http://93.184.216.34/index.html").unwrap();
        ensure_host_allowed(&url).await.expect("公网 IP 应放行");
    }

    /// 二进制扩展名在发出请求前就被拒绝（含重定向后的目标）
    #[tokio::test]
    async fn test_fetch_rejects_blocked_extension() {
        let client = reqwest::Client::new();
        let err = fetch_following_redirects(&client, "https://example.com/a.PDF?x=1")
            .await
            .expect_err("应拒绝 .pdf");
        assert!(err.contains(".pdf"), "{err}");
        assert!(err.contains("web_fetch 仅支持文本网页"), "{err}");
    }

    #[test]
    fn test_command_reads_protected_file_matches_existing_path() {
        let dir = tempfile::tempdir_in(root_for_test()).expect("创建临时目录失败");
        let env_file = dir.path().join(".env");
        std::fs::write(&env_file, "SECRET=placeholder\n").unwrap();
        let abs = env_file.to_string_lossy().to_string();

        // 存在的绝对路径 → 拦截
        assert!(command_reads_protected_file(&format!("cat {abs}")).is_some());
        // 引号包裹同样识别
        assert!(command_reads_protected_file(&format!("cat \"{abs}\"")).is_some());

        // 不存在的受保护路径 → 放行
        let missing = format!("{abs}.missing");
        assert!(command_reads_protected_file(&format!("cat {missing}")).is_none());
        // 同一文件但写成普通文件 → 放行
        let plain = dir.path().join("notes.txt");
        std::fs::write(&plain, "hello").unwrap();
        assert!(command_reads_protected_file(&format!("cat {}", plain.display())).is_none());
    }

    #[test]
    fn test_check_command_security_shared_by_acp_proxy() {
        let err = check_command_security("rm -rf /").expect_err("危险命令应被拦截");
        assert!(err.contains("命令被拦截"), "{err}");
        assert!(check_command_security("cargo test").is_ok());
    }

    #[test]
    fn test_command_reads_protected_file_skips_literals_and_globs() {
        // 纯字面量（无路径分隔符）不拦，避免 echo .env 误报
        assert!(command_reads_protected_file("echo .env").is_none());
        // 通配符 / 变量不拦
        assert!(command_reads_protected_file("ls *.env").is_none());
        assert!(command_reads_protected_file("cat $CONFIG_DIR/.env").is_none());
        // 普通命令不受影响
        assert!(command_reads_protected_file("cargo test").is_none());
    }

    #[test]
    fn test_blocked_url_extension_uses_path_only() {
        let url = reqwest::Url::parse("https://example.com/page.html?file=report.pdf").unwrap();
        assert_eq!(blocked_url_extension(&url), None, "查询参数不应误判");
        let url = reqwest::Url::parse("https://example.com/dir.zip").unwrap();
        assert_eq!(blocked_url_extension(&url).as_deref(), Some("zip"));
    }

    /// 在临时工作区作用域内执行 search_content（工具要求工作区已绑定）
    async fn search_in(dir: &std::path::Path, args: Value) -> Result<String, ToolError> {
        let scope = Arc::new(crate::core::SessionScope {
            workspace: dir.to_string_lossy().replace('\\', "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
        });
        crate::core::with_session_scope(scope, async move { SearchContent.execute(args).await })
            .await
    }

    /// 4.1：context_lines 输出能一眼分清命中行（:）与上下文行（-），
    /// 「处匹配」只统计命中行；context_lines=0 的格式保持不变
    #[tokio::test]
    async fn test_search_content_context_lines_marked() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let file = dir.path().join("hit.txt");
        let lines: Vec<String> = (1..=10)
            .map(|i| {
                if i == 5 {
                    "needle".to_string()
                } else {
                    format!("line{i}")
                }
            })
            .collect();
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        let path = file.to_string_lossy().to_string();

        let out = search_in(
            dir.path(),
            serde_json::json!({
                "pattern": "needle",
                "path": path,
                "context_lines": 2,
                "max_results": 10,
            }),
        )
        .await
        .expect("搜索应成功");
        // 命中行用 ':' 分隔，上下文行用 '-' 分隔
        assert!(
            out.contains(&format!("{path}:5:needle")),
            "命中行格式: {out}"
        );
        assert!(
            out.contains(&format!("{path}-3-line3")),
            "上文行格式: {out}"
        );
        assert!(
            out.contains(&format!("{path}-7-line7")),
            "下文行格式: {out}"
        );
        assert!(out.contains("找到 1 处匹配"), "只统计命中行: {out}");

        // context_lines=0：输出格式保持原样（全为命中行 ':' 形式）
        let plain = search_in(
            dir.path(),
            serde_json::json!({
                "pattern": "needle",
                "path": path,
                "context_lines": 0,
            }),
        )
        .await
        .expect("搜索应成功");
        assert!(plain.contains(&format!("{path}:5:needle")), "{plain}");
        assert!(
            !plain.contains(&format!("{path}-")),
            "不应出现上下文行: {plain}"
        );
        assert!(plain.contains("找到 1 处匹配"), "{plain}");
    }

    /// 4.1：max_results 只统计命中行，不被上下文行占满
    #[tokio::test]
    async fn test_search_content_max_results_counts_matches_only() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let file = dir.path().join("many.txt");
        let lines: Vec<String> = (1..=10)
            .map(|i| {
                if i % 2 == 0 {
                    format!("needle{i}")
                } else {
                    format!("line{i}")
                }
            })
            .collect();
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        let path = file.to_string_lossy().to_string();

        let out = search_in(
            dir.path(),
            serde_json::json!({
                "pattern": "needle",
                "path": path,
                "context_lines": 1,
                "max_results": 2,
            }),
        )
        .await
        .expect("搜索应成功");

        assert!(out.contains("找到 2 处匹配"), "应只统计 2 处命中: {out}");
        assert_eq!(
            out.matches("needle").count(),
            2,
            "上下文行不应挤占 max_results: {out}"
        );
    }
}
