//! 可选常驻 shell（`[agent] persistent_shell = true`）
//!
//! 默认关闭：`run_command` 走一次性的 spawn（孤儿管道 + 进程树收尾）。
//! 开启后进程内保留一个 shell（Windows `cmd.exe /V:ON /Q /D /K`，Unix `sh`），
//! 连续命令共享工作目录/环境变量，省掉每次启动 shell 的开销。
//!
//! 每条命令用**每会话随机 nonce** 收尾取退出码，整行匹配 `<nonce> <code>`
//! （不做子串匹配，命令输出里恰好含标记也不会截断/串位）：
//! - Windows：`echo <nonce>!ERRORLEVEL!`（`/V:ON` 延迟展开，取的是上一条命令的码）
//! - Unix：`echo <nonce>$?`
//!
//! stdin 隔离：命令统一在 `( … ) < nul`（Windows）/ `{ …; } < /dev/null`（Unix）
//! 里执行——读 stdin 的命令（`more` / `sort` / `git commit`）立即 EOF，不会吞掉 sentinel。
//!
//! 语义取舍：
//! - stderr 用 `2>&1` 合并进 stdout（保持输出顺序，简化 sentinel 识别）；
//! - 超时 → 杀整棵 shell 进程树并丢弃会话（下次调用重建）；
//! - shell 意外退出 / 输出解析失败 → 同样丢弃会话，本次返回错误；
//! - **按 key 分会话**：key = 会话身份（SessionScope 的 workspace + memory_scope）
//!   + cwd。同 key 复用同一个 shell（`cd` / 环境变量在会话内保留）；cwd 或会话身份
//!   变了就用新 shell —— 参数不会被静默丢弃，也不会串到别的会话；
//! - 全局一把异步 mutex 串行化（同一时刻只有一个 shell 在跑命令）。

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;

/// 旧版固定结束标记前缀（仅作兼容/文档参考；实际 sentinel 是每会话随机 nonce）
#[allow(dead_code)]
pub const SENTINEL: &str = "__RHERMES_END__";

/// 一次命令的结果
pub struct ShellOutput {
    /// 退出码（解析失败按 -1）
    pub code: i32,
    /// stdout + stderr 合并后的原始字节
    pub output: Vec<u8>,
}

/// 常驻 shell 的失败类型
#[derive(Debug)]
pub enum ShellFailure {
    /// 命令在 timeout 内没有结束（shell 已被杀掉，下次调用重建）
    Timeout,
    /// shell 启动/读写/解析失败（会话已丢弃）
    Io(String),
}

struct ShellSession {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    /// 每会话随机 nonce：sentinel 行 = `<nonce> <code>`（整行匹配，不做子串匹配）
    nonce: String,
    /// Windows：是否已发送 `chcp 65001`（UTF-8 输出，避免 GBK 乱码）
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    chcp_done: bool,
    /// 最近一次被使用的时间（用于超过 MAX_SESSIONS 时的 LRU 淘汰）
    last_used: Instant,
}

impl ShellSession {
    fn spawn(mut cmd: tokio::process::Command) -> Result<Self, String> {
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            // 自成进程组：超时时能整组杀掉
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("常驻 shell 启动失败: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "常驻 shell 无 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "常驻 shell 无 stdout".to_string())?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            nonce: format!("__RHERMES_END_{:x}__", rand::random::<u64>()),
            chcp_done: false,
            last_used: Instant::now(),
        })
    }

    fn pid(&self) -> u32 {
        self.child.id().unwrap_or(0)
    }

    /// 执行一条命令：写入「命令 + 换行 + sentinel」后读到 sentinel 行为止
    async fn run(&mut self, command: &str, timeout: Duration) -> Result<ShellOutput, ShellFailure> {
        let run = async {
            // Windows 首条命令前切 UTF-8 代码页，避免 GBK 输出乱码
            #[cfg(target_os = "windows")]
            if !self.chcp_done {
                self.chcp_done = true;
                self.stdin
                    .write_all(b"chcp 65001>nul\r\n")
                    .await
                    .map_err(|e| ShellFailure::Io(format!("写入 shell 失败: {e}")))?;
                self.stdin
                    .flush()
                    .await
                    .map_err(|e| ShellFailure::Io(format!("写入 shell 失败: {e}")))?;
            }

            // stdin 处理（N1/N2）：
            // - 命令自身含 `<` 重定向 → 不再追加 nul（否则覆盖用户的 `sort < y.txt`）；
            // - 命令含 `|` / `&` 链式结构 → 包一层，让 nul 只作用于**外层**（否则只重定向
            //   最后一段，读 stdin 的前一段仍会吞掉 sentinel）；
            // - 普通单条命令 → 直接追加 nul（`more`/`sort`/`git commit` 立即 EOF）。
            // 取舍：Windows 上包一层会进入子上下文，链式命令里的 `cd` 不留在本会话；
            // 单条 `cd /d X`（无 `|`/`&`/`<`）仍走直接追加，持久语义不变。
            #[cfg(target_os = "windows")]
            let script = {
                let body = match stdin_policy(command) {
                    StdinPolicy::LeaveAlone => format!("{command} 2>&1"),
                    StdinPolicy::Append => format!("{command} < nul 2>&1"),
                    StdinPolicy::Wrap => format!("( {command} ) < nul 2>&1"),
                };
                format!("{body}\r\necho.\r\necho {}!ERRORLEVEL!\r\n", self.nonce)
            };
            #[cfg(not(target_os = "windows"))]
            let script = {
                let body = match stdin_policy(command) {
                    StdinPolicy::LeaveAlone => format!("{command} 2>&1"),
                    StdinPolicy::Append => format!("{command} < /dev/null 2>&1"),
                    // sh 的 `{ …; }` 不建子 shell：cd 仍会留在本会话
                    StdinPolicy::Wrap => format!("{{ {command}; }} < /dev/null 2>&1"),
                };
                format!("{body}\necho\necho {}$?\n", self.nonce)
            };

            self.stdin
                .write_all(script.as_bytes())
                .await
                .map_err(|e| ShellFailure::Io(format!("写入 shell 失败: {e}")))?;
            self.stdin
                .flush()
                .await
                .map_err(|e| ShellFailure::Io(format!("写入 shell 失败: {e}")))?;

            let mut output = Vec::new();
            let mut line = Vec::new();
            loop {
                line.clear();
                let n = self
                    .stdout
                    .read_until(b'\n', &mut line)
                    .await
                    .map_err(|e| ShellFailure::Io(format!("读取 shell 输出失败: {e}")))?;
                if n == 0 {
                    return Err(ShellFailure::Io("常驻 shell 已退出".into()));
                }
                // 去掉行尾 CR/LF 后判断是否 sentinel
                let mut end = line.len();
                while end > 0 && (line[end - 1] == b'\r' || line[end - 1] == b'\n') {
                    end -= 1;
                }
                let trimmed = &line[..end];
                if let Some(code) = parse_sentinel(trimmed, &self.nonce) {
                    return Ok(ShellOutput { code, output });
                }
                // 行里出现 nonce 却解析不出退出码 → 输出流已错位：按会话损坏处理
                if trimmed
                    .windows(self.nonce.len())
                    .any(|w| w == self.nonce.as_bytes())
                {
                    return Err(ShellFailure::Io(
                        "常驻 shell 输出流错位（sentinel 解析失败），已丢弃会话".into(),
                    ));
                }
                output.extend_from_slice(&line);
            }
        };

        match tokio::time::timeout(timeout, run).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(ShellFailure::Timeout),
        }
    }
}

/// 追加 stdin 重定向的策略（N1/N2）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdinPolicy {
    /// 命令自己带 `<` 重定向：不要碰它的 stdin
    LeaveAlone,
    /// 单条命令：直接追加 `< nul` / `< /dev/null`
    Append,
    /// 含 `|` / `&` 链式结构：包一层再重定向，避免只作用于最后一段
    Wrap,
}

fn stdin_policy(command: &str) -> StdinPolicy {
    if command.contains('<') {
        StdinPolicy::LeaveAlone
    } else if command.contains('|') || command.contains('&') {
        StdinPolicy::Wrap
    } else {
        StdinPolicy::Append
    }
}

/// 整行匹配 `<nonce> <code>`：前缀必须是 nonce，其余必须是纯数字退出码。
///
/// 不做子串匹配：命令输出里恰好含 `__RHERMES_END__` 之类的字面量时，
/// 旧实现会把输出截断、把真 sentinel 留在管道里导致下一条命令串位。
fn parse_sentinel(line: &[u8], nonce: &str) -> Option<i32> {
    // 行首可能有 PROMPT（`PROMPT=$S` 会输出一个空格），先去掉首尾空白再匹配
    let text = std::str::from_utf8(line).ok()?.trim();
    let rest = text.strip_prefix(nonce)?;
    let rest = rest.trim();
    if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return None;
    }
    rest.parse::<i32>().ok()
}

/// 常驻 shell 上限：不同会话/cwd 各一个，超过则淘汰最久未用的空闲会话
/// （同一时刻只有一把锁在跑命令，其余都空闲）
const MAX_SESSIONS: usize = 8;

/// 每个 key 一个常驻 shell；key 见模块注释
static SHELLS: LazyLock<AsyncMutex<HashMap<String, ShellSession>>> =
    LazyLock::new(|| AsyncMutex::new(HashMap::new()));

/// 杀掉一个 shell 的整棵进程树：复用 `exec::kill_process_tree`
/// （根仍存活：Windows `/T /F`、Unix 整组 SIGKILL；并带后代枚举兜底）
async fn kill_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    let _ = crate::tools::exec::kill_process_tree(pid, true).await;
}

/// 从 (key, 最近使用时间) 列表里挑出最久未用的 key；空列表返回 None
fn pick_lru_victim<'a>(entries: impl Iterator<Item = (&'a str, Instant)>) -> Option<String> {
    entries.min_by_key(|(_, t)| *t).map(|(k, _)| k.to_string())
}

/// 当前常驻 shell 数达到上限时淘汰最久未使用的那个 key（LRU）
fn evict_lru_if_full(guard: &mut HashMap<String, ShellSession>) {
    if guard.len() >= MAX_SESSIONS {
        if let Some(old) = pick_lru_victim(guard.iter().map(|(k, s)| (k.as_str(), s.last_used))) {
            guard.remove(&old);
        }
    }
}

/// 在常驻 shell 里执行命令（全局串行）。
///
/// `build` 只在（重）建 shell 时调用，调用方在里面配好 cwd / PATH / secrets / 代理等。
/// 超时或会话损坏时会杀掉/丢弃 shell，下一次调用自动重建。
pub async fn run_persistent<F>(
    build: F,
    key: &str,
    command: &str,
    timeout: Duration,
) -> Result<ShellOutput, ShellFailure>
where
    F: Fn() -> tokio::process::Command,
{
    let mut guard = SHELLS.lock().await;
    if !guard.contains_key(key) {
        // 超上限：按最近使用时间淘汰最久未用的空闲会话（LRU）；drop 触发 kill_on_drop
        evict_lru_if_full(&mut guard);
        let session = ShellSession::spawn(build()).map_err(ShellFailure::Io)?;
        guard.insert(key.to_string(), session);
    }
    let session = guard.get_mut(key).expect("刚插入");
    // 每次真正使用都刷新最近使用时间，供后续 LRU 淘汰判断
    session.last_used = Instant::now();
    let pid = session.pid();
    match session.run(command, timeout).await {
        Ok(out) => Ok(out),
        Err(ShellFailure::Timeout) => {
            // 超时：杀树并丢弃该 key 的会话（drop 触发 kill_on_drop 兜底）
            kill_tree(pid).await;
            guard.remove(key);
            Err(ShellFailure::Timeout)
        }
        Err(e) => {
            // shell 已坏：丢弃该 key，下次重建
            guard.remove(key);
            Err(e)
        }
    }
}

/// 丢弃当前常驻 shell（测试/配置热切换用）
#[allow(dead_code)] // 仅测试/诊断使用（模块私有，生产路径不调用）
pub async fn reset_persistent_shell() {
    let mut guard = SHELLS.lock().await;
    guard.clear();
}

/// 当前常驻 shell 数量（测试/诊断用）
#[allow(dead_code)]
pub async fn persistent_shell_count() -> usize {
    SHELLS.lock().await.len()
}

/// 常驻 shell 是否已就绪（测试/诊断用）
#[allow(dead_code)] // 仅测试/诊断使用
pub async fn persistent_shell_alive() -> bool {
    let mut guard = SHELLS.lock().await;
    guard
        .values_mut()
        .any(|session| matches!(session.child.try_wait(), Ok(None)))
}

#[cfg(test)]
mod s2_tests {
    use super::*;

    /// 3：sentinel 必须整行匹配 `<nonce> <code>`，子串不算
    #[test]
    fn test_parse_sentinel_requires_whole_line() {
        let nonce = "__RHERMES_END_abc__";
        assert_eq!(
            parse_sentinel(format!("{nonce} 0").as_bytes(), nonce),
            Some(0)
        );
        assert_eq!(
            parse_sentinel(format!("{nonce} -1").as_bytes(), nonce),
            Some(-1)
        );
        // 行内其它位置出现 nonce（旧实现会误判）
        assert_eq!(
            parse_sentinel(format!("prefix {nonce} 0").as_bytes(), nonce),
            None
        );
        // 旧固定标记不再被当成 sentinel
        assert_eq!(parse_sentinel(b"__RHERMES_END__ 0", nonce), None);
        // nonce 之后不是数字
        assert_eq!(
            parse_sentinel(format!("{nonce} abc").as_bytes(), nonce),
            None
        );
    }
}

#[cfg(test)]
mod n_tests {
    use super::*;

    /// N1：用户自带 `<` 重定向时不再追加 nul
    #[test]
    fn test_stdin_policy_leave_user_redirect_alone() {
        assert_eq!(stdin_policy("sort < src.txt"), StdinPolicy::LeaveAlone);
        assert_eq!(
            stdin_policy("python x.py < data.json"),
            StdinPolicy::LeaveAlone
        );
        assert_eq!(
            stdin_policy("sort < a.txt & echo x"),
            StdinPolicy::LeaveAlone
        );
    }

    /// N2：链式结构包一层；普通命令直接追加
    #[test]
    fn test_stdin_policy_wraps_chains_only() {
        assert_eq!(stdin_policy("sort & echo tail"), StdinPolicy::Wrap);
        assert_eq!(stdin_policy("sort | findstr x"), StdinPolicy::Wrap);
        assert_eq!(stdin_policy("a && b"), StdinPolicy::Wrap);
        assert_eq!(stdin_policy("echo hi"), StdinPolicy::Append);
        assert_eq!(stdin_policy(r"cd /d C:\Windows"), StdinPolicy::Append);
    }
}

#[cfg(test)]
mod lru_tests {
    use super::*;

    /// L-8：超过 MAX_SESSIONS 时淘汰「最久未使用」的 key（LRU），而不是 HashMap 任意键
    #[test]
    fn test_pick_lru_victim_chooses_oldest() {
        let now = Instant::now();
        let entries = vec![
            ("c", now + Duration::from_millis(30)),
            ("a", now + Duration::from_millis(10)),
            ("b", now + Duration::from_millis(20)),
        ];
        let victim = pick_lru_victim(entries.iter().map(|(k, t)| (*k, *t)));
        assert_eq!(victim.as_deref(), Some("a"), "应淘汰最久未使用的 key");
        // 空表不 panic、返回 None
        let empty: Vec<(&str, Instant)> = Vec::new();
        assert_eq!(pick_lru_victim(empty.into_iter()), None);
    }

    /// L-8：上限仍是 8（常量未被改动）
    #[test]
    fn test_max_sessions_is_eight() {
        assert_eq!(MAX_SESSIONS, 8);
    }
}
