# RHermes Portable 打包脚本
# 用途：把 release 构建产物 + 运行时资产打成可移动部署的 zip
# 用法：pwsh -File scripts/package_portable.ps1 [-ExePath <exe>] [-OutDir <dir>] [-SkipZip]
#   -ExePath 默认 target/release/rhermes.exe；CI 用 --target 构建时显式传入
#
# 产物布局（zip 内）：
#   rhermes-portable/
#   ├── rhermes.exe            主程序（TUI/init/config/gateway/mcp/debug）
#   ├── .env.example           API Key 模板（用户复制为 .env 并填 Key）
#   ├── vendor/simple/         结巴分词 native 库 + 词典（记忆系统依赖）
#   │   ├── simple.dll
#   │   └── dict/…
#   └── README-PORTABLE.md     便携部署说明
#
# 说明：
# - 二进制与 config.toml/.env/home/ 平级放置，PathManager 按 exe 位置锚定，
#   整个目录拷到 U 盘/其他机器均可直接运行（详见 docs/decisions/D22）。

param(
    [string]$ExePath = "target/release/rhermes.exe",
    [string]$OutDir = "dist",
    [switch]$SkipZip
)

$ErrorActionPreference = "Stop"

# ---- 定位仓库根（脚本在 scripts/ 下）----
$RepoRoot = Split-Path -Parent $PSScriptRoot
$PackageDir = Join-Path (Join-Path $RepoRoot $OutDir) "rhermes-portable"

# ---- 检查产物存在 ----
$Exe = if ([System.IO.Path]::IsPathRooted($ExePath)) { $ExePath } else { Join-Path $RepoRoot $ExePath }
if (-not (Test-Path $Exe)) {
    Write-Error "未找到 $Exe —— 请先运行: cargo build --release"
}

$VendorDir = Join-Path $RepoRoot "vendor\simple"
if (-not (Test-Path $VendorDir)) {
    Write-Warning "vendor/simple 不存在（jieba 词典缺失，记忆分词功能将退化）。继续打包，但建议补齐。"
}

# ---- 组装目录 ----
if (Test-Path $PackageDir) { Remove-Item $PackageDir -Recurse -Force }
New-Item -ItemType Directory -Path $PackageDir -Force | Out-Null

Copy-Item $Exe $PackageDir
if (Test-Path $VendorDir) {
    Copy-Item $VendorDir (Join-Path $PackageDir "vendor\simple") -Recurse
}

# .env.example（仓库没有则现场生成模板；单引号 here-string 避免转义问题）
$EnvExample = Join-Path $PackageDir ".env.example"
@'
# RHermes 敏感配置 —— 复制本文件为 .env 并填入真实 Key
# .env 必须与 rhermes.exe 同目录（可移动部署约定）
DEEPSEEK_API_KEY=sk-xxxxxxxxxxxxxxxx
# 其他 Provider（可选）：
# ZHIPU_API_KEY=
# OPENAI_API_KEY=
# SILICONFLOW_API_KEY=
'@ | Set-Content -Path $EnvExample -Encoding utf8

# 便携说明（内嵌，避免依赖仓库文件；单引号 here-string 避免转义问题）
$Readme = Join-Path $PackageDir "README-PORTABLE.md"
@'
# RHermes Portable 部署说明

## 快速开始
1. 解压到任意目录（U 盘、桌面、Program Files 均可）
2. 复制 .env.example 为 .env，填入 DEEPSEEK_API_KEY
3. 命令行进入该目录，运行 rhermes init 生成 config.toml 与 home/
4. 双击或从任意路径运行 rhermes.exe 进入 TUI

## 可移动约定
- 所有数据（home/、config.toml、.env、rhermes.log、二维码图片）都落在 exe 旁，
  与启动时的工作目录无关——从快捷方式、双击、别的 CWD 启动都不会写散。
- 搬家：整个目录复制走即可（含 home/）。config.toml 内使用相对路径
  （home/... 形式）时无需任何修改。
- workspace（Agent 文件操作范围）默认为运行时 CWD；固定项目建议在
  config.toml 里写绝对路径。

## 常用命令
- rhermes           TUI 交互模式（--resume 恢复上次会话）
- rhermes init      初始化向导
- rhermes config init/check/save   配置管理
- rhermes gateway start/stop/status 守护进程模式
- rhermes mcp setup/list/remove/import  MCP Server 管理

详细文档见仓库 README.md 与 docs/decisions/。
'@ | Set-Content -Path $Readme -Encoding utf8

# ---- 打 zip ----
$Size = "{0:N1} MB" -f ((Get-ChildItem $PackageDir -Recurse | Measure-Object -Property Length -Sum).Sum / 1MB)
Write-Host "打包目录: $PackageDir ($Size)"

if (-not $SkipZip) {
    $ZipPath = Join-Path (Join-Path $RepoRoot $OutDir) "rhermes-portable.zip"
    if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }
    Compress-Archive -Path $PackageDir -DestinationPath $ZipPath
    Write-Host "已生成: $ZipPath"
}
