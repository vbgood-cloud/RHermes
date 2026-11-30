# D25: AI 自装工具目录与默认预装（home/bin + uv/Node.js）

日期：2026-11-29
状态：已实施

## 决策背景

AI 通过 `run_command` 安装工具时，过去可能写入系统 PATH、全局 npm/Python 目录或不可迁移位置，破坏 portable 部署（D22）并污染宿主机。需要把 AI 自装产物统一约束到当前部署的 `home/bin`，同时默认提供 Python 包管理器 uv 与 Node.js 运行时。

## 方案

### 目录约定

- `PathManager::tools_bin_dir()` 返回 `<data_root>/bin`，即可移动部署的 `home/bin`。
- `PathManager::ensure_dirs()` 自动创建该目录。
- 系统提示词明确告知模型：自装命令一律放到 `home/bin`，不得修改系统 PATH。

### 子进程 PATH

- `RunCommand::execute()` 构造子进程时，将 `home/bin` 插入该次进程的 `PATH` 首位。
- 不修改父进程、TUI 或系统环境；目录不存在时跳过注入。

### 启动预装

- 新增 `core/tool_bootstrap.rs`，当前预装清单为 `uv`、`node.exe`、`npm.cmd` 与 `npx.cmd`。
- 应用启动且 `agent.bootstrap_tools = true`（默认开启）时执行预检。
- 已存在目标可执行文件则跳过；安装失败只记录 tracing，不阻断应用启动。
- uv 使用官方 PowerShell standalone installer，通过 `UV_INSTALL_DIR` 强制落盘到 `home/bin`。
- Node.js 下载官方 Windows zip 绿色包，解压并复制 `node.exe` 到 `home/bin`。
- npm/npx 下载 npm 官方 tgz 包，解压到 `home/bin` 子目录，并生成转发到 `node.exe` + `npm-cli.js` / `npx-cli.js` 的 Windows batch 入口。
- 单个安装器超时 300 秒，临时压缩包安装成功后清理。

## 已知限制

- 预装清单目前是代码内置的 Windows-first 列表，尚未提供用户配置项来增删工具。
- 安装过程依赖外网下载；失败后下次启动会重试缺失项。

## 验证

- `cargo test --offline --lib core::tool_bootstrap -q`：3 passed。
- 全量回归与 release 构建见本轮收尾记录；配置模板、README、FEATURES 与 CHANGELOG 已同步。
