//! AI 自装工具预检
//!
//! 目标目录固定为 `home/bin`，仅通过子进程 PATH 前缀生效，不修改系统环境。
//! 默认预装 uv 与 Node.js（Windows 用户级绿色安装）。

use std::path::{Path, PathBuf};
use std::time::Duration;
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

/// 逐个检查并安装缺失工具；返回人类可读结果。
pub async fn ensure_tools(bin_dir: &Path, enabled: bool) -> String {
    if !enabled {
        return "AI 自装工具预检已关闭（agent.bootstrap_tools = false）".into();
    }
    if let Err(e) = std::fs::create_dir_all(bin_dir) {
        return format!("创建 {} 失败: {e}", bin_dir.display());
    }

    let mut report = Vec::new();
    for tool in [BootstrapTool::Uv, BootstrapTool::Node, BootstrapTool::Npm] {
        let path = tool_path(bin_dir, tool);
        if path.exists() {
            report.push(format!("{}: 已存在 ({})", tool.exe_name(), path.display()));
            continue;
        }
        match install(bin_dir, tool).await {
            Ok(message) => report.push(message),
            Err(error) => report.push(format!("{}: 安装失败 ({error})", tool.exe_name())),
        }
    }
    report.join("\n")
}

async fn install(bin_dir: &Path, tool: BootstrapTool) -> Result<String, String> {
    match tool {
        BootstrapTool::Uv => install_uv(bin_dir).await,
        BootstrapTool::Node => install_node(bin_dir).await,
        BootstrapTool::Npm => install_npm(bin_dir).await,
    }
}

/// uv 官方 standalone installer，`--bin` 强制落 `home/bin`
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
async fn install_npm(bin_dir: &Path) -> Result<String, String> {
    const VERSION: &str = "10.9.2";
    const URL: &str = "https://registry.npmjs.org/npm/-/npm-10.9.2.tgz";
    let archive = bin_dir.join(format!("npm-{VERSION}.tgz"));
    let extract_dir = bin_dir.join(format!("npm-{VERSION}"));
    let npm_root = extract_dir.join("package");
    let npm_cmd = bin_dir.join("npm.cmd");
    let npx_cmd = bin_dir.join("npx.cmd");

    let npm_cli = npm_root.join("bin").join("npm-cli.js");
    let npx_cli = npm_root.join("bin").join("npx-cli.js");
    let npm_bootstrap = cli_bootstrap(&npm_cli);
    let npx_bootstrap = cli_bootstrap(&npx_cli);
    std::fs::write(&npm_cmd, npm_bootstrap).map_err(|e| format!("写入 npm.cmd 失败: {e}"))?;
    std::fs::write(&npx_cmd, npx_bootstrap).map_err(|e| format!("写入 npx.cmd 失败: {e}"))?;

    let command = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"Invoke-WebRequest -Uri '{URL}' -OutFile '{}'; tar -xzf '{}' -C '{}'\"",
        archive.display(),
        archive.display(),
        extract_dir.display(),
    );
    run_installer(&command).await?;
    if !npm_cmd.exists() || !npx_cmd.exists() {
        return Err("下载或解压后未找到 npm 入口".into());
    }
    if !npm_cli.exists() {
        return Err("下载或解压后未找到 npm-cli.js".into());
    }
    if !npx_cli.exists() {
        return Err("下载或解压后未找到 npx-cli.js".into());
    }
    let _ = std::fs::remove_file(&archive);
    Ok(format!(
        "npm/npx: 已安装到 {} / {}",
        npm_cmd.display(),
        npx_cmd.display()
    ))
}

/// 生成转发到 Node CLI 的 Windows batch 入口
fn cli_bootstrap(cli_script: &Path) -> String {
    format!(
        "@echo off\r\nset \"NODE_EXE=%~dp0node.exe\"\r\nset \"CLI_SCRIPT={}\"\r\nif not exist \"%NODE_EXE%\" exit /b 1\r\nif not exist \"%CLI_SCRIPT%\" exit /b 1\r\n\"%NODE_EXE%\" \"%CLI_SCRIPT%\" %*\r\n",
        cli_script.display()
    )
}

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
}
