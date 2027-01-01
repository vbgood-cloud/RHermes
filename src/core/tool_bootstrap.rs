//! AI 自装工具预检
//!
//! 目标目录固定为 `home/bin`，仅通过子进程 PATH 前缀生效，不修改系统环境。
//! 默认关闭，需在 init 向导里主动开启；开启后预装 uv 与 Node.js（Windows 用户级绿色安装）。
//! 安装失败会留下 `home/bin/.bootstrap-failed` 标记，24 小时内不再重试。

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use tokio::process::Command;

/// 预装清单
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapTool {
    Uv,
    Node,
    Npm,
}

impl BootstrapTool {
    /// Windows 可执行名
    pub fn exe_name(self) -> &'static str {
        match self {
            Self::Uv => "uv.exe",
            Self::Node => "node.exe",
            Self::Npm => "npm.cmd",
        }
    }
}

/// `home/bin` 下目标可执行路径
pub fn tool_path(bin_dir: &Path, tool: BootstrapTool) -> PathBuf {
    bin_dir.join(tool.exe_name())
}

/// 安装失败标记文件名（位于 `home/bin`）
#[cfg(windows)]
const FAIL_MARKER: &str = ".bootstrap-failed";
/// 失败后的冷却时间：24 小时内不再重试，避免每次启动都卡在同一处
#[cfg(windows)]
const RETRY_COOLDOWN: Duration = Duration::from_secs(24 * 60 * 60);

#[cfg(windows)]
fn marker_path(bin_dir: &Path) -> PathBuf {
    bin_dir.join(FAIL_MARKER)
}

/// 距离上次失败不足冷却时间时返回已过去的时长
#[cfg(windows)]
fn recent_failure(bin_dir: &Path) -> Option<Duration> {
    let modified = std::fs::metadata(marker_path(bin_dir))
        .ok()?
        .modified()
        .ok()?;
    let age = std::time::SystemTime::now().duration_since(modified).ok()?;
    (age < RETRY_COOLDOWN).then_some(age)
}

/// 逐个检查并安装缺失工具；返回人类可读结果。
pub async fn ensure_tools(bin_dir: &Path, enabled: bool) -> String {
    if !enabled {
        return "AI 自装工具预检已关闭（agent.bootstrap_tools = false）".into();
    }
    // 预装逻辑依赖 Windows 的 cmd/PowerShell 与 .exe 安装包：非 Windows 直接跳过，
    // 避免 `bootstrap_tools = true` 在 Linux/macOS 上每次启动都报"启动安装进程失败"。
    #[cfg(not(windows))]
    {
        let _ = bin_dir;
        tracing::warn!("AI 自装工具预检仅支持 Windows，当前平台已跳过（请用系统包管理器安装 uv/node）");
        return "AI 自装工具预检仅支持 Windows，已跳过".into();
    }
    #[cfg(windows)]
    {
    if let Err(e) = std::fs::create_dir_all(bin_dir) {
        return format!("创建 {} 失败: {e}", bin_dir.display());
    }
    if let Some(age) = recent_failure(bin_dir) {
        return format!(
            "上次安装失败（{} 小时前），24 小时内不再重试",
            age.as_secs() / 3600
        );
    }

    let mut report = Vec::new();
    let mut failed = false;
    for tool in [BootstrapTool::Uv, BootstrapTool::Node, BootstrapTool::Npm] {
        let path = tool_path(bin_dir, tool);
        if path.exists() {
            report.push(format!("{} 已存在", tool.exe_name()));
            continue;
        }
        match install(bin_dir, tool).await {
            Ok(message) => report.push(message),
            Err(error) => {
                failed = true;
                report.push(format!("{} 安装失败: {error}", tool.exe_name()));
            }
        }
    }

    // 成功（或全部已存在）时清除标记，失败时刷新标记时间
    if failed {
        let _ = std::fs::write(
            marker_path(bin_dir),
            "上一次工具安装失败，24 小时内不再重试\n",
        );
    } else {
        let _ = std::fs::remove_file(marker_path(bin_dir));
    }

    report.join("；")
    }

}

#[cfg(windows)]
async fn install(bin_dir: &Path, tool: BootstrapTool) -> Result<String, String> {
    match tool {
        BootstrapTool::Uv => install_uv(bin_dir).await,
        BootstrapTool::Node => install_node(bin_dir).await,
        BootstrapTool::Npm => install_npm(bin_dir).await,
    }
}

/// uv 官方 standalone installer，`--bin` 强制落 `home/bin`
#[cfg(windows)]
async fn install_uv(bin_dir: &Path) -> Result<String, String> {
    let bin = bin_dir.display();
    let command = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"$env:UV_INSTALL_DIR = '{bin}'; irm https://astral.sh/uv/install.ps1 | iex\""
    );
    run_installer(&command)
        .await
        .map(|_| format!("uv: 已安装到 {bin}"))
}

/// Node.js Windows zip 绿色包；解出 node.exe 到 `home/bin`
#[cfg(windows)]
async fn install_node(bin_dir: &Path) -> Result<String, String> {
    const VERSION: &str = "v22.14.0";
    const URL: &str = "https://nodejs.org/dist/v22.14.0/node-v22.14.0-win-x64.zip";
    let archive = bin_dir.join(format!("node-{VERSION}-win-x64.zip"));
    let extract_dir = bin_dir.join(format!("node-{VERSION}-win-x64"));
    let node_source = extract_dir.join("node.exe");
    let node_target = bin_dir.join("node.exe");

    let command = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"Invoke-WebRequest -Uri '{URL}' -OutFile '{}'; Expand-Archive -Path '{}' -DestinationPath '{}' -Force; Copy-Item -Path '{}' -Destination '{}' -Force\"",
        archive.display(),
        archive.display(),
        extract_dir.display(),
        node_source.display(),
        node_target.display(),
    );
    run_installer(&command).await?;
    if !node_target.exists() {
        return Err("下载或解压后未找到 node.exe".into());
    }
    let _ = std::fs::remove_file(&archive);
    Ok(format!("node: 已安装到 {}", node_target.display()))
}

/// npm 官方绿色包；解出运行时目录并生成 `home/bin/npm.cmd`/`npx.cmd`
#[cfg(windows)]
async fn install_npm(bin_dir: &Path) -> Result<String, String> {
    const VERSION: &str = "10.9.2";
    const URL: &str = "https://registry.npmjs.org/npm/-/npm-10.9.2.tgz";
    let archive = bin_dir.join(format!("npm-{VERSION}.tgz"));
    let extract_dir = bin_dir.join(format!("npm-{VERSION}"));
    let npm_root = extract_dir.join("package");

    let command = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"Invoke-WebRequest -Uri '{URL}' -OutFile '{}'; tar -xzf '{}' -C '{}'\"",
        archive.display(),
        archive.display(),
        extract_dir.display(),
    );
    run_installer(&command).await?;
    let _ = std::fs::remove_file(&archive);

    // 先确认下载内容完整，再写转发脚本：
    // 否则下载失败时残留的 npm.cmd/npx.cmd 会被下次预检判为「已存在」而永久跳过
    install_npm_from(&npm_root, bin_dir)
}

/// 从已解压的 npm 包目录生成 `npm.cmd` / `npx.cmd`
#[cfg(windows)]
fn install_npm_from(npm_root: &Path, bin_dir: &Path) -> Result<String, String> {
    let npm_cli = npm_root.join("bin").join("npm-cli.js");
    let npx_cli = npm_root.join("bin").join("npx-cli.js");
    if !npm_cli.exists() {
        return Err("下载或解压后未找到 npm-cli.js".into());
    }
    if !npx_cli.exists() {
        return Err("下载或解压后未找到 npx-cli.js".into());
    }

    let npm_cmd = bin_dir.join("npm.cmd");
    let npx_cmd = bin_dir.join("npx.cmd");
    std::fs::write(&npm_cmd, cli_bootstrap(&npm_cli))
        .map_err(|e| format!("写入 npm.cmd 失败: {e}"))?;
    std::fs::write(&npx_cmd, cli_bootstrap(&npx_cli))
        .map_err(|e| format!("写入 npx.cmd 失败: {e}"))?;
    Ok(format!(
        "npm/npx 已安装到 {} / {}",
        npm_cmd.display(),
        npx_cmd.display()
    ))
}

/// 生成转发到 Node CLI 的 Windows batch 入口
#[cfg(windows)]
fn cli_bootstrap(cli_script: &Path) -> String {
    format!(
        "@echo off\r\nset \"NODE_EXE=%~dp0node.exe\"\r\nset \"CLI_SCRIPT={}\"\r\nif not exist \"%NODE_EXE%\" exit /b 1\r\nif not exist \"%CLI_SCRIPT%\" exit /b 1\r\n\"%NODE_EXE%\" \"%CLI_SCRIPT%\" %*\r\n",
        cli_script.display()
    )
}

#[cfg(windows)]
async fn run_installer(command: &str) -> Result<(), String> {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", command]);
    cmd.stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(300), cmd.output())
        .await
        .map_err(|_| "安装超时（300s）".to_string())?
        .map_err(|e| format!("启动安装进程失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "退出码 {}；stderr={:.400}; stdout={:.400}",
            output.status.code().unwrap_or(-1),
            stderr.trim(),
            stdout.trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_path_uses_bin_dir() {
        let bin = Path::new("E:/app/home/bin");
        assert_eq!(
            tool_path(bin, BootstrapTool::Uv),
            bin.join("uv.exe")
        );
        assert_eq!(
            tool_path(bin, BootstrapTool::Node),
            bin.join("node.exe")
        );
    }

    #[tokio::test]
    async fn test_ensure_tools_disabled_reports_without_install() {
        let bin = Path::new(".tmp-tests").join("rhermes-bootstrap-disabled");
        let report = ensure_tools(&bin, false).await;
        assert!(report.contains("预检已关闭"), "got: {report}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_ensure_tools_skips_existing() {
        let tmp = Path::new(".tmp-tests").join(format!(
            "rhermes-bootstrap-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tool_path(&tmp, BootstrapTool::Uv), b"").unwrap();
        std::fs::write(tool_path(&tmp, BootstrapTool::Node), b"").unwrap();
        std::fs::write(tool_path(&tmp, BootstrapTool::Npm), b"").unwrap();
        let report = ensure_tools(&tmp, true).await;
        assert!(report.contains("已存在"), "got: {report}");
        assert!(!report.contains("安装失败"), "got: {report}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_ensure_tools_respects_failure_marker() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(marker_path(tmp.path()), "上一次失败\n").unwrap();

        let report = ensure_tools(tmp.path(), true).await;
        assert!(report.contains("不再重试"), "got: {report}");
        // 冷却期内不应尝试安装，也不应产生任何工具文件
        assert!(!tool_path(tmp.path(), BootstrapTool::Uv).exists());
        assert!(!tool_path(tmp.path(), BootstrapTool::Node).exists());
        assert!(!tool_path(tmp.path(), BootstrapTool::Npm).exists());
    }

    #[cfg(windows)]
    #[test]
    fn test_install_npm_from_missing_cli_leaves_no_shims() {
        // 下载/解压不完整时必须直接失败，且不能留下 npm.cmd / npx.cmd，
        // 否则下次预检会把残留桩判为「已存在」而永久跳过安装。
        let tmp = tempfile::tempdir().unwrap();
        let npm_root = tmp.path().join("package");
        std::fs::create_dir_all(&npm_root).unwrap();

        let err = install_npm_from(&npm_root, tmp.path()).expect_err("缺少 CLI 时必须失败");
        assert!(err.contains("npm-cli.js"), "got: {err}");
        assert!(!tmp.path().join("npm.cmd").exists(), "不应留下 npm.cmd");
        assert!(!tmp.path().join("npx.cmd").exists(), "不应留下 npx.cmd");
    }

    /// B9：关闭时返回说明；非 Windows 平台即使开启也明确跳过
    #[tokio::test]
    async fn test_ensure_tools_disabled_and_platform_gate() {
        let dir = tempfile::tempdir().unwrap();
        let msg = ensure_tools(dir.path(), false).await;
        assert!(msg.contains("已关闭"), "{msg}");

        #[cfg(not(windows))]
        {
            let msg = ensure_tools(dir.path(), true).await;
            assert!(msg.contains("仅支持 Windows"), "{msg}");
        }
    }
}
