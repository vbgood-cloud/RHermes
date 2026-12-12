use std::fs;
/// RHermes 路径管理器
///
/// 核心职责：管理所有文件路径。
///
/// ## 可移动模式（Portable Mode）
/// 所有配置/记忆/技能/会话都保存在可执行文件旁的 `home/` 目录中。
/// 适用于：U盘、云同步文件夹、Docker volume、CI/CD 挂载点。
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// PathManager
// ---------------------------------------------------------------------------

/// 数据根目录覆盖环境变量（测试/集成隔离用）
///
/// 语义：设为非空路径时，`detect()` 用它作为 `data_root`，不再锚定 `exe_dir/home/`；
/// `exe_dir`（config.toml / .env / rhermes.log 位置）不受影响，仍锚定可执行文件。
/// 典型用法：`tests/kb_e2e.rs` 等集成测试把它指向独立临时目录，避免多个测试
/// 进程并发读写同一个 exe 旁的 `home/`（target/debug/deps/rhermes-xxx/home）。
const ENV_DATA_ROOT: &str = "RHERMES_DATA_ROOT";

/// 路径管理器 —— 所有文件系统操作的唯一路径来源
///
/// # 不变式
/// - `data_root` 在初始化后**永不改变**
/// - 所有子路径都是 `data_root` 的相对路径拼接
/// - `ensure_dirs()` 在首次使用时惰性创建目录
#[derive(Debug, Clone)]
pub struct PathManager {
    data_root: PathBuf,
    /// 可执行文件所在目录（config.toml 和 .env 放在这里）
    exe_dir: PathBuf,
}

impl PathManager {
    /// 检测 home/ 目录并初始化 PathManager
    ///
    /// ## 检测流程
    /// 1. 获取当前可执行文件的路径 (`std::env::current_exe()`)
    /// 2. 取其父目录作为 `exe_dir`
    /// 3. 数据根 = `RHERMES_DATA_ROOT` 环境变量（非空时）或 `exe_dir/home/`
    pub fn detect() -> Self {
        let exe_path = std::env::current_exe().expect("无法获取可执行文件路径");
        let exe_dir = exe_path
            .parent()
            .expect("无法获取可执行文件所在目录")
            .to_path_buf();
        let home_dir = Self::resolve_data_root(
            &exe_dir,
            std::env::var(ENV_DATA_ROOT).ok().as_deref(),
        );

        tracing::info!("可移动模式 · 数据目录: {}", home_dir.display());

        Self {
            data_root: home_dir,
            exe_dir,
        }
    }

    /// 纯函数：解析数据根目录（抽出为独立函数便于单元测试，测试不必改进程环境变量）
    ///
    /// - `env_override` 非空（trim 后）→ 原样用作数据根（测试隔离通道）
    /// - `None` 或空白 → 可移动模式默认 `exe_dir/home/`
    fn resolve_data_root(exe_dir: &Path, env_override: Option<&str>) -> PathBuf {
        match env_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(root) => PathBuf::from(root),
            None => exe_dir.join("home"),
        }
    }

    /// 使用指定的 exe_dir 创建 PathManager（用于测试或覆盖）
    /// `exe_dir` 是配置文件和 .env 的位置，`home/` 子目录是数据根目录
    #[allow(dead_code)]
    pub fn with_root(exe_dir: PathBuf) -> Self {
        let home_dir = exe_dir.join("home");
        Self {
            data_root: home_dir,
            exe_dir,
        }
    }

    /// 返回数据根目录
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// 返回可执行文件所在目录（config.toml / .env / rhermes.log 的位置）
    pub fn exe_dir(&self) -> &Path {
        &self.exe_dir
    }

    /// 把配置里的相对路径锚定到 `exe_dir`
    ///
    /// 可移动模式下 `config.toml` 里的 `home/gateway.pid`、`home/wechat_token.txt`
    /// 这类相对路径必须相对**可执行文件**解析，而不是进程 CWD——否则从快捷方式、
    /// 资源管理器双击、或 `cd /d` 之外的目录启动时，PID/日志/token 会写到别处。
    /// 绝对路径原样返回；空串原样返回（调用方负责判空）。
    pub fn resolve_runtime_path(&self, path: &str) -> PathBuf {
        if path.is_empty() {
            return PathBuf::new();
        }
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.exe_dir.join(p)
        }
    }

    // ---- 子路径访问器 ----

    /// 主配置文件路径（与可执行文件同目录）
    #[allow(dead_code)]
    pub fn config_path(&self) -> PathBuf {
        self.exe_dir.join("config.toml")
    }

    /// 长期记忆数据库路径（SQLite + FTS5）
    #[allow(dead_code)]
    pub fn memory_db_path(&self) -> PathBuf {
        self.data_root.join("memory.db")
    }

    /// 技能目录
    pub fn skills_dir(&self) -> PathBuf {
        self.data_root.join("skills")
    }

    /// 会话归档目录
    pub fn sessions_dir(&self) -> PathBuf {
        self.data_root.join("sessions")
    }

    /// 运行日志目录
    pub fn logs_dir(&self) -> PathBuf {
        self.data_root.join("logs")
    }

    /// 临时缓存目录（可安全删除）
    pub fn cache_dir(&self) -> PathBuf {
        self.data_root.join("cache")
    }

    /// 用户工作目录
    pub fn workspace_dir(&self) -> PathBuf {
        self.data_root.join("workspace")
    }

    /// AI 自装工具目录（`home/bin`）；自动加入子进程 PATH 前缀
    pub fn tools_bin_dir(&self) -> PathBuf {
        self.data_root.join("bin")
    }

    /// TUI 主题目录（`home/themes`）；用户自编主题放这里
    pub fn themes_dir(&self) -> PathBuf {
        self.data_root.join("themes")
    }

    // ---- 目录创建 ----

    /// 确保所有标准子目录存在
    /// 在首次使用时调用，惰性创建
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        let dirs = [
            self.data_root().to_path_buf(),
            self.tools_bin_dir(),
            self.skills_dir(),
            self.sessions_dir(),
            self.logs_dir(),
            self.cache_dir(),
            self.workspace_dir(),
            self.themes_dir(),
        ];
        for dir in &dirs {
            fs::create_dir_all(dir)?;
        }
        tracing::debug!("所有标准目录已就绪");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup_temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("创建临时目录失败")
    }

    #[test]
    fn test_portable_mode_detection() {
        let tmp = setup_temp_dir();
        let exe_dir = tmp.path().join("bin");
        fs::create_dir_all(&exe_dir).unwrap();
        let home_dir = exe_dir.join("home");
        fs::create_dir_all(&home_dir).unwrap();

        let pm = PathManager::with_root(exe_dir.clone());
        assert_eq!(pm.data_root(), home_dir);
    }

    #[test]
    fn test_data_root_env_override_takes_precedence() {
        // RHERMES_DATA_ROOT 非空时优先生效，不再拼 exe_dir/home
        let root = PathManager::resolve_data_root(
            Path::new("E:/app/bin"),
            Some("D:/isolated/home"),
        );
        assert_eq!(root, PathBuf::from("D:/isolated/home"));
    }

    #[test]
    fn test_data_root_env_blank_falls_back_to_portable() {
        // 环境变量为空白串（视为未设置）→ 回落可移动模式 exe_dir/home
        let blank = PathManager::resolve_data_root(Path::new("E:/app/bin"), Some("   "));
        assert_eq!(blank, PathBuf::from("E:/app/bin/home"));

        // 环境变量未设置（None）→ 同样回落
        let unset = PathManager::resolve_data_root(Path::new("E:/app/bin"), None);
        assert_eq!(unset, PathBuf::from("E:/app/bin/home"));
    }

    #[test]
    fn test_sub_paths() {
        let tmp = setup_temp_dir();
        let root = tmp.path().join("rhermes_data");
        fs::create_dir_all(&root).unwrap();

        let pm = PathManager::with_root(root.clone());

        assert_eq!(pm.config_path(), root.join("config.toml"));
        assert_eq!(pm.memory_db_path(), root.join("home").join("memory.db"));
        assert_eq!(pm.skills_dir(), root.join("home").join("skills"));
        assert_eq!(pm.sessions_dir(), root.join("home").join("sessions"));
        assert_eq!(pm.logs_dir(), root.join("home").join("logs"));
        assert_eq!(pm.cache_dir(), root.join("home").join("cache"));
        assert_eq!(pm.tools_bin_dir(), root.join("home").join("bin"));
    }

    #[test]
    fn test_ensure_dirs() {
        let tmp = setup_temp_dir();
        let root = tmp.path().join("rhermes_data");
        fs::create_dir_all(&root).unwrap();

        let pm = PathManager::with_root(root.clone());
        pm.ensure_dirs().unwrap();

        assert!(pm.skills_dir().exists());
        assert!(pm.sessions_dir().exists());
        assert!(pm.logs_dir().exists());
        assert!(pm.cache_dir().exists());
    }

    #[test]
    fn test_resolve_runtime_path() {
        let tmp = setup_temp_dir();
        let root = tmp.path().join("portable");
        fs::create_dir_all(&root).unwrap();

        let pm = PathManager::with_root(root.clone());

        // 相对路径 → 锚定到 exe_dir
        assert_eq!(
            pm.resolve_runtime_path("home/gateway.pid"),
            root.join("home").join("gateway.pid")
        );
        assert_eq!(pm.resolve_runtime_path("plugins"), root.join("plugins"));

        // 绝对路径 → 原样返回（Windows 与 Unix 各自的形态）
        // 注：`D:\...` 仅在 Windows 下为绝对路径；Unix 下会被当作相对名锚定到
        //     exe_dir，故该断言加平台门控（否则 Linux/macOS CI 必失败）。
        #[cfg(windows)]
        {
            let abs_win = r"D:\deploy\rhermes\home\gateway.pid";
            assert_eq!(pm.resolve_runtime_path(abs_win).to_str().unwrap(), abs_win);
        }
        let abs_unix = "/opt/rhermes/home/gateway.pid";
        assert!(pm.resolve_runtime_path(abs_unix).is_absolute());

        // 空串 → 空 PathBuf（调用方负责判空）
        assert_eq!(pm.resolve_runtime_path(""), PathBuf::new());
    }

    #[test]
    fn test_exe_dir_accessor() {
        let tmp = setup_temp_dir();
        let root = tmp.path().join("portable2");
        fs::create_dir_all(&root).unwrap();

        let pm = PathManager::with_root(root.clone());
        assert_eq!(pm.exe_dir(), root.as_path());

        // 日志/二维码等运行时产物应落到 exe_dir，而不是 CWD
        let log = pm.exe_dir().join("rhermes.log");
        assert!(log.starts_with(&root));
    }

    #[test]
    fn test_themes_dir_under_data_root() {
        let tmp = setup_temp_dir();
        let root = tmp.path().join("portable3");
        fs::create_dir_all(&root).unwrap();
        let pm = PathManager::with_root(root);

        assert_eq!(pm.themes_dir(), pm.data_root().join("themes"));
        assert!(pm.themes_dir().ends_with("themes"));
    }
}
