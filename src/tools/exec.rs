//! 命令执行工具：run_command / run_commands / get_current_time
//!
//! - `run_command`：一次性 spawn（孤儿管道 250ms 宽限 + 进程树收尾），可选常驻 shell
//! - `run_commands`：批量执行（默认并行 4），输出逐条截断
//! - 极简只读命令（pwd / echo / cat 单文件）走进程内快路径，语义与 shell 对齐

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::tools::{ParamDef, ParamType, Tool, ToolError, get_optional_string, get_string_arg};

use super::persistent_shell::{ShellFailure, run_persistent};
use super::registry_ext::GLOBAL_CONFIG;
use super::security::{check_command_hard, check_command_security, is_protected_path};
use super::workspace::{current_workspace, resolve_within_roots};

// ---------------------------------------------------------------------------
// 通用：安全检查 / shell 构造 / 一次性执行
// ---------------------------------------------------------------------------

/// 与 dispatcher 的审批闸门口径一致：闸门生效（非 legacy）时只做硬检查
fn command_security_verdict(command: &str) -> Result<(), String> {
    let gate_active = crate::core::current_scope().is_some_and(|s| s.approval_gate_active);
    if gate_active {
        check_command_hard(command)
    } else {
        check_command_security(command)
    }
}

/// 构造 shell 命令（env / PATH / secrets / 代理 / cwd 全部配好，尚未 spawn）
///
/// `proxy_url` 为 `None` 时不注入代理环境变量（区别于「代理为空字符串」）。
fn build_shell_command(
    command: &str,
    proxy_url: Option<&str>,
    cwd: Option<&str>,
) -> tokio::process::Command {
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
    // Windows：先切 UTF-8 代码页（默认 936/GBK 会把中文输出变成乱码字节）。
    // 前缀只影响代码页，命令本身的退出码仍是最后一条命令的。
    #[cfg(target_os = "windows")]
    if !command.is_empty() {
        cmd.arg(flag).arg(format!("chcp 65001>nul & {command}"));
    } else {
        cmd.arg(flag).arg(command);
    }
    #[cfg(not(target_os = "windows"))]
    cmd.arg(flag).arg(command);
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
    // Secrets 注入：只注入用户经 `rhermes secret set` 显式存下的键
    // （名单见 <exe_dir>/secrets.keys）；provider API key 等其它 .env 键不进
    // 子进程环境，避免 `printenv` 导出全部密钥。值只出现在子进程环境里，
    // 不进对话上下文；.env 本身在受保护文件名单里。
    for (k, v) in crate::core::secrets::load_injectable_secrets(
        &crate::core::secrets::env_file_path(),
        &crate::core::secrets::keys_file_path(),
    ) {
        cmd.env(k, v);
    }
    // 重要：必须断开 stdin，否则子进程会抢走 TUI 的键盘输入
    cmd.stdin(std::process::Stdio::null());

    // 注入代理环境变量（如果配置了 command 代理）
    if let Some(proxy) = proxy_url {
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
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd
}

/// 直接子进程退出后，等输出管道自然 EOF 的宽限时间。
///
/// 被执行的命令可能留下「孤儿管道」：后台孙进程继承了 stdout/stderr，直接子进程
/// （cmd.exe / sh）退出后管道仍不 EOF。旧实现用 `Command::output()` 会一直等，
/// 把一次 run_command 拖到超时（几十秒）。这里只等这么短，到期就杀进程树。
const ORPHAN_PIPE_GRACE: Duration = Duration::from_millis(250);

/// stdout/stderr 各自的硬上限（10 MB）：`yes` 这类无限输出不能吃满内存
const OUTPUT_CAP_BYTES: usize = 10 * 1024 * 1024;

/// 孤儿判定轮询间隔
const ORPHAN_POLL_STEP: Duration = Duration::from_millis(25);

/// 杀掉整棵进程树（直接子进程 + 它留下的后台孙进程），返回是否有进程被成功结束
///
/// - Unix：`process_group(0)` 让子进程自成进程组，`kill -9 -<pid>` 整组 SIGKILL；
/// - Windows：根进程还活着时先 `taskkill /T /F`；根已退出（孤儿管道场景）时，
///   `taskkill /T` 对已死 pid 是空操作，改为**按 ParentProcessId 关系枚举后代逐个杀**。
///   Windows 进程退出后 PPID 仍保留原父 pid（不会像 Unix 那样被 init 收养），
///   所以从根 pid 出发仍能找回它遗留的后代。
pub(crate) async fn kill_process_tree(pid: u32, root_alive: bool) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        // 根还活着：`/T` 一次带走整棵树，不必再枚举（枚举要起 PowerShell，几百毫秒）。
        // 根已退出（孤儿管道）时**跳过**按旧 pid 的 `/T`：PID 可能已被系统复用，
        // 那样会误杀无关进程树；只按 PPID 关系枚举它遗留的后代。
        if root_alive && windows_taskkill(&["/PID", &pid.to_string(), "/T", "/F"]).await {
            return true;
        }
        // 根已退出（孤儿管道）：按 PPID 关系枚举后代逐个杀
        let mut killed = false;
        for child in windows_descendants(pid).await {
            if windows_taskkill(&["/PID", &child.to_string(), "/T", "/F"]).await {
                killed = true;
            }
        }
        killed
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = root_alive; // Unix 侧整组 kill 不区分根进程死活，参数仅为 Windows 分支保留
        tokio::process::Command::new("kill")
            .args(["-9", &format!("-{pid}")])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Windows：执行一次 taskkill，返回是否成功
#[cfg(target_os = "windows")]
async fn windows_taskkill(args: &[&str]) -> bool {
    tokio::process::Command::new("taskkill")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Windows：枚举 `root` 的全部后代 pid（广度优先，含孙进程）
///
/// 用 PowerShell 读一次进程表（Get-CimInstance Win32_Process），拿 PID/PPID 建图。
/// 根进程已退出也能工作：子进程的 PPID 字段仍指向原父 pid。
#[cfg(target_os = "windows")]
async fn windows_descendants(root: u32) -> Vec<u32> {
    use std::collections::{HashMap, HashSet, VecDeque};

    let mut cmd = tokio::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId),$($_.ParentProcessId)\" }",
    ]);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(out) = tokio::time::timeout(Duration::from_secs(8), cmd.output()).await else {
        return Vec::new();
    };
    let Ok(out) = out else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((pid, ppid)) = line.split_once(',') else {
            continue;
        };
        if let (Ok(pid), Ok(ppid)) = (pid.trim().parse::<u32>(), ppid.trim().parse::<u32>()) {
            children.entry(ppid).or_default().push(pid);
        }
    }

    let mut result = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    queue.push_back(root);
    while let Some(parent) = queue.pop_front() {
        if let Some(kids) = children.get(&parent) {
            for &kid in kids {
                if kid != root && seen.insert(kid) {
                    result.push(kid);
                    queue.push_back(kid);
                }
            }
        }
    }
    result
}

/// 后台把 pipe 读到共享缓冲：grace 到期时也能保留已经读到的输出
/// 两个管道缓冲当前累计字节数（孤儿判定的"进展"指标）
fn pipe_bytes(stdout: &Arc<Mutex<Vec<u8>>>, stderr: &Arc<Mutex<Vec<u8>>>) -> usize {
    let a = stdout.lock().map(|g| g.len()).unwrap_or(0);
    let b = stderr.lock().map(|g| g.len()).unwrap_or(0);
    a + b
}

fn spawn_pipe_reader<R>(
    mut reader: R,
    buf: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // 超过硬上限后继续读（排空管道，别让子进程阻塞）但不再累积
                    if let Ok(mut guard) = buf.lock() {
                        if guard.len() >= OUTPUT_CAP_BYTES {
                            truncated.store(true, Ordering::Relaxed);
                        } else {
                            let room = OUTPUT_CAP_BYTES - guard.len();
                            if n > room {
                                truncated.store(true, Ordering::Relaxed);
                            }
                            guard.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
        }
    })
}

/// 一次性执行的结果
struct OneShotOutput {
    code: i32,
    ok: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// 是否检测到残留子进程占用管道
    orphans_killed: bool,
    /// 树杀是否真的成功（false = 未能结束，文案如实说明）
    orphans_cleanup_ok: bool,
    /// 输出是否因超过 10 MB 上限被截断
    output_truncated: bool,
}

/// 一次性 spawn 执行命令（孤儿管道 + 进程树收尾）
async fn run_one_shot(
    command: &str,
    proxy_url: Option<&str>,
    timeout_secs: u64,
    cwd: Option<&str>,
) -> Result<OneShotOutput, ToolError> {
    let mut cmd = build_shell_command(command, proxy_url, cwd);
    // 自己 spawn + 分别读 stdout/stderr：不再让 `Command::output()` 死等管道 EOF。
    // kill_on_drop 兜底（超时/取消时 Child 被 drop 也会发 kill）。
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // 子进程自成进程组：kill(-pid) 能一次杀掉它和它留下的后台进程
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::ExecutionFailed(format!("命令执行失败: {e}")))?;
    let pid = child.id().unwrap_or(0);

    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let output_truncated = Arc::new(AtomicBool::new(false));
    let mut out_reader = child.stdout.take().map(|s| {
        spawn_pipe_reader(
            s,
            Arc::clone(&stdout_buf),
            Arc::clone(&output_truncated),
        )
    });
    let mut err_reader = child.stderr.take().map(|s| {
        spawn_pipe_reader(
            s,
            Arc::clone(&stderr_buf),
            Arc::clone(&output_truncated),
        )
    });

    // 等直接子进程退出（总超时口径不变）
    let status = match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            kill_process_tree(pid, true).await;
            return Err(ToolError::ExecutionFailed(format!("命令执行失败: {e}")));
        }
        Err(_) => {
            // 超时：根仍活着，杀整棵树（含孙进程），文案保持兼容
            kill_process_tree(pid, true).await;
            let _ = child.kill().await;
            return Err(ToolError::ExecutionFailed(format!(
                "命令超时（{timeout_secs}s），子进程已终止"
            )));
        }
    };

    // 直接子进程已退出，但管道可能仍被后台孙进程持有（孤儿管道）。
    // 判据是**连续 ORPHAN_PIPE_GRACE 期间零字节进展**：大输出仍在流动时不误判，
    // 只有完全静默才 kill 树并放弃读取。另设 30s 兜底，防止永远吐字节的进程卡住。
    let mut orphans_killed = false;
    let mut orphans_cleanup_ok = true;
    {
        let mut last_len = pipe_bytes(&stdout_buf, &stderr_buf);
        let mut idle = Duration::ZERO;
        let started = tokio::time::Instant::now();
        loop {
            let readers_done = out_reader
                .as_ref()
                .map(|h| h.is_finished())
                .unwrap_or(true)
                && err_reader
                    .as_ref()
                    .map(|h| h.is_finished())
                    .unwrap_or(true);
            if readers_done {
                break;
            }
            tokio::time::sleep(ORPHAN_POLL_STEP).await;
            let len = pipe_bytes(&stdout_buf, &stderr_buf);
            if len > last_len {
                last_len = len;
                idle = Duration::ZERO;
            } else {
                idle += ORPHAN_POLL_STEP;
            }
            let drained_too_long = started.elapsed() > Duration::from_secs(30);
            if idle >= ORPHAN_PIPE_GRACE || drained_too_long {
                if let Some(handle) = out_reader.take() {
                    handle.abort();
                }
                if let Some(handle) = err_reader.take() {
                    handle.abort();
                }
                // 直接子进程已退出：跳过已死 pid 的 `/T`，只枚举后代
                orphans_cleanup_ok = kill_process_tree(pid, false).await;
                orphans_killed = true;
                break;
            }
        }
    }

    let stdout = stdout_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let stderr = stderr_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    Ok(OneShotOutput {
        code: status.code().unwrap_or(-1),
        ok: status.success(),
        stdout,
        stderr,
        orphans_killed,
        orphans_cleanup_ok,
        output_truncated: output_truncated.load(Ordering::Relaxed),
    })
}

/// 把执行结果渲染成模型可读文本（`[stdout]` / `[stderr]` / `[退出码: N]`）
/// 子进程字节 → 文本：优先 UTF-8；Windows 上非 UTF-8 输出按 GBK 兜底
///
/// Windows 默认代码页常是 936（GBK）：老程序或未切 65001 的片段会输出 GBK 字节，
/// 直接 `from_utf8_lossy` 会把中文全变成替换符。
fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            #[cfg(target_os = "windows")]
            {
                let (cow, _, _) = encoding_rs::GBK.decode(bytes);
                cow.into_owned()
            }
            #[cfg(not(target_os = "windows"))]
            {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }
}

fn render_output(
    stdout: &[u8],
    stderr: &[u8],
    code: i32,
    ok: bool,
    orphans_killed: bool,
    orphans_cleanup_ok: bool,
    output_truncated: bool,
) -> String {
    let mut result = String::new();
    let stdout = decode_output(stdout);
    let stderr = decode_output(stderr);
    if !stdout.is_empty() {
        result.push_str(&format!("[stdout]\n{stdout}"));
    }
    if !stderr.is_empty() {
        result.push_str(&format!("[stderr]\n{stderr}"));
    }
    if !ok {
        result.push_str(&format!("\n[退出码: {code}]"));
    }
    if output_truncated {
        result.push_str("
[输出超过 10 MB，已截断（仅保留前 10 MB）]");
    }
    if orphans_killed {
        if orphans_cleanup_ok {
            result.push_str("\n[残留子进程占用输出管道，已强制结束（输出可能不完整）]");
        } else {
            result.push_str(
                "\n[残留子进程占用输出管道，但未能结束残留进程（输出可能不完整）]",
            );
        }
    }
    if result.is_empty() {
        result = "命令执行完毕（无输出）".into();
    }
    result
}

// ---------------------------------------------------------------------------
// 内置快路径（极简只读命令）
//
// 只有「无 shell 元字符 + 命令在极小白名单 + 参数形态简单」才走进程内实现；
// 其余一律回落真 shell，保证语义不变。受保护文件与工作区边界照旧校验。
// ---------------------------------------------------------------------------

static FAST_PATH_HITS: AtomicU64 = AtomicU64::new(0);

/// 内置快路径命中次数（测试/诊断用）
pub fn builtin_fast_path_hits() -> u64 {
    FAST_PATH_HITS.load(Ordering::Relaxed)
}

/// 命令里是否含 shell 元字符（含则绝不走快路径）
fn has_shell_metachar(command: &str) -> bool {
    command.chars().any(|c| {
        matches!(
            c,
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '{' | '}' | '$' | '`' | '%' | '*'
                | '?' | '!' | '^' | '"' | '\'' | '#' | '\n' | '\r' | '\t'
        )
    })
}

/// 尝试内置快路径；返回 `None` = 回落真 shell
fn try_builtin_fast_path(command: &str, cwd: Option<&str>) -> Option<Result<String, ToolError>> {
    if has_shell_metachar(command) {
        return None;
    }
    let trimmed = command.trim();
    let mut parts = trimmed.split_whitespace();
    let name = parts.next()?;
    let rest: Vec<&str> = parts.collect();

    let result = match name {
        // pwd：输出 shell 会用的工作目录
        "pwd" if rest.is_empty() => {
            let dir = cwd
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok())?;
            format!("{}\n", dir.display())
        }
        // echo：仅做空格连接（不解释转义，与最简用法一致）
        "echo" => format!("{}\n", rest.join(" ")),
        // cat：只接受单个文件参数；读不到 / 越界 / 受保护都回落或拒绝
        //
        // 相对路径以 `cwd` 参数为基准（不是工作区根）——`run_command("cat a.txt", cwd="sub")`
        // 必须读 sub/a.txt，与 shell 语义一致；拿不准就回落 shell。
        "cat" if rest.len() == 1 => {
            let raw = rest[0];
            let base = cwd.map(std::path::Path::new);
            let candidate = match base {
                Some(dir) if !std::path::Path::new(raw).is_absolute() => dir.join(raw),
                _ => std::path::PathBuf::from(raw),
            };
            let resolved = match resolve_within_roots(&candidate.to_string_lossy(), true) {
                Ok(p) => p,
                // 越界：回落 shell，让 shell 报它自己的错误（语义不变）
                Err(_) => return None,
            };
            let resolved_str = resolved.to_string_lossy().to_string();
            if is_protected_path(&resolved_str) {
                // 明确拒绝（shell 路径本身也会被读保护检查拦，这里保持同口径）
                return Some(Err(ToolError::ExecutionFailed(
                    "⛔ 安全策略: 不允许读取密钥文件".to_string(),
                )));
            }
            match std::fs::read_to_string(&resolved) {
                Ok(content) => content,
                // 读失败（不存在/目录/非 UTF-8）：回落 shell
                Err(_) => return None,
            }
        }
        _ => return None,
    };

    FAST_PATH_HITS.fetch_add(1, Ordering::Relaxed);
    tracing::debug!("run_command 内置快路径命中: {trimmed}");
    Some(Ok(result))
}

// ---------------------------------------------------------------------------
// run_command — 非并行安全（副作用）
// ---------------------------------------------------------------------------

/// 常驻 shell 的会话 key：会话身份（SessionScope: workspace + memory_scope）+ cwd。
///
/// - 同 key 复用同一个 shell → 会话内 `cd` / 环境变量保留；
/// - cwd 参数或会话身份变化 → 新 key → 新 shell，参数不会被静默丢弃、也不串会话。
fn persistent_shell_key(cwd: Option<&str>) -> String {
    let cwd = cwd.unwrap_or("");
    match crate::core::current_scope() {
        Some(scope) => format!("{}|{}|{}", scope.workspace, scope.memory_scope, cwd),
        None => format!("global||{cwd}"),
    }
}

pub struct RunCommand {
    proxy_url: Option<String>,
    /// 是否使用常驻 shell（`[agent] persistent_shell`）
    persistent: bool,
}

impl RunCommand {
    pub fn new(proxy_url: Option<String>) -> Self {
        Self {
            proxy_url,
            persistent: false,
        }
    }

    /// 开启常驻 shell（由注册表按配置传入）
    pub fn with_persistent(mut self, persistent: bool) -> Self {
        self.persistent = persistent;
        self
    }

    /// 常驻 shell 的构建器：cmd /V:ON /Q /D /K 或 sh
    fn persistent_command_builder(&self, cwd: Option<&str>) -> tokio::process::Command {
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let mut c = tokio::process::Command::new("cmd");
            // /V:ON → 延迟展开 !ERRORLEVEL!；/Q 关命令回显；/D 跳过 AutoRun；/K 常驻
            c.args(["/V:ON", "/Q", "/D", "/K"]);
            // 提示符压成一个空格（空 PROMPT 会回落到默认 $P$G，仍会回显路径）
            c.env("PROMPT", "$S");
            c
        };
        #[cfg(not(target_os = "windows"))]
        let mut cmd = {
            let mut c = tokio::process::Command::new("sh");
            c.env("PS1", "");
            c
        };
        // 复用一次性路径的 PATH / secrets / 代理设置（不含 -c 参数）
        let base = build_shell_command("", self.proxy_url.as_deref(), cwd);
        // tokio Command 不提供通用克隆；逐项搬运环境变量与工作目录
        for (k, v) in base.as_std().get_envs() {
            match v {
                Some(v) => {
                    cmd.env(k, v);
                }
                None => {
                    cmd.env_remove(k);
                }
            }
        }
        if let Some(dir) = base.as_std().get_current_dir() {
            cmd.current_dir(dir);
        }
        cmd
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

        // 安全检查：危险模式 → 命令链/元字符 → 受保护文件 → 白名单。
        // Approval Gate 对当前会话生效时（非 legacy），白名单已由闸门先行裁决
        // （命中→放行、未命中→询问/拒绝），此处只做不可绕过的硬性检查，
        // 避免「用户点了允许却被旧白名单分支二次拦截」。
        if let Err(msg) = command_security_verdict(&command) {
            return Err(ToolError::ExecutionFailed(msg));
        }

        let timeout = args.get("timeout").and_then(|v| v.as_u64()).unwrap_or(60);
        let cwd = get_optional_string(&args, "cwd").or_else(current_workspace);

        // 3b：极简只读命令走进程内实现。
        // 常驻 shell 下禁用（`cd` 会改变 shell 的 cwd，pwd/cat 相对路径必须由 shell 解释）。
        if !self.persistent {
            if let Some(fast) = try_builtin_fast_path(&command, cwd.as_deref()) {
                return fast;
            }
        }

        // 3a：可选常驻 shell（默认关闭）。超时/损坏 → 会话丢弃并重建，本次报超时/错误。
        if self.persistent {
            let builder_cwd = cwd.clone();
            let shell_key = persistent_shell_key(cwd.as_deref());
            match run_persistent(
                || self.persistent_command_builder(builder_cwd.as_deref()),
                &shell_key,
                &command,
                Duration::from_secs(timeout),
            )
            .await
            {
                Ok(out) => {
                    return Ok(render_output(
                        &out.output,
                        &[],
                        out.code,
                        out.code == 0,
                        false,
                        true,
                        false,
                    ));
                }
                Err(ShellFailure::Timeout) => {
                    return Err(ToolError::ExecutionFailed(format!(
                        "命令超时（{timeout}s），子进程已终止"
                    )));
                }
                Err(ShellFailure::Io(e)) => {
                    // 常驻 shell 起不来：回落一次性路径（工具仍可用）
                    tracing::warn!("常驻 shell 不可用，回落一次性执行: {e}");
                }
            }
        }

        let out = run_one_shot(&command, self.proxy_url.as_deref(), timeout, cwd.as_deref()).await?;
        Ok(render_output(
            &out.stdout,
            &out.stderr,
            out.code,
            out.ok,
            out.orphans_killed,
            out.orphans_cleanup_ok,
            out.output_truncated,
        ))
    }
}

// ---------------------------------------------------------------------------
// run_commands — 批量执行（默认并行 4）
// ---------------------------------------------------------------------------

/// 成功条只保留一行摘要的字符数（避免 20 条命令把上下文塞满）
const BATCH_SUCCESS_LINE_CHARS: usize = 200;
/// 失败条保留的尾部字符数（保留真正的错误信息）
const BATCH_FAILURE_TAIL_CHARS: usize = 600;
/// 批量默认并发度
const BATCH_DEFAULT_CONCURRENCY: usize = 4;
/// 一批最多允许的命令条数（防止一次调用塞几百条）
const BATCH_MAX_COMMANDS: usize = 20;
/// 整批总超时（秒）：超过后未跑完的条目标记为未执行
const BATCH_TOTAL_DEADLINE_SECS: u64 = 300;

pub struct RunCommands {
    proxy_url: Option<String>,
}

impl RunCommands {
    pub fn new(proxy_url: Option<String>) -> Self {
        Self { proxy_url }
    }
}

/// 尾部截断（按字符，避免切坏 UTF-8）
fn truncate_tail(s: &str, max: usize) -> (String, bool) {
    let total = s.chars().count();
    if total <= max {
        return (s.to_string(), false);
    }
    let tail: String = s.chars().skip(total - max).collect();
    (
        format!("…[已截断，仅保留末尾 {max} 字符；原始 {total} 字符]\n{tail}"),
        true,
    )
}

/// 批量结果压缩：成功条 → 一行摘要；失败条 → 保留尾部错误
fn compress_batch_output(text: &str, ok: bool) -> (String, bool) {
    if ok {
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && *l != "[stdout]" && *l != "[stderr]")
            .unwrap_or("");
        let total = line.chars().count();
        if total <= BATCH_SUCCESS_LINE_CHARS {
            (format!("[成功] {line}"), false)
        } else {
            let head: String = line.chars().take(BATCH_SUCCESS_LINE_CHARS).collect();
            (
                format!("[成功] {head}…（原始 {total} 字符）"),
                true,
            )
        }
    } else {
        truncate_tail(text, BATCH_FAILURE_TAIL_CHARS)
    }
}

#[async_trait]
impl Tool for RunCommands {
    fn name(&self) -> String {
        "run_commands".into()
    }
    fn description(&self) -> String {
        "批量执行多条命令（默认并行 4 条，互不保证执行顺序与隔离；写操作请自行确保不冲突）。\
         每条命令独立过安全检查，输出保留末尾约 1800 字符。"
            .into()
    }
    fn parallel_safe(&self) -> bool {
        // 自身已并行；对其它工具按串行调度，避免并发叠加失控
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required(
                "commands",
                ParamType::Array,
                "命令列表；元素可为字符串，或 {\"cmd\": \"...\", \"timeout\": 秒} 对象",
            ),
            ParamDef::optional(
                "parallel",
                ParamType::Boolean,
                "是否并行执行（默认 true；false 时按顺序串行）",
            ),
            ParamDef::optional(
                "timeout",
                ParamType::Integer,
                "每条命令的默认超时秒数（默认 60）",
            ),
            ParamDef::optional(
                "total_timeout",
                ParamType::Integer,
                "整批总超时秒数（默认 300；到期未跑的条目标记为未执行）",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let list = args
            .get("commands")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ToolError::InvalidParam("commands 必须是字符串数组".into()))?;
        if list.is_empty() {
            return Err(ToolError::InvalidParam("commands 不能为空".into()));
        }
        if list.len() > BATCH_MAX_COMMANDS {
            return Err(ToolError::InvalidParam(format!(
                "commands 最多 {BATCH_MAX_COMMANDS} 条（本次 {} 条）",
                list.len()
            )));
        }

        // 解析成 (命令, 超时)
        // 单条 timeout 记为 Option：None = 未指定（继承全局/默认），
        // Some(n) = 显式指定（覆盖全局默认，即使 n == 60）。
        let mut jobs: Vec<(String, Option<u64>)> = Vec::with_capacity(list.len());
        for (i, item) in list.iter().enumerate() {
            let (command, timeout) = match item {
                Value::String(s) => (s.clone(), None),
                Value::Object(obj) => {
                    let cmd = obj
                        .get("cmd")
                        .or_else(|| obj.get("command"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            ToolError::InvalidParam(format!(
                                "第 {i} 项缺少 cmd（或 command）字符串"
                            ))
                        })?;
                    let t = obj.get("timeout").and_then(|v| v.as_u64());
                    (cmd.to_string(), t)
                }
                _ => {
                    return Err(ToolError::InvalidParam(format!(
                        "第 {i} 项既不是字符串也不是对象"
                    )));
                }
            };
            if command.trim().is_empty() {
                return Err(ToolError::InvalidParam(format!("第 {i} 条命令为空")));
            }
            jobs.push((command, timeout));
        }

        // 统一做安全预检：任一条被拒 → 整批拒绝（避免半执行）
        for (i, (command, _)) in jobs.iter().enumerate() {
            if let Err(msg) = command_security_verdict(command) {
                return Err(ToolError::ExecutionFailed(format!(
                    "第 {i} 条命令被安全策略拒绝: {msg}"
                )));
            }
        }

        let parallel = args
            .get("parallel")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let default_timeout = args.get("timeout").and_then(|v| v.as_u64());
        let cwd = current_workspace();
        let start_all = std::time::Instant::now();

        // 单条执行 → (index, exit_code, duration_ms, output, truncated)
        async fn run_job(
            proxy_url: Option<String>,
            index: usize,
            command: String,
            timeout: u64,
            cwd: Option<String>,
        ) -> (usize, i64, u64, String, bool) {
            let started = std::time::Instant::now();
            let result =
                run_one_shot(&command, proxy_url.as_deref(), timeout, cwd.as_deref()).await;
            let duration_ms = started.elapsed().as_millis() as u64;
            match result {
                Ok(out) => {
                    let text = render_output(
                        &out.stdout,
                        &out.stderr,
                        out.code,
                        out.ok,
                        out.orphans_killed,
                        out.orphans_cleanup_ok,
                        out.output_truncated,
                    );
                    let (compressed, truncated) = compress_batch_output(&text, out.ok);
                    (index, out.code as i64, duration_ms, compressed, truncated)
                }
                Err(e) => {
                    // 超时/启动失败：exit_code = -1，错误文本同样截断
                    let (text, truncated) =
                        truncate_tail(&e.to_string(), BATCH_FAILURE_TAIL_CHARS);
                    (index, -1, duration_ms, text, truncated)
                }
            }
        }

        let total_timeout = args
            .get("total_timeout")
            .and_then(|v| v.as_u64())
            .unwrap_or(BATCH_TOTAL_DEADLINE_SECS);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(total_timeout);
        let job_count = jobs.len();

        let mut results: Vec<(usize, i64, u64, String, bool)> = Vec::with_capacity(job_count);
        let mut timed_out = false;
        if parallel {
            let semaphore = Arc::new(tokio::sync::Semaphore::new(BATCH_DEFAULT_CONCURRENCY));
            let mut join_set = tokio::task::JoinSet::new();
            for (index, (command, timeout_arg)) in jobs.into_iter().enumerate() {
                // 优先单条 timeout，其次全局 timeout，最后 60s
                let timeout = timeout_arg.unwrap_or_else(|| default_timeout.unwrap_or(60));
                let proxy = self.proxy_url.clone();
                let cwd = cwd.clone();
                let sem = Arc::clone(&semaphore);
                join_set.spawn(async move {
                    let _permit = sem.acquire().await.ok();
                    run_job(proxy, index, command, timeout, cwd).await
                });
            }
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(deadline) => {
                        timed_out = true;
                        join_set.abort_all();
                        break;
                    }
                    joined = join_set.join_next() => match joined {
                        Some(Ok(item)) => results.push(item),
                        Some(Err(e)) => {
                            results.push((usize::MAX, -1, 0, format!("任务 panic: {e}"), false));
                        }
                        None => break,
                    }
                }
            }
            results.sort_by_key(|r| r.0);
        } else {
            for (index, (command, timeout_arg)) in jobs.into_iter().enumerate() {
                if tokio::time::Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                let timeout = timeout_arg.unwrap_or_else(|| default_timeout.unwrap_or(60));
                results.push(
                    run_job(self.proxy_url.clone(), index, command, timeout, cwd.clone()).await,
                );
            }
        }

        // 总超时：给没跑到的条目补占位，别让模型以为它们成功/不存在
        if timed_out {
            let done: std::collections::HashSet<usize> = results.iter().map(|r| r.0).collect();
            for index in 0..job_count {
                if !done.contains(&index) {
                    results.push((
                        index,
                        -1,
                        0,
                        format!("未执行（批量总超时 {total_timeout}s）"),
                        false,
                    ));
                }
            }
            results.sort_by_key(|r| r.0);
        }

        let total_ms = start_all.elapsed().as_millis() as u64;
        let items: Vec<Value> = results
            .iter()
            .map(|(index, code, duration_ms, output, truncated)| {
                serde_json::json!({
                    "index": index,
                    "exit_code": code,
                    "duration_ms": duration_ms,
                    "truncated": truncated,
                    "output": output,
                })
            })
            .collect();
        let payload = serde_json::json!({
            "parallel": parallel,
            "total_duration_ms": total_ms,
            "timed_out": timed_out,
            "results": items,
        });
        serde_json::to_string_pretty(&payload)
            .map_err(|e| ToolError::ExecutionFailed(format!("结果序列化失败: {e}")))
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

#[cfg(test)]
mod s2_tests {
    use super::*;

    /// 5：GBK 字节兜底解码（Windows 默认代码页 936 的输出；非 Windows 走 lossy）
    #[test]
    fn test_decode_output_gbk_fallback() {
        let (gbk, _, _) = encoding_rs::GBK.encode("你好，世界");
        let text = decode_output(&gbk);
        #[cfg(target_os = "windows")]
        assert_eq!(text, "你好，世界", "GBK 输出应能正确解码: {text}");
        // 非 Windows：`decode_output` 只做 UTF-8 lossy 兜底（GBK 分支仅 Windows 启用）
        #[cfg(not(target_os = "windows"))]
        assert!(text.contains('\u{FFFD}'), "非 Windows 应走 lossy 解码: {text}");
        // 合法 UTF-8 保持原样（不做 GBK 误判）
        assert_eq!(decode_output("你好".as_bytes()), "你好");
    }

    /// 7：批量结果压缩 —— 成功只留一行摘要，失败保留尾部
    #[test]
    fn test_compress_batch_output() {
        let ok_text = "[stdout]\nhello world\nsecond line\n";
        let (ok, truncated) = compress_batch_output(ok_text, true);
        assert!(ok.starts_with("[成功] hello world"), "{ok}");
        assert!(!truncated);
        assert!(!ok.contains("second line"), "成功条不应带整段输出: {ok}");

        let long = "x".repeat(2000);
        let (short, truncated) = compress_batch_output(&long, true);
        assert!(truncated);
        assert!(short.chars().count() < 300, "{}", short.chars().count());

        let fail_text = "[stderr]\nboom: detail\n[退出码: 1]";
        let (fail, _) = compress_batch_output(fail_text, false);
        assert!(fail.contains("boom: detail"), "{fail}");
    }

    /// 1：树杀真有效 —— 孤儿场景下孙进程被结束（Windows）
    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_descendants_lists_children() {
        // 直接验证枚举函数本身：起一个后台子进程，root=当前进程 pid 应能找回它
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let child = tokio::process::Command::new("cmd")
                .args(["/C", "ping -n 6 127.0.0.1 >nul"])
                .spawn()
                .expect("spawn helper");
            let child_pid = child.id().unwrap_or(0);
            let descendants = windows_descendants(std::process::id()).await;
            assert!(
                descendants.contains(&child_pid),
                "应能从父进程找回子进程 {child_pid}: {descendants:?}"
            );
            let killed = kill_process_tree(child_pid, true).await;
            assert!(killed, "应能杀掉 helper 进程");
        });
    }
}

#[cfg(test)]
mod m_tests {
    use super::*;

    /// 15：管道读取有 10MB 硬上限（无限输出不撑爆内存）
    #[tokio::test]
    async fn test_pipe_reader_caps_output() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let truncated = Arc::new(AtomicBool::new(false));
        // 无限 'x' 流：读满上限后应停止累积并置 truncated
        let reader = tokio::io::repeat(b'x');
        let handle = spawn_pipe_reader(
            reader,
            Arc::clone(&buf),
            Arc::clone(&truncated),
        );
        // 给 reader 一点时间跑
        tokio::time::sleep(Duration::from_millis(100)).await;
        handle.abort();
        assert!(truncated.load(Ordering::Relaxed), "超限应标记截断");
        assert_eq!(
            buf.lock().unwrap().len(),
            OUTPUT_CAP_BYTES,
            "缓冲应恰好停在 10MB 上限"
        );
    }
}
