//! builtin.rs 原测试模块（路径边界回归等），机械搬移自 mod tests 块。

use super::*;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use serde_json::Value;
use crate::tools::{Tool, ToolError};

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

/// `.env/.` 字面上不是受保护路径，归一后正是 `.env`：write_file 此前只在解析前做字面检查，
/// 照着解析结果去写会直接覆盖 `.env`
#[tokio::test]
async fn test_write_file_rejects_normalized_protected_path() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();

    let target = dir.path().join(".env").join(".");
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝经 `.env/.` 覆盖受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// Windows 会把末级的尾点 / 尾空格、8.3 短名归一到真实文件名：`.env.` 字面上不撞名单，
/// rename 时却落在 `.env` 上 —— 目标已存在时按真实目标拒绝
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_rejects_protected_file_via_trailing_dot() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();

    let target = format!("{}.", env.to_string_lossy());
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝经 `.env.` 覆盖受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// 工作目录内的别名链接指向受保护文件：目标已存在时按真实目标拒绝，与 Office 写入工具同一口径
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_write_file_rejects_protected_file_via_symlink() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let alias = dir.path().join("alias.txt");

    // 无权限创建符号链接时（如 Windows 未开启开发者模式）跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&env, &alias).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&env, &alias).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": alias, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝经别名链接写入受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// L4：§ 截断按字符计数（此前用字节数，中文条目会被提前近 3 倍砍掉）
#[test]
fn test_memory_truncate_by_section_counts_chars() {
    // 两条中文条目，各 20 字：总计约 44 字（含 § 分隔），远小于 60 字节限额…
    let content = format!("§ {}", "甲".repeat(20)) + &format!("§ {}", "乙".repeat(20));
    assert!(content.len() > 60, "字节数应远超 60（每个汉字 3 字节）");
    // 上限 60 字符：按字符口径两条都该保留；按旧字节口径会被砍到只剩一条
    let kept = memory_truncate_by_section(&content, 60);
    assert_eq!(kept, content, "按字符口径不应截断");
    assert!(kept.chars().count() <= 60);

    // 上限 30 字符：只保留第一条
    let kept = memory_truncate_by_section(&content, 30);
    assert!(kept.contains('甲') && !kept.contains('乙'), "应只留最旧一条: {kept}");
    assert!(kept.chars().count() <= 30);

    // 不切坏 UTF-8：结果总是合法字符串
    let _ = kept.as_bytes();
}

/// 项 3b：内置快路径——echo / pwd / cat 单文件命中；带元字符回落 shell
#[tokio::test]
async fn test_builtin_fast_path_hits_and_fallbacks() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let file = dir.path().join("fast.txt");
    std::fs::write(&file, "fast-content\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let tool = RunCommand::new(None);
    let before = crate::tools::exec::builtin_fast_path_hits();

    let echo = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": "echo hi there" })),
    )
    .await
    .expect("echo 应成功");
    assert_eq!(echo.trim(), "hi there", "echo 输出应正确: {echo:?}");

    let pwd = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": "pwd" })),
    )
    .await
    .expect("pwd 应成功");
    assert!(
        pwd.to_lowercase().contains(
            &dir.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_lowercase()
        ),
        "pwd 应输出工作目录: {pwd}"
    );

    let cat = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": format!("cat '{path}'") })),
    )
    .await;
    // 带引号 → 元字符规则会回落 shell；不带引号时必须命中
    let cat_plain = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": format!("cat {path}") })),
    )
    .await
    .expect("cat 单文件应成功");
    assert!(cat_plain.contains("fast-content"), "cat 应返回文件内容: {cat_plain}");
    let _ = cat;

    let after_hits = crate::tools::exec::builtin_fast_path_hits();
    assert!(
        after_hits >= before + 3,
        "echo/pwd/cat 应命中内置快路径（+{}）",
        after_hits - before
    );

    // 带管道 / 重定向 / 变量：一律回落真 shell（计数不变）
    let hits_before_pipe = crate::tools::exec::builtin_fast_path_hits();
    let piped = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": "echo piped | cat" })),
    )
    .await
    .expect("管道命令应回落 shell 并成功");
    assert!(piped.contains("piped"));
    assert_eq!(
        crate::tools::exec::builtin_fast_path_hits(),
        hits_before_pipe,
        "含元字符的命令不得走快路径"
    );
}

/// 项 3b：`cat .env` 必须被拒（受保护文件；快路径与 shell 路径同口径）
#[tokio::test]
async fn test_builtin_fast_path_blocks_protected_file() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let err = with_test_workspace(
        dir.path(),
        RunCommand::new(None).execute(serde_json::json!({ "command": "cat .env" })),
    )
    .await
    .expect_err("cat .env 必须被拒绝");
    assert!(
        err.to_string().contains("密钥文件"),
        "应提示受保护文件: {err}"
    );
}

/// 常驻 shell 是进程级单例：这三个测试必须串行（否则互相 reset 打断）
static PERSIST_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 项 3a：常驻 shell 打开后，两条命令共享 cwd
#[tokio::test]
async fn test_persistent_shell_shares_cwd() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("创建临时目录失败");
    let ws = base.path().join("ws_a");
    let target = base.path().join("ws_b");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let tool = RunCommand::new(None).with_persistent(true);

    #[cfg(windows)]
    let set_dir = format!("cd /d \"{}\"", target.display());
    #[cfg(windows)]
    let get_dir = "cd";
    #[cfg(not(windows))]
    let set_dir = format!("cd \"{}\"", target.display());
    #[cfg(not(windows))]
    let get_dir = "pwd";

    with_test_workspace(
        &ws,
        tool.execute(serde_json::json!({ "command": set_dir })),
    )
    .await
    .expect("cd 应成功");

    let out = with_test_workspace(
        &ws,
        tool.execute(serde_json::json!({ "command": get_dir })),
    )
    .await
    .expect("pwd/cd 应成功");
    assert!(
        out.to_lowercase().contains("ws_b"),
        "同一常驻 shell 内 cd 后应共享工作目录（期望 ws_b）: {out}"
    );

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// 构造带自定义 memory_scope 的会话作用域（S1-2 会话隔离测试用）
fn scope_with_memory_scope(dir: &std::path::Path, mem: &str) -> std::sync::Arc<crate::core::SessionScope> {
    std::sync::Arc::new(crate::core::SessionScope {
        workspace: dir.to_string_lossy().replace('\\', "/"),
        context: std::sync::Arc::new(std::sync::Mutex::new(crate::core::Context::new("scope test"))),
        origin: "tui".to_string(),
        approver: None,
        approval_gate_active: false,
        memory_scope: mem.to_string(),
        incognito: false,
    })
}

/// S1-2：cwd 参数在常驻 shell 第二次调用起仍然生效（以前被忽略、沿用首次目录）
#[tokio::test]
async fn test_persistent_shell_respects_cwd_changes() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("创建临时目录失败");
    let a = base.path().join("cwd_a");
    let b = base.path().join("cwd_b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let tool = RunCommand::new(None).with_persistent(true);

    #[cfg(windows)]
    let pwd = "cd";
    #[cfg(not(windows))]
    let pwd = "pwd";

    let out_a = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": pwd, "cwd": a.to_string_lossy() })),
    )
    .await
    .expect("第一次 pwd 应成功");
    assert!(out_a.to_lowercase().contains("cwd_a"), "首个 cwd 应生效: {out_a}");

    let out_b = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": pwd, "cwd": b.to_string_lossy() })),
    )
    .await
    .expect("第二次 pwd 应成功");
    assert!(
        out_b.to_lowercase().contains("cwd_b"),
        "cwd 变化后必须切到新目录（以前会沿用 cwd_a）: {out_b}"
    );
    assert!(!out_b.to_lowercase().contains("cwd_a"), "不应残留旧 cwd: {out_b}");

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// S1-2：不同会话（不同 memory_scope）的常驻 shell 互相隔离，`cd` 不串
#[tokio::test]
async fn test_persistent_shell_isolated_between_sessions() {
    use crate::core::with_session_scope;
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("创建临时目录失败");
    let sub = base.path().join("session_sub");
    std::fs::create_dir_all(&sub).unwrap();
    let tool = RunCommand::new(None).with_persistent(true);

    #[cfg(windows)]
    let set_dir = format!("cd /d \"{}\"", sub.display());
    #[cfg(windows)]
    let pwd = "cd";
    #[cfg(not(windows))]
    let set_dir = format!("cd \"{}\"", sub.display());
    #[cfg(not(windows))]
    let pwd = "pwd";

    // 会话 A：cd 到 sub
    with_session_scope(
        scope_with_memory_scope(base.path(), "chat:a"),
        tool.execute(serde_json::json!({ "command": set_dir })),
    )
    .await
    .expect("A 的 cd 应成功");

    // 会话 A 内可见 sub（同会话 cd 持续）
    let a_pwd = with_session_scope(
        scope_with_memory_scope(base.path(), "chat:a"),
        tool.execute(serde_json::json!({ "command": pwd })),
    )
    .await
    .expect("A 的 pwd 应成功");
    assert!(a_pwd.to_lowercase().contains("session_sub"), "A 应保持自己的 cwd: {a_pwd}");

    // 会话 B：同 workspace 但不同会话 → 不应看到 A 的 cd
    let b_pwd = with_session_scope(
        scope_with_memory_scope(base.path(), "chat:b"),
        tool.execute(serde_json::json!({ "command": pwd })),
    )
    .await
    .expect("B 的 pwd 应成功");
    assert!(
        !b_pwd.to_lowercase().contains("session_sub"),
        "B 不应继承 A 的 cd（会话串味）: {b_pwd}"
    );

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// 项 3a：常驻 shell 超时后被杀并重建，后续命令仍可用
#[tokio::test]
async fn test_persistent_shell_timeout_then_recovers() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let tool = RunCommand::new(None).with_persistent(true);

    #[cfg(windows)]
    let slow = "ping -n 6 127.0.0.1";
    #[cfg(not(windows))]
    let slow = "sleep 5";

    let start = std::time::Instant::now();
    let err = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": slow, "timeout": 1 })),
    )
    .await
    .expect_err("慢命令必须超时");
    assert!(err.to_string().contains("命令超时"), "实际: {err}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "超时应立即返回"
    );

    // 会话已重建：下一条命令正常
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": "echo after-timeout" })),
    )
    .await
    .expect("重建后的常驻 shell 应可用");
    assert!(out.contains("after-timeout"), "实际: {out}");

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// 项 3a：默认关闭——`cd` 不跨命令保留（仍是一次性 spawn）
#[tokio::test]
async fn test_persistent_shell_off_by_default() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = tempfile::tempdir().expect("创建临时目录失败");
    let ws = base.path().join("ws_a");
    let target = base.path().join("ws_b");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let tool = RunCommand::new(None); // 默认 persistent=false

    #[cfg(windows)]
    let set_dir = format!("cd /d \"{}\"", target.display());
    #[cfg(windows)]
    let get_dir = "cd";
    #[cfg(not(windows))]
    let set_dir = format!("cd \"{}\"", target.display());
    #[cfg(not(windows))]
    let get_dir = "pwd";

    with_test_workspace(
        &ws,
        tool.execute(serde_json::json!({ "command": set_dir })),
    )
    .await
    .expect("cd 应成功");

    let out = with_test_workspace(
        &ws,
        tool.execute(serde_json::json!({ "command": get_dir })),
    )
    .await
    .expect("pwd 应成功");
    // 一次性 spawn：cwd 仍回到工作区 ws_a，不记得上一条 cd 到 ws_b
    assert!(
        !out.to_lowercase().contains("ws_b"),
        "默认（非常驻）不应保留上一条 cd 的效果: {out}"
    );
}

/// 项 4：run_commands 批量——index/exit_code 正确、输出截断生效
#[tokio::test]
async fn test_run_commands_batch_results_and_truncation() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let tool = RunCommands::new(None);

    // 基本：两条命令（并行），index / exit_code / output 正确
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({
            "commands": ["echo one-alpha", "echo two-beta"]
        })),
    )
    .await
    .expect("批量执行应成功");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("结果必须是 JSON");
    let results = parsed["results"].as_array().expect("应有 results");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["index"], 0);
    assert_eq!(results[1]["index"], 1);
    assert_eq!(results[0]["exit_code"], 0);
    assert!(results[0]["output"]
        .as_str()
        .unwrap()
        .contains("one-alpha"));
    assert!(results[1]["output"]
        .as_str()
        .unwrap()
        .contains("two-beta"));

    // 退出码透传
    #[cfg(windows)]
    let fail_cmd = "exit /b 3";
    #[cfg(not(windows))]
    let fail_cmd = "exit 3";
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "commands": [fail_cmd] })),
    )
    .await
    .expect("批量执行应返回结果");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["results"][0]["exit_code"], 3, "退出码应透传: {out}");

    // 结果压缩：成功条只保留一行摘要（不是整段 300 行输出）
    #[cfg(windows)]
    let long_cmd = "for /l %i in (1,1,300) do @echo line_%i";
    #[cfg(not(windows))]
    let long_cmd = "seq 1 300";
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "commands": [long_cmd] })),
    )
    .await
    .expect("批量执行应返回结果");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let item = &parsed["results"][0];
    let text = item["output"].as_str().unwrap();
    assert!(text.starts_with("[成功]"), "成功条应压缩成一行摘要: {text}");
    assert!(text.len() < 600, "成功条不应带整段输出（{} 字符）: {text}", text.len());

    // 失败条保留尾部错误（不丢关键信息）
    #[cfg(windows)]
    let fail_long = format!(
        "{} & exit /b 2",
        (1..=30)
            .map(|i| format!("echo err_line_{i}"))
            .collect::<Vec<_>>()
            .join(" & ")
    );
    #[cfg(not(windows))]
    let fail_long = "for i in $(seq 1 30); do echo err_line_$i; done; exit 2".to_string();
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "commands": [fail_long] })),
    )
    .await
    .expect("批量执行应返回结果");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let item = &parsed["results"][0];
    let text = item["output"].as_str().unwrap();
    assert!(text.contains("err_line_30"), "失败条应保留尾部输出: {text}");
}

/// 项 4：批量里任一危险命令 → 整批拒绝（不能绕过安全检查）
#[tokio::test]
async fn test_run_commands_rejects_dangerous_command() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let err = with_test_workspace(
        dir.path(),
        RunCommands::new(None).execute(serde_json::json!({
            "commands": ["echo ok", "rm -rf /"]
        })),
    )
    .await
    .expect_err("含危险命令必须整批拒绝");
    let msg = err.to_string();
    assert!(
        msg.contains("安全策略") || msg.contains("危险"),
        "应命中安全检查: {msg}"
    );
}

/// 项 1：孤儿管道——直接子进程退出后，后台孙进程仍占着 stdout，
/// run_command 不能等到孙进程结束（旧 output() 会挂到超时）
#[tokio::test]
async fn test_run_command_orphan_pipe_returns_quickly() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    // Windows：start /B 起的 ping 继承 stdout，cmd 立即退出
    #[cfg(windows)]
    let command = "start /B ping -n 6 127.0.0.1".to_string();
    // Unix：后台 sleep 继承 stdout，sh 立即退出
    #[cfg(not(windows))]
    let command = "sleep 6 &".to_string();

    let start = std::time::Instant::now();
    let out = with_test_workspace(
        dir.path(),
        RunCommand::new(None).execute(serde_json::json!({
            "command": command,
            "timeout": 30
        })),
    )
    .await
    .expect("命令本身应成功返回");
    let elapsed = start.elapsed();
    // Windows 上孤儿收尾要枚举后代（PowerShell 约 0.3–1.5s，负载高时更久），
    // 但仍必须远小于孙进程自身寿命（这里 ping 约 6s）。
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "孤儿管道不应拖到孙进程结束（实际 {elapsed:?}）"
    );
    assert!(
        out.contains("残留子进程") || out.contains("命令执行完毕"),
        "应正常收尾（残留进程提示或空输出）: {out}"
    );
}

/// 项 1：超时必须杀**进程树**（不只是直接子进程），孙进程不能活下来写 marker
#[tokio::test]
async fn test_run_command_timeout_kills_whole_tree() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let marker = dir.path().join("tree_marker.txt");
    // 直接子进程（cmd/sh）在等 ping/sleep；marker 由它的子进程在 5 秒后写
    #[cfg(windows)]
    let command = format!(
        "ping -n 6 127.0.0.1 >nul && echo done>\"{}\"",
        marker.display()
    );
    #[cfg(not(windows))]
    let command = format!("sleep 5 && echo done > \"{}\"", marker.display());

    let start = std::time::Instant::now();
    let err = with_test_workspace(
        dir.path(),
        RunCommand::new(None).execute(serde_json::json!({
            "command": command,
            "timeout": 1
        })),
    )
    .await
    .expect_err("超时必须返回错误");
    assert!(err.to_string().contains("命令超时"), "实际错误: {err}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "超时应立即返回"
    );

    // 等过子进程原本的写入时刻：进程树被杀 → marker 不应出现
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert!(
        !marker.exists(),
        "超时后孙进程应被一起杀掉，不应写出 marker"
    );
}

/// 项 2：read_file 内容缓存——同文件第二次读命中；文件改动后失效并返回新内容
#[tokio::test]
async fn test_read_file_content_cache_hit_and_invalidation() {
    clear_file_cache();
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let file = dir.path().join("cache_target.txt");
    std::fs::write(&file, "alpha-content\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let first = with_test_workspace(
        dir.path(),
        ReadFile.execute(serde_json::json!({ "path": path })),
    )
    .await
    .expect("首次读取应成功");


    let second = with_test_workspace(
        dir.path(),
        ReadFile.execute(serde_json::json!({ "path": path })),
    )
    .await
    .expect("第二次读取应成功");
    assert_eq!(first, second, "命中缓存的输出应与首次一致");
    assert!(second.contains("alpha-content"));

    // 修改文件（size 与 mtime 都变）→ 不能命中旧缓存
    std::fs::write(&file, "beta-content-longer\n").unwrap();
    let third = with_test_workspace(
        dir.path(),
        ReadFile.execute(serde_json::json!({ "path": path })),
    )
    .await
    .expect("改动后读取应成功");
    assert!(third.contains("beta-content-longer"), "应返回新内容: {third}");
}

/// M8：受保护文件检查必须看穿 `$VAR` / `${VAR}` / `%VAR%` / `~` 写法
#[test]
fn test_command_reads_protected_file_expands_vars_and_home() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    // 唯一变量名，避免与其它并行测试互相影响
    // SAFETY: 测试进程内设置唯一名字的环境变量
    unsafe { std::env::set_var("RHERMES_TEST_PROT_DIR", dir.path()) };

    // %VAR% 展开不区分平台；但路径分隔符要用正斜杠（反斜杠只在 Windows 是分隔符）
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut commands = vec![
        "cat $RHERMES_TEST_PROT_DIR/.env",
        "cat ${RHERMES_TEST_PROT_DIR}/.env",
        "cat %RHERMES_TEST_PROT_DIR%/.env",
    ];
    // Windows cmd 风格反斜杠写法（Linux 上 `\` 不是分隔符，该路径不存在）
    #[cfg(windows)]
    commands.push("cat %RHERMES_TEST_PROT_DIR%\\.env");
    for cmd in commands {
        assert!(
            command_reads_protected_file(cmd).is_some(),
            "应拦截变量写法: {cmd}"
        );
    }
    // 未知变量：无法展开 → 沿用旧行为（不判定）
    assert!(command_reads_protected_file("cat $NO_SUCH_VAR_XYZ/.env").is_none());

    // token 展开本身（含 ~）：
    assert_eq!(
        expand_command_token("$RHERMES_TEST_PROT_DIR/.env").unwrap(),
        format!("{}/.env", dir.path().to_string_lossy())
    );
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        assert_eq!(
            expand_command_token("~/.env").unwrap(),
            format!("{home}/.env")
        );
    }
}

/// M6：隐身会话的 memory 工具拒绝写入（读取仍允许）
#[tokio::test]
async fn test_memory_tool_refuses_write_when_incognito() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let scope = std::sync::Arc::new(crate::core::SessionScope {
        workspace: dir.path().to_string_lossy().replace('\\', "/"),
        context: std::sync::Arc::new(std::sync::Mutex::new(crate::core::Context::new(
            "incognito test",
        ))),
        origin: "tui".to_string(),
        approver: None,
        approval_gate_active: false,
        memory_scope: crate::agent::TUI_SCOPE.to_string(),
        incognito: true,
    });
    let err = crate::core::with_session_scope(scope, async {
        Memory
            .execute(serde_json::json!({
                "action": "add",
                "target": "memory",
                "content": "这段不该被写入"
            }))
            .await
    })
    .await
    .expect_err("隐身模式必须拒绝写入");
    assert!(
        err.to_string().contains("隐身"),
        "错误信息应说明隐身模式: {err}"
    );
}

/// 写入目标本身是已存在的目录：在写 tmp 之前拒绝（否则 tmp 会落在目录的父目录）
#[tokio::test]
async fn test_write_file_rejects_directory_target() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let sub = dir.path().join("subdir");
    std::fs::create_dir_all(&sub).unwrap();

    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": sub, "content": "pwned" })),
    )
    .await
    .expect_err("目标是已存在的目录时必须拒绝");
    assert!(
        err.to_string().contains("目录"),
        "错误信息应说明目标是目录，实际: {err}"
    );
    assert!(sub.is_dir(), "目录不应被改动");
    assert!(
        !dir.path().join("subdir.write_file.tmp").exists(),
        "不应留下 tmp 文件"
    );
}

/// 工作目录根路径是符号链接、写入目标就是根目录本身：必须在写 tmp 之前拒绝，
/// 不能把根符号链接替换成文件、也不能在允许根之外留下 tmp
#[cfg(unix)]
#[tokio::test]
async fn test_write_file_rejects_symlinked_workspace_root_target() {
    let base = tempfile::tempdir().expect("创建临时目录失败");
    let real = base.path().join("realws");
    std::fs::create_dir_all(&real).unwrap();
    let link = base.path().join("ws");
    if std::os::unix::fs::symlink(&real, &link).is_err() {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let err = with_test_workspace(
        &link,
        WriteFile.execute(serde_json::json!({ "path": ".", "content": "pwned" })),
    )
    .await
    .expect_err("工作目录根目录不能作为写入目标");
    assert!(
        err.to_string().contains("目录"),
        "错误信息应说明目标是目录，实际: {err}"
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "工作目录符号链接不应被替换成文件"
    );
    assert_eq!(
        std::fs::read_dir(&real).unwrap().count(),
        0,
        "真实工作目录内不应留下任何文件"
    );
    assert!(
        !base.path().join("ws.write_file.tmp").exists(),
        "不应在允许根之外留下 tmp 文件"
    );
}

/// tmp 路径上已有文件：不覆盖也不跟随，直接报错（与 `write_pptx` 的 create_new 口径一致），
/// 目标文件与 tmp 路径上原有的文件都保持原样
#[tokio::test]
async fn test_write_file_refuses_existing_tmp_file() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let target = dir.path().join("note.txt");
    std::fs::write(&target, "OLD").unwrap();
    let tmp = dir.path().join("note.txt.write_file.tmp");
    std::fs::write(&tmp, "KEEP").unwrap();

    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "NEW" })),
    )
    .await
    .expect_err("tmp 路径被占用时必须报错");
    assert!(
        matches!(err, ToolError::Io(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "应为 AlreadyExists，实际: {err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "OLD",
        "目标文件不应被改动"
    );
    assert_eq!(
        std::fs::read_to_string(&tmp).unwrap(),
        "KEEP",
        "tmp 路径上已有的文件不应被覆盖"
    );
}

/// `<目标>.write_file.tmp` 被预置成指向受保护文件的符号链接：create_new 不跟随链接，
/// 直接报错，`.env` 内容不变
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_write_file_tmp_symlink_not_followed() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let tmp = dir.path().join("note.txt.write_file.tmp");

    // 无权限创建符号链接时（如 Windows 未开启开发者模式）跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&env, &tmp).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&env, &tmp).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let target = dir.path().join("note.txt");
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("tmp 路径被符号链接占用时必须报错");
    assert!(
        matches!(err, ToolError::Io(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "应为 AlreadyExists，实际: {err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// Windows 上建硬链接不需要管理员权限：`<目标>.write_file.tmp` 是 `.env` 的硬链接时，
/// create_new 同样不跟随、不覆盖，`.env` 内容不变
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_tmp_hardlink_not_followed() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let tmp = dir.path().join("note.txt.write_file.tmp");
    if std::fs::hard_link(&env, &tmp).is_err() {
        eprintln!("跳过：当前环境无法创建硬链接");
        return;
    }

    let target = dir.path().join("note.txt");
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("tmp 路径被硬链接占用时必须报错");
    assert!(
        matches!(err, ToolError::Io(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "应为 AlreadyExists，实际: {err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// 目标不存在时 Windows 会剥掉末级尾点 / 尾空格后落盘：`.env.` / `.env ` 字面上不撞名单、
/// canonicalize 也失败，此前会新建出真正的 `.env` 并写入完整内容 —— 按剥掉后的名字拒绝
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_rejects_new_protected_file_via_trailing_dot() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    for suffix in [".", " "] {
        let target = format!("{}{}", dir.path().join(".env").to_string_lossy(), suffix);
        let err = with_test_workspace(
            dir.path(),
            WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
        )
        .await
        .expect_err("必须拒绝经尾点 / 尾空格新建 .env");
        assert!(
            err.to_string().contains("受保护文件"),
            "错误信息应说明受保护，实际: {err}"
        );
        assert!(
            !dir.path().join(".env").exists(),
            "不应新建出 .env（suffix={suffix:?}）"
        );
    }
}

/// 命名数据流写法 `.env:backup` 的文件本体是 `.env`：字面上不命中名单，
/// write_file 此前会在受保护文件上建出数据流 —— 按文件本体拒绝（与读侧口径一致）
#[tokio::test]
async fn test_write_file_rejects_protected_file_via_named_stream() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let target = format!("{}:backup", env.to_string_lossy());

    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝经命名数据流写入受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// 目标尚不存在、父目录是指向工作目录内 `.ssh` 的符号链接：`keys/authorized_keys`
/// 落盘后会新建 `.ssh/authorized_keys`（此前目标不存在时不做祖先解析，放行）——按真实目录拒绝
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_write_file_rejects_new_protected_file_via_dir_symlink() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let ssh = dir.path().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let keys = dir.path().join("keys");

    // 无权限创建目录符号链接时（如 Windows 未开启开发者模式）跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(".ssh", &keys).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(".ssh", &keys).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建目录符号链接");
        return;
    }

    let target = keys.join("authorized_keys");
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "ssh-rsa AAAA" })),
    )
    .await
    .expect_err("必须拒绝经目录符号链接新建受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert!(
        !ssh.join("authorized_keys").exists(),
        "不应新建出 .ssh/authorized_keys"
    );
}

/// Windows 落盘名字归一：逐段剥尾点 / 尾空格、去数据流后缀、展开 8.3 短名
#[cfg(windows)]
#[test]
fn test_normalized_target_path_rule() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let base = dir.path().to_string_lossy();

    assert!(
        normalized_target_path(&format!("{base}\\.env.")).ends_with("/.env"),
        "末级尾点应剥掉"
    );
    assert!(
        normalized_target_path(&format!("{base}\\.env ")).ends_with("/.env"),
        "末级尾空格应剥掉"
    );
    assert!(
        normalized_target_path(&format!("{base}\\.ssh.\\id_rsa")).ends_with("/.ssh/id_rsa"),
        "中间目录尾点应逐段剥掉"
    );
    assert!(
        normalized_target_path(&format!("{base}\\nope~1:backup"))
            .to_lowercase()
            .ends_with("/nope~1"),
        "数据流后缀应去掉"
    );

    let Some(short_name) = windows_short_name(&env) else {
        eprintln!("跳过短名断言：当前卷未启用 8.3 短名");
        return;
    };
    let short = dir.path().join(&short_name);
    let landed = normalized_target_path(&short.to_string_lossy());
    assert!(
        landed.to_lowercase().ends_with("/.env"),
        "8.3 短名应展开为 .env，实际: {landed}"
    );
}

/// 命名数据流已存在时同样按文件本体拒绝：`.env:backup` 已存在，写它不应改动
/// `.env` 与已有的数据流本身
#[tokio::test]
async fn test_write_file_rejects_existing_named_stream_on_protected_file() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let stream = format!("{}:backup", env.to_string_lossy());
    std::fs::write(&stream, "OLD").unwrap();

    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": stream, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝写入受保护文件上已存在的命名数据流");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
    assert_eq!(
        std::fs::read_to_string(&stream).unwrap(),
        "OLD",
        "已有的命名数据流不应被改动"
    );
}

/// Windows 对每一级路径段都会剥掉尾点 / 尾空格：中间目录 `.ssh.` 不存在时，
/// `.ssh.\id_rsa` 实际会新建 `.ssh/id_rsa`（此前只 trim 末级，能绕过）——逐段归一后拒绝
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_rejects_new_protected_file_via_dir_trailing_dot() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    for (dir_name, file_name) in [(".ssh.", "id_rsa"), (".SSH.", "authorized_keys")] {
        let target = dir.path().join(dir_name).join(file_name);
        let err = with_test_workspace(
            dir.path(),
            WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
        )
        .await
        .expect_err("必须拒绝经中间目录尾点新建受保护文件");
        assert!(
            err.to_string().contains("受保护文件"),
            "错误信息应说明受保护，实际: {err}"
        );
        assert!(
            !dir.path().join(".ssh").exists(),
            "不应新建出 .ssh 目录（{dir_name}）"
        );
    }
}

/// Windows 8.3 短名 + 命名数据流：`ENV~1:backup` 字面不命中名单、canonicalize 也不成功，
/// 此前两个分支都拦不住（`write_excel` 等会在 `.env` 上写数据流）——按短名展开后的本体拒绝
#[cfg(windows)]
#[tokio::test]
async fn test_write_file_rejects_short_name_stream_on_protected_file() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "KEEP=1").unwrap();
    let Some(short_name) = windows_short_name(&env) else {
        eprintln!("跳过：当前卷未启用 8.3 短名");
        return;
    };

    let target = format!("{}:backup", dir.path().join(&short_name).to_string_lossy());
    let err = with_test_workspace(
        dir.path(),
        WriteFile.execute(serde_json::json!({ "path": target, "content": "pwned" })),
    )
    .await
    .expect_err("必须拒绝经 8.3 短名 + 命名数据流写入受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "KEEP=1",
        "受保护文件内容不应被改动"
    );
}

/// 取文件名的 8.3 短名；卷未启用短名（结果与原名相同）或调用失败时返回 None
#[cfg(windows)]
fn windows_short_name(path: &std::path::Path) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetShortPathNameW(
            lpsz_long_path: *const u16,
            lpsz_short_path: *mut u16,
            cch_buffer: u32,
        ) -> u32;
    }
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = vec![0u16; 512];
    let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return None;
    }
    let short = String::from_utf16_lossy(&buf[..n as usize]);
    let long = path.to_string_lossy().to_string();
    if short.eq_ignore_ascii_case(&long) {
        return None;
    }
    std::path::Path::new(&short)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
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

/// run_command 超时必须终止子进程（kill_on_drop）：否则孤儿进程继续运行，
/// 且仍持有注入的 secret 环境变量
#[tokio::test]
async fn test_run_command_timeout_kills_child() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let marker = dir.path().join("marker.txt");
    // 子进程要 3 秒后才写 marker；给 1 秒超时 → 进程必须被杀，marker 不应出现
    #[cfg(windows)]
    let command = format!(
        "ping -n 4 127.0.0.1 >nul && echo done>\"{}\"",
        marker.display()
    );
    #[cfg(not(windows))]
    let command = format!("sleep 3 && echo done > \"{}\"", marker.display());

    let start = std::time::Instant::now();
    let err = with_test_workspace(
        dir.path(),
        RunCommand::new(None).execute(serde_json::json!({
            "command": command,
            "timeout": 1
        })),
    )
    .await
    .expect_err("超时必须返回错误");
    assert!(err.to_string().contains("命令超时"), "实际错误: {err}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "超时应立即返回（实际 {:?}）",
        start.elapsed()
    );

    // 等过子进程原本的写入时刻：若没被杀掉，marker 会被写出来
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    assert!(
        !marker.exists(),
        "超时后子进程应已被终止，不应再写出 marker"
    );
}

#[test]
fn test_search_content_parallel_safe() {
    let tool = SearchContent;
    assert!(tool.parallel_safe());
}

#[test]
fn test_builtin_registry() {
    let reg = builtin_registry(&crate::core::Config::default());
    // 35 内置 + 4 个 BCP 上下文折叠工具（D23 P1）
    assert_eq!(reg.len(), 39);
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
    assert!(reg.get("write_pptx").is_some());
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
    let blocked = [
        "config.toml",
        ".env",
        "w.json",
        "/etc/passwd",
        ".ssh/id_rsa",
    ];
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
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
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
        origin: "tui".to_string(),
        approver: None,
        approval_gate_active: false,
        memory_scope: crate::agent::TUI_SCOPE.to_string(),
        incognito: false,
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

/// 在临时工作区作用域内执行：路径校验以当前会话工作区为准（工具要求工作区已绑定）
async fn with_test_workspace<T>(
    dir: &std::path::Path,
    fut: impl std::future::Future<Output = T>,
) -> T {
    let scope = Arc::new(crate::core::SessionScope {
        workspace: dir.to_string_lossy().replace('\\', "/"),
        context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
        origin: "tui".to_string(),
        approver: None,
        approval_gate_active: false,
        memory_scope: crate::agent::TUI_SCOPE.to_string(),
        incognito: false,
    });
    crate::core::with_session_scope(scope, fut).await
}

/// 在临时工作区作用域内执行 search_content
async fn search_in(dir: &std::path::Path, args: Value) -> Result<String, ToolError> {
    with_test_workspace(dir, SearchContent.execute(args)).await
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

/// 显式指定单个受保护文件（如 .env）：与 read_file / read_pdf 同一口径，直接拒绝
#[tokio::test]
async fn test_search_content_rejects_protected_file() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "needle_env_secret=1").unwrap();

    let err = search_in(
        dir.path(),
        serde_json::json!({
            "pattern": "needle",
            "path": env.to_string_lossy(),
        }),
    )
    .await
    .expect_err("必须拒绝搜索受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
}

/// 目录遍历时跳过受保护文件（hidden(false) 会走进隐藏文件，必须显式过滤）
#[tokio::test]
async fn test_search_content_walk_skips_protected_files() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    std::fs::write(dir.path().join("note.txt"), "needle_inside").unwrap();
    std::fs::write(dir.path().join(".env"), "needle_env_secret=1").unwrap();
    std::fs::write(dir.path().join("config.toml"), "needle_toml = 1").unwrap();

    let out = search_in(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .expect("搜索应成功");
    assert!(out.contains("needle_inside"), "普通文件应可搜到: {out}");
    assert!(out.contains("找到 1 处匹配"), "受保护文件不应计入: {out}");
    assert!(
        !out.contains("needle_env_secret") && !out.contains("needle_toml"),
        "受保护文件内容不应泄露: {out}"
    );
}

/// 显式指定的路径是符号链接、真实目标为受保护文件（notes.txt -> .env）：同样拒绝
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_search_content_rejects_protected_file_via_symlink() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let env = dir.path().join(".env");
    std::fs::write(&env, "needle_env_secret=1").unwrap();
    let alias = dir.path().join("notes.txt");
    // 无权限创建符号链接时（如 Windows 未开启开发者模式）跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&env, &alias).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&env, &alias).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let err = search_in(
        dir.path(),
        serde_json::json!({
            "pattern": "needle",
            "path": alias.to_string_lossy(),
        }),
    )
    .await
    .expect_err("必须拒绝经符号链接搜索受保护文件");
    assert!(
        err.to_string().contains("受保护文件"),
        "错误信息应说明受保护，实际: {err}"
    );
}

/// 目录遍历按符号链接的**真实目标**判断：不读工作目录外的目标（与 read_file 的边界一致），
/// 也不读换个名字指向受保护文件的别名链接
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_search_content_walk_skips_symlink_escaping_workspace() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let outside = tempfile::tempdir().expect("创建临时目录失败");
    let target = outside.path().join("secret.txt");
    std::fs::write(&target, "needle_outside").unwrap();
    std::fs::write(dir.path().join("note.txt"), "needle_inside").unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "needle_env_secret=1").unwrap();

    // 无权限创建符号链接时（如 Windows 未开启开发者模式）跳过本用例
    let link = dir.path().join("link.txt");
    let alias = dir.path().join("alias.txt");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link).is_ok()
        && std::os::unix::fs::symlink(&env, &alias).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, &link).is_ok()
        && std::os::windows::fs::symlink_file(&env, &alias).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let out = search_in(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .expect("搜索应成功");
    assert!(out.contains("needle_inside"), "普通文件应可搜到: {out}");
    assert!(out.contains("找到 1 处匹配"), "符号链接目标不应计入: {out}");
    assert!(
        !out.contains("needle_outside"),
        "不应读到工作目录外的符号链接目标: {out}"
    );
    assert!(
        !out.contains("needle_env_secret"),
        "不应经别名链接读到受保护文件: {out}"
    );
}

/// 目录遍历不进入指向工作目录外的「目录链接」：Linux 的目录符号链接，
/// 以及 Windows 的 junction（无需特权即可创建）。两层保障都要固定住：
/// 遍历器默认不跟随目录链接；链接条目本身也按真实目标被跳过
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_search_content_walk_skips_linked_directory_escaping_workspace() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let outside = tempfile::tempdir().expect("创建临时目录失败");
    std::fs::write(outside.path().join("secret.txt"), "needle_outside").unwrap();
    std::fs::write(dir.path().join("note.txt"), "needle_inside").unwrap();
    let link = dir.path().join("linked_dir");

    // 无权限创建目录链接时跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(outside.path(), &link).is_ok();
    #[cfg(windows)]
    let linked = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(outside.path())
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if !linked {
        eprintln!("跳过：当前环境无法创建目录链接");
        return;
    }

    // 链接条目本身按真实目标判定：指向工作目录外的目录链接应被拒绝
    let roots = vec![dir.path().canonicalize().unwrap()];
    assert!(
        real_target_forbidden(&link, &roots),
        "指向工作目录外的目录链接应按真实目标拒绝"
    );

    let out = search_in(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .expect("搜索应成功");
    assert!(out.contains("needle_inside"), "普通文件应可搜到: {out}");
    assert!(
        out.contains("找到 1 处匹配"),
        "工作目录外的链接目录不应被搜索: {out}"
    );
    assert!(
        !out.contains("needle_outside"),
        "不应进入指向工作目录外的目录链接: {out}"
    );
}

/// NTFS 数据流写法（默认流 `.env::$DATA`、命名流 `.env:backup`）字面上都不命中受保护名单：
/// 按文件本体判断，与直接搜索 `.env` 同样被拒绝
#[cfg(windows)]
#[tokio::test]
async fn test_search_content_rejects_protected_file_via_data_stream() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    std::fs::write(dir.path().join(".env"), "needle_env_secret").unwrap();
    // 命名数据流：默认流之外另写一份内容（临时目录不在 NTFS 上时建不出命名流，跳过）
    if std::fs::write(dir.path().join(".env:backup"), "needle_stream_secret").is_err() {
        eprintln!("跳过：临时目录所在文件系统不支持命名数据流");
        return;
    }

    for (stream, pattern) in [
        (".env::$DATA", "needle_env_secret"),
        (".env:backup", "needle_stream_secret"),
    ] {
        let err = search_in(
            dir.path(),
            serde_json::json!({
                "pattern": pattern,
                "path": dir.path().join(stream).to_string_lossy().to_string()
            }),
        )
        .await
        .expect_err(&format!("必须拒绝搜索受保护文件的数据流 {stream}"));
        assert!(
            err.to_string().contains("受保护文件"),
            "{stream} 错误信息应说明受保护，实际: {err}"
        );
    }
}

/// 真实目标仍在工作目录内的符号链接照常搜索：边界校验不能误伤，
/// 且判断用的会话工作区要在遍历线程里生效（spawn_blocking 读不到 task-local 作用域）
#[cfg(any(unix, windows))]
#[tokio::test]
async fn test_search_content_walk_follows_symlink_inside_workspace() {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    std::fs::write(dir.path().join("note.txt"), "needle_inside").unwrap();
    let alias = dir.path().join("alias.txt");

    // 无权限创建符号链接时（如 Windows 未开启开发者模式）跳过本用例
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(dir.path().join("note.txt"), &alias).is_ok();
    #[cfg(windows)]
    let linked =
        std::os::windows::fs::symlink_file(dir.path().join("note.txt"), &alias).is_ok();
    if !linked {
        eprintln!("跳过：当前环境无法创建符号链接");
        return;
    }

    let out = search_in(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .expect("搜索应成功");
    assert!(out.contains("note.txt"), "原文件应可搜到: {out}");
    assert!(
        out.contains("alias.txt"),
        "工作目录内的符号链接应可搜到: {out}"
    );
    assert!(out.contains("找到 2 处匹配"), "原文件与链接各算一处: {out}");
}

/// 真实目标判定用的是**传入的会话工作区根**，而不是进程级全局工作区：
/// 目标落在给定的根内才放行；受保护名单的判定与根无关
#[test]
fn test_real_target_forbidden_uses_given_roots() {
    let root_a = tempfile::tempdir().expect("创建临时目录失败");
    let root_b = tempfile::tempdir().expect("创建临时目录失败");
    let inside = root_a.path().join("note.txt");
    std::fs::write(&inside, "x").unwrap();
    let env = root_a.path().join(".env");
    std::fs::write(&env, "x").unwrap();
    let outside = root_b.path().join("note.txt");
    std::fs::write(&outside, "x").unwrap();

    let roots_a = vec![root_a.path().canonicalize().unwrap()];
    assert!(
        !real_target_forbidden(&inside, &roots_a),
        "根内普通文件应放行"
    );
    assert!(real_target_forbidden(&outside, &roots_a), "根外目标应拒绝");
    assert!(
        real_target_forbidden(&env, &roots_a),
        "根内的受保护文件应拒绝（与根无关）"
    );
    assert!(
        !real_target_forbidden(&root_a.path().join("missing.txt"), &roots_a),
        "不存在的目标无可读内容，不判为禁止"
    );
    assert!(
        real_target_forbidden(&inside, &[]),
        "根列表为空时一律拒绝（fail-closed）"
    );
}

/// NTFS 数据流写法按文件本体判受保护：`.env::$DATA` / `.env:backup` 的本体都是 `.env`
#[test]
fn test_is_protected_path_or_stream() {
    for p in [".env::$DATA", "/ws/.env:backup", "C:\\ws\\config.json:old"] {
        assert!(is_protected_path_or_stream(p), "{p} 应按文件本体判为受保护");
    }
    for p in ["/ws/notes.txt", "/ws/notes.txt:v2", "C:"] {
        assert!(!is_protected_path_or_stream(p), "{p} 不应被误判为受保护");
    }
}

// ---------------------------------------------------------------------------
// 审查 A · S2 集成回归
// ---------------------------------------------------------------------------

/// 2：内置快路径 `cat` 的相对路径以 `cwd` 参数为基准
#[tokio::test]
async fn test_fastpath_cat_respects_cwd_param() {
    let base = tempfile::tempdir().expect("临时目录");
    std::fs::create_dir_all(base.path().join("sub")).unwrap();
    std::fs::write(base.path().join("data.txt"), "root-content").unwrap();
    std::fs::write(base.path().join("sub/data.txt"), "sub-content").unwrap();
    let tool = RunCommand::new(None);
    let sub = base.path().join("sub").to_string_lossy().to_string();

    let out = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "cat data.txt", "cwd": sub })),
    )
    .await
    .expect("cat 应成功");
    assert!(out.contains("sub-content"), "应读 cwd 下的文件: {out}");
    assert!(!out.contains("root-content"), "不应读工作区根的文件: {out}");

    // 无 cwd 时仍有旧语义（工作区根）
    let out_root = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "cat data.txt" })),
    )
    .await
    .expect("cat 应成功");
    assert!(out_root.contains("root-content"), "{out_root}");
}

/// 3：命令输出里含旧 sentinel 字面量时，不再截断/串位
#[tokio::test]
async fn test_persistent_shell_marker_literal_does_not_break_stream() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("临时目录");
    let tool = RunCommand::new(None).with_persistent(true);

    let first = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "echo __RHERMES_END__ 0" })),
    )
    .await
    .expect("第一条命令应成功");
    assert!(
        first.contains("__RHERMES_END__ 0"),
        "字面量应作为普通输出保留: {first}"
    );

    let second = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "echo after-marker" })),
    )
    .await
    .expect("第二条命令应成功");
    assert!(second.contains("after-marker"), "流不应串位: {second}");

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// 4：读 stdin 的命令（sort）不再吞 sentinel 挂到超时
#[tokio::test]
async fn test_persistent_shell_stdin_reading_command_does_not_hang() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("临时目录");
    let tool = RunCommand::new(None).with_persistent(true);
    let started = std::time::Instant::now();

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        with_test_workspace(
            base.path(),
            tool.execute(serde_json::json!({ "command": "sort" })),
        ),
    )
    .await
    .expect("读 stdin 的命令不应挂住")
    .expect("sort 应成功");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "应在 5s 内返回，实际 {:?}: {out}",
        started.elapsed()
    );

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// 1：孤儿管道场景下，残留的孙进程真的被杀掉（进程表检查，不只看耗时）
///
/// 用「复制成唯一名字的 ping.exe」当孙进程，避免与并行跑的其他孤儿测试混淆。
/// `start /B` 不接受带空格的未加引号路径、而加引号又会被当成窗口标题（部分系统会挂），
/// 所以本测试优先选一个**无空格**的临时目录；找不到就跳过并说明（CI 的 TEMP 无空格）。
#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_orphan_grandchild_is_actually_killed() {
    let no_space_parent = std::env::temp_dir();
    let no_space_parent = if no_space_parent.to_string_lossy().contains(' ') {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    } else {
        Some(no_space_parent)
    };
    let Some(parent) = no_space_parent.filter(|p| !p.to_string_lossy().contains(' ')) else {
        eprintln!("跳过：没有无空格的临时目录，cmd 的 start /B 无法可靠引用带空格路径");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("rhermes-orphan-")
        .tempdir_in(&parent)
        .expect("在无空格目录建临时目录");
    let unique_name = format!("rhermes_probe_{}.exe", std::process::id());
    let probe = dir.path().join(&unique_name);
    std::fs::copy(r"C:\Windows\System32\PING.EXE", &probe).expect("复制 ping.exe 失败");

    let tool = RunCommand::new(None);
    // 根 cmd 立即退出；探针进程作为孙进程占着 stdout 约 5s
    let command = format!("start /B {} -n 6 127.0.0.1", probe.display());
    let out = with_test_workspace(
        dir.path(),
        tool.execute(serde_json::json!({ "command": command, "timeout": 10 })),
    )
    .await
    .expect("命令应成功返回");
    assert!(
        out.contains("残留子进程"),
        "应检测到孤儿管道并收尾: {out}"
    );

    // 立即查进程表：若树杀是空操作，唯一命名的探针进程仍在
    let list = std::process::Command::new("tasklist")
        .args([
            "/FI",
            &format!("IMAGENAME eq {unique_name}"),
            "/FO",
            "CSV",
            "/NH",
        ])
        .output()
        .expect("tasklist 应可运行");
    let text = String::from_utf8_lossy(&list.stdout).to_lowercase();
    assert!(
        !text.contains(&unique_name.to_lowercase()),
        "孙进程未被真正杀掉，仍在运行: {text}"
    );
}

/// 5：Windows 中文输出不乱码（chcp 65001 + UTF-8 字节）
#[tokio::test]
async fn test_chinese_output_is_not_garbled() {
    let base = tempfile::tempdir().expect("临时目录");
    let tool = RunCommand::new(None);
    let out = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "echo 你好世界" })),
    )
    .await
    .expect("echo 应成功");
    assert!(out.contains("你好世界"), "中文输出被破坏: {out}");
}

/// 7：commands 条数硬上限
#[tokio::test]
async fn test_run_commands_rejects_more_than_limit() {
    let tool = RunCommands::new(None);
    let commands: Vec<String> = (0..21).map(|i| format!("echo {i}")).collect();
    let err = tool
        .execute(serde_json::json!({ "commands": commands }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("最多 20 条"), "{err}");
}

/// 7：整批总超时 —— 到期未跑的条目标记为未执行，不静默丢弃
#[tokio::test]
async fn test_run_commands_total_timeout_marks_remaining() {
    let base = tempfile::tempdir().expect("临时目录");
    let tool = RunCommands::new(None);
    #[cfg(target_os = "windows")]
    let slow = "ping -n 5 127.0.0.1 >nul";
    #[cfg(not(target_os = "windows"))]
    let slow = "sleep 4";

    let out = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({
            "commands": [slow, "echo shouldn't-run"],
            "parallel": false,
            "total_timeout": 1
        })),
    )
    .await
    .expect("批量应返回结果");
    let v: serde_json::Value = serde_json::from_str(&out).expect("应是 JSON");
    assert_eq!(v["timed_out"], true, "{out}");
    let results = v["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "未执行条目也要占位: {out}");
    assert!(
        results[1]["output"].as_str().unwrap_or("").contains("未执行"),
        "{out}"
    );
}

// ---------------------------------------------------------------------------
// 审查 A · M 级回归（13/14）
// ---------------------------------------------------------------------------

/// 13：单条 `{cmd, timeout}` 覆盖全局默认（不再被全局 timeout 反压）
#[tokio::test]
async fn test_run_commands_per_command_timeout_overrides_global() {
    let dir = tempfile::tempdir().expect("临时目录");
    #[cfg(windows)]
    let slow = "ping -n 5 127.0.0.1 >nul";
    #[cfg(not(windows))]
    let slow = "sleep 4";

    let started = std::time::Instant::now();
    let out = with_test_workspace(
        dir.path(),
        RunCommands::new(None).execute(serde_json::json!({
            "commands": [
                { "cmd": slow, "timeout": 1 },
                "echo quick"
            ],
            "timeout": 30,        // 全局默认 30s：若优先级反了，第一条会跑 30s
            "parallel": false
        })),
    )
    .await
    .expect("批量应返回结果");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "单条 timeout 应生效（实际 {:?}）",
        started.elapsed()
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["results"][0]["exit_code"], -1, "{out}");
    assert!(
        v["results"][0]["output"]
            .as_str()
            .unwrap_or("")
            .contains("命令超时"),
        "{out}"
    );
    assert_eq!(v["results"][1]["exit_code"], 0, "第二条不受影响: {out}");
}

/// 14：合法大输出仍持续产出时，不能被误判为「残留子进程」
#[tokio::test]
async fn test_large_streaming_output_not_misreported_as_orphan() {
    let dir = tempfile::tempdir().expect("临时目录");
    #[cfg(windows)]
    let cmd = "for /l %i in (1,1,4000) do @echo line_%i";
    #[cfg(not(windows))]
    let cmd = "seq 1 4000";
    // 尾行标记随命令输出格式而变（Windows `echo line_N` / Unix `seq`）
    #[cfg(windows)]
    let tail_marker = "line_4000";
    #[cfg(not(windows))]
    let tail_marker = "4000";
    let out = with_test_workspace(
        dir.path(),
        RunCommand::new(None).execute(serde_json::json!({ "command": cmd, "timeout": 30 })),
    )
    .await
    .expect("命令应成功");
    assert!(
        !out.contains("残留子进程"),
        "大输出不应误报孤儿: {}",
        &out[..out.len().min(300)]
    );
    assert!(out.contains(tail_marker), "输出应完整保留尾部");
}

// ---------------------------------------------------------------------------
// 审查补充 · N1/N2（persistent shell stdin）
// ---------------------------------------------------------------------------

/// N1：用户自带 `<` 重定向不被 nul 覆盖
#[tokio::test]
async fn test_persistent_shell_respects_user_stdin_redirect() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("临时目录");
    std::fs::write(base.path().join("src.txt"), "b\na\n").unwrap();
    let tool = RunCommand::new(None).with_persistent(true);

    let out = with_test_workspace(
        base.path(),
        tool.execute(serde_json::json!({ "command": "sort < src.txt" })),
    )
    .await
    .expect("sort < src.txt 应成功");
    assert!(out.contains('a') && out.contains('b'), "应读到文件内容: {out}");
    // 排序结果 a 在 b 之前
    let a = out.find('a').unwrap_or(usize::MAX);
    let b = out.rfind('b').unwrap_or(0);
    assert!(a < b, "应是排序后的内容: {out}");

    crate::tools::persistent_shell::reset_persistent_shell().await;
}

/// N2：链式结构下 nul 只作用于外层，读 stdin 的命令不再吞 sentinel/挂死
#[tokio::test]
async fn test_persistent_shell_chained_stdin_does_not_hang() {
    let _serial = PERSIST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::tools::persistent_shell::reset_persistent_shell().await;
    let base = tempfile::tempdir().expect("临时目录");
    let tool = RunCommand::new(None).with_persistent(true);

    let started = std::time::Instant::now();
    let chained = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        with_test_workspace(
            base.path(),
            tool.execute(serde_json::json!({ "command": "sort & echo tail" })),
        ),
    )
    .await
    .expect("链式命令不应挂死")
    .expect("链式命令应成功");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "应在 5s 内返回（实际 {:?}）",
        started.elapsed()
    );
    assert!(chained.contains("tail"), "echo tail 应执行: {chained}");

    #[cfg(windows)]
    let piped = "sort | findstr x";
    #[cfg(not(windows))]
    let piped = "sort | cat";
    let piped_out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        with_test_workspace(
            base.path(),
            tool.execute(serde_json::json!({ "command": piped })),
        ),
    )
    .await
    .expect("管道命令不应挂死")
    .expect("管道命令应成功");
    let _ = piped_out;

    crate::tools::persistent_shell::reset_persistent_shell().await;
}
