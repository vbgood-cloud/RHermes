//! LiteParse 文档解析工具
//!
//! 封装 LiteParse Rust crate，提供 3 个内置工具：
//! - `parse_document`: 解析文档提取文本/Markdown/JSON
//! - `screenshot_document`: 生成文档页面截图
//! - `check_document_complexity`: 判断文档是否需要 OCR
//!
//! 支持格式：PDF / DOCX / XLSX / PPTX / 图片（PNG/JPEG）

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;

use async_trait::async_trait;
use serde_json::Value;

use crate::core::LiteParseSettings;
use crate::tools::{ParamDef, ParamType, Tool, ToolError, get_optional_string, get_string_arg};

// ---------------------------------------------------------------------------
// 全局 LiteParse 实例（lazy init）
// ---------------------------------------------------------------------------

static GLOBAL_LITEPARSE: OnceLock<Arc<liteparse::LiteParse>> = OnceLock::new();

/// 初始化全局 LiteParse 实例（在 main.rs 启动时调用）
pub fn init_liteparse(settings: &LiteParseSettings) {
    if !settings.enabled {
        tracing::info!("[liteparse] 文档解析工具未启用");
        return;
    }

    let config = liteparse::LiteParseConfig {
        ocr_enabled: settings.ocr_enabled,
        ocr_language: settings.ocr_language.clone(),
        output_format: liteparse::OutputFormat::Markdown,
        dpi: settings.dpi,
        max_pages: settings.max_pages,
        quiet: true,
        tessdata_path: settings.tessdata_path.clone(),
        ocr_server_url: settings.ocr_server_url.clone(),
        ..Default::default()
    };

    let parser = liteparse::LiteParse::new(config);
    let _ = GLOBAL_LITEPARSE.set(Arc::new(parser));
    tracing::info!("[liteparse] 文档解析引擎已就绪");
}

fn get_liteparse() -> Result<Arc<liteparse::LiteParse>, ToolError> {
    GLOBAL_LITEPARSE.get().cloned().ok_or_else(|| {
        ToolError::ExecutionFailed(
            "LiteParse 未初始化。请检查配置 [liteparse] enabled = true，并确保 pdfium 动态库可用。"
                .into(),
        )
    })
}

/// 解析文档为纯文本（供 /learn 大文件管线直接调用，绕过 Tool 层）
/// 返回 markdown 文本；失败返回错误信息
pub async fn parse_document_text(file_path: &str) -> Result<String, String> {
    let parser = get_liteparse().map_err(|e| e.to_string())?;
    let result = parser
        .parse(file_path)
        .await
        .map_err(|e| format!("文档解析失败: {e}"))?;
    Ok(result.text)
}

// ---------------------------------------------------------------------------
// 路径安全检查
// ---------------------------------------------------------------------------

fn check_file_path(path: &str) -> Result<String, ToolError> {
    if !Path::new(path).exists() {
        return Err(ToolError::ExecutionFailed(format!(
            "文档文件不存在: {path}"
        )));
    }

    // 统一走 builtin::resolve_within_roots（lexical normalize + 祖先 canonicalize）
    // 传 false 保持原语义：只允许工作目录，不放行 data_root(home/)
    let resolved = crate::tools::builtin::resolve_within_roots(path, false)
        .map_err(ToolError::ExecutionFailed)?
        .to_string_lossy()
        .to_string();

    // 复用 builtin 的受保护名单，避免两份名单漂移
    if crate::tools::builtin::is_protected_path(&resolved) {
        return Err(ToolError::ExecutionFailed(format!(
            "⛔ 路径 '{path}' 是受保护文件"
        )));
    }

    Ok(resolved)
}

// ---------------------------------------------------------------------------
// 工具1: ParseDocument
// ---------------------------------------------------------------------------

pub struct ParseDocument;

#[async_trait]
impl Tool for ParseDocument {
    fn name(&self) -> String {
        "parse_document".into()
    }
    fn description(&self) -> String {
        "Parse a document (PDF, DOCX, XLSX, PPTX, image) with layout awareness and extract text as markdown, plain text, or structured JSON. OCR for scanned documents requires [liteparse] ocr_enabled=true plus an OCR server (this build has no bundled Tesseract); for plain-text PDFs prefer read_pdf.".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required(
                "file_path",
                ParamType::String,
                "文档文件路径（PDF/DOCX/XLSX/PPTX/PNG/JPEG）",
            ),
            ParamDef::optional(
                "format",
                ParamType::String,
                "输出格式: markdown / text / json（默认 markdown）",
            ),
            ParamDef::optional(
                "ocr_language",
                ParamType::String,
                "OCR 语言（如 eng / chi_sim / chi_sim+eng）",
            ),
            ParamDef::optional(
                "page_range",
                ParamType::String,
                "页码范围，如 '1-5,10,15-20'",
            ),
            ParamDef::optional("max_pages", ParamType::Integer, "最大页数"),
            ParamDef::optional("no_ocr", ParamType::Boolean, "跳过 OCR"),
            ParamDef::optional("password", ParamType::String, "加密文档密码"),
        ]
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let file_path = get_string_arg(&args, "file_path")?;
        let file_path = check_file_path(&file_path)?;

        let parser = get_liteparse()?;

        let format = get_optional_string(&args, "format").unwrap_or_else(|| "markdown".into());
        let ocr_language = get_optional_string(&args, "ocr_language");
        let page_range = get_optional_string(&args, "page_range");
        let max_pages = args
            .get("max_pages")
            .and_then(|v| v.as_i64())
            .map(|v| v as usize);
        let no_ocr = args
            .get("no_ocr")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let password = get_optional_string(&args, "password");

        // 如果参数与全局配置不同，创建临时实例
        let use_temp =
            ocr_language.is_some() || max_pages.is_some() || no_ocr || page_range.is_some();
        let result = if use_temp {
            let overrides = TempConfigOverrides {
                ocr_language: ocr_language.as_deref(),
                max_pages,
                no_ocr,
                page_range: page_range.as_deref(),
                password: password.as_deref(),
                format: &format,
            };
            let temp_parser =
                liteparse::LiteParse::new(build_temp_config(parser.config(), &overrides));
            temp_parser.parse(&file_path).await
        } else {
            parser.parse(&file_path).await
        };

        match result {
            Ok(parse_result) => {
                let content = parse_result.text;
                Ok(format!(
                    "📄 文档解析完成 ({}, {} 页)\n{}",
                    file_path,
                    parse_result.pages.len(),
                    content
                ))
            }
            Err(e) => Err(ToolError::ExecutionFailed(format!("解析失败: {e}"))),
        }
    }
}

/// parse_document 临时实例的覆盖项（未指定的一律沿用全局配置）
struct TempConfigOverrides<'a> {
    ocr_language: Option<&'a str>,
    max_pages: Option<usize>,
    no_ocr: bool,
    page_range: Option<&'a str>,
    password: Option<&'a str>,
    format: &'a str,
}

/// 基于全局配置构造临时配置
///
/// 必须从全局配置克隆：`Default::default()` 会丢掉 `ocr_server_url` /
/// `tessdata_path` 等，而本构建未启用 tesseract，一旦 OCR 被打开，
/// 这些字段缺失会让 liteparse 直接报「OCR enabled but no --ocr-server-url」。
fn build_temp_config(
    base: &liteparse::LiteParseConfig,
    overrides: &TempConfigOverrides<'_>,
) -> liteparse::LiteParseConfig {
    let mut cfg = base.clone();
    cfg.quiet = true;
    if let Some(lang) = overrides.ocr_language {
        cfg.ocr_language = lang.to_string();
    }
    if let Some(max_pages) = overrides.max_pages {
        cfg.max_pages = max_pages;
    }
    // 只在显式 no_ocr 时关闭；未传 no_ocr 不等于「开启 OCR」
    if overrides.no_ocr {
        cfg.ocr_enabled = false;
    }
    if let Some(page_range) = overrides.page_range {
        cfg.target_pages = Some(page_range.to_string());
    }
    if let Some(password) = overrides.password {
        cfg.password = Some(password.to_string());
    }
    match overrides.format {
        "text" => cfg.output_format = liteparse::OutputFormat::Text,
        "json" => cfg.output_format = liteparse::OutputFormat::Json,
        _ => {}
    }
    cfg
}

// ---------------------------------------------------------------------------
// 工具2: ScreenshotDocument
// ---------------------------------------------------------------------------

pub struct ScreenshotDocument;

/// 截图输出目录
///
/// - 显式 `output_dir`：沿用工作目录边界校验（只允许工作目录内）
/// - 未传：数据目录下的 `home/screenshots/`（应用自有数据，不受工作目录约束）
fn screenshot_output_dir(output_dir: Option<&str>) -> Result<PathBuf, ToolError> {
    match output_dir {
        Some(dir) => crate::tools::builtin::resolve_within_roots(dir, false)
            .map_err(ToolError::ExecutionFailed),
        None => Ok(crate::core::PathManager::detect()
            .data_root()
            .join("screenshots")),
    }
}

/// 解析页码参数：支持 `1,3,5` 与 `1-3,5`
///
/// 旧实现只按逗号切分并把解析失败的值静默丢弃，`1-3` 会变成空列表，
/// 最终渲染 0 页却不报错。
fn parse_page_numbers(input: &str) -> Result<Vec<u32>, ToolError> {
    let mut pages = Vec::new();
    for part in input.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let invalid =
            || ToolError::InvalidParam(format!("无效的页码: '{part}'（示例: 1,3,5 或 1-3,5）"));
        if let Some((start, end)) = part.split_once('-') {
            let start: u32 = start.trim().parse().map_err(|_| invalid())?;
            let end: u32 = end.trim().parse().map_err(|_| invalid())?;
            if start == 0 || end < start {
                return Err(invalid());
            }
            pages.extend(start..=end);
        } else {
            let page: u32 = part.parse().map_err(|_| invalid())?;
            if page == 0 {
                return Err(invalid());
            }
            pages.push(page);
        }
    }
    if pages.is_empty() {
        return Err(ToolError::InvalidParam(
            "pages 不能为空（示例: 1,3,5 或 1-3,5）".into(),
        ));
    }
    Ok(pages)
}

/// 截图文件名：`原文件名_p页码.png`
fn screenshot_file_name(source: &Path, page_num: u32) -> String {
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document");
    format!("{stem}_p{page_num}.png")
}

/// 保存单页 PNG（空数据视为失败，避免留下 0 字节文件）
///
/// 与 write_file / Office 写入同一口径：拒绝受保护文件与目录目标，经 tmp + rename 原子替换——
/// 目标位置被预置为硬链接或符号链接时只替换目录项，不改链接指向的文件
async fn save_screenshot_png(
    dir: &Path,
    source: &Path,
    page_num: u32,
    bytes: &[u8],
) -> Result<PathBuf, ToolError> {
    if bytes.is_empty() {
        return Err(ToolError::ExecutionFailed(format!(
            "第{page_num}页截图数据为空"
        )));
    }
    let path = dir.join(screenshot_file_name(source, page_num));
    let path_str = path.to_string_lossy().to_string();
    crate::tools::builtin::check_protected_write_target(&path_str, &path_str)
        .map_err(ToolError::ExecutionFailed)?;
    crate::tools::builtin::reject_directory_target(&path_str, &path_str)
        .map_err(ToolError::ExecutionFailed)?;
    crate::tools::builtin::atomic_write_with_tmp(&path_str, ".screenshot.tmp", bytes).await?;
    Ok(path)
}

#[async_trait]
impl Tool for ScreenshotDocument {
    fn name(&self) -> String {
        "screenshot_document".into()
    }
    fn description(&self) -> String {
        "Generate page screenshots of a document (PDF/DOCX/PPTX) and save each page as a PNG file. Returns the saved file paths.".into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("file_path", ParamType::String, "文档文件路径"),
            ParamDef::optional("pages", ParamType::String, "页码，如 '1,3,5'（默认全部）"),
            ParamDef::optional("dpi", ParamType::Integer, "渲染 DPI（默认 150）"),
            ParamDef::optional(
                "output_dir",
                ParamType::String,
                "截图保存目录（默认 home/screenshots/；必须在工作目录内）",
            ),
        ]
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let file_path = get_string_arg(&args, "file_path")?;
        let file_path = check_file_path(&file_path)?;

        let parser = get_liteparse()?;

        let page_numbers = match get_optional_string(&args, "pages") {
            Some(pages) => Some(parse_page_numbers(&pages)?),
            None => None,
        };

        // dpi 未传时沿用全局配置；传了就克隆一份临时实例
        let dpi = match args.get("dpi").and_then(|v| v.as_i64()) {
            Some(v) if v <= 0 => {
                return Err(ToolError::InvalidParam("dpi 必须大于 0".into()));
            }
            Some(v) => Some(v as f32),
            None => None,
        };
        let temp_parser = dpi.map(|dpi| {
            let mut config = parser.config().clone();
            config.dpi = dpi;
            config.quiet = true;
            liteparse::LiteParse::new(config)
        });
        let parser: &liteparse::LiteParse = temp_parser.as_ref().unwrap_or(&parser);

        // 先确定输出目录：显式目录必须在工作目录内，默认落数据目录
        let output_dir = get_optional_string(&args, "output_dir");
        let out_dir = screenshot_output_dir(output_dir.as_deref())?;
        std::fs::create_dir_all(&out_dir).map_err(|e| {
            ToolError::ExecutionFailed(format!("创建截图目录失败 {}: {e}", out_dir.display()))
        })?;

        let result = parser.screenshot(&file_path, page_numbers).await;

        match result {
            Ok(screenshots) if screenshots.is_empty() => Err(ToolError::ExecutionFailed(
                "未生成任何截图（请检查 pages 参数是否超出文档页数）".into(),
            )),
            Ok(screenshots) => {
                let source = Path::new(&file_path);
                let mut lines = Vec::new();
                for shot in &screenshots {
                    let path =
                        save_screenshot_png(&out_dir, source, shot.page_num, &shot.image_bytes)
                            .await?;
                    lines.push(format!(
                        "  第{}页: {} ({}x{}, {} 字节)",
                        shot.page_num,
                        path.display(),
                        shot.width,
                        shot.height,
                        shot.image_bytes.len()
                    ));
                }
                Ok(format!(
                    "📸 截图完成: {} 页（保存至 {}）\n{}",
                    screenshots.len(),
                    out_dir.display(),
                    lines.join("\n")
                ))
            }
            Err(e) => Err(ToolError::ExecutionFailed(format!("截图失败: {e}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// 工具3: CheckDocumentComplexity
// ---------------------------------------------------------------------------

pub struct CheckDocumentComplexity;

#[async_trait]
impl Tool for CheckDocumentComplexity {
    fn name(&self) -> String {
        "check_document_complexity".into()
    }
    fn description(&self) -> String {
        "Analyze document complexity to determine if OCR is needed. Returns per-page stats.".into()
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![ParamDef::required(
            "file_path",
            ParamType::String,
            "文档文件路径",
        )]
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let file_path = get_string_arg(&args, "file_path")?;
        let file_path = check_file_path(&file_path)?;

        let parser = get_liteparse()?;

        let input = liteparse::types::PdfInput::Path(file_path.clone());
        let result = parser.is_complex(input).await;

        match result {
            Ok(stats) => {
                let mut lines = vec![format!("📊 文档复杂度分析: {}", file_path)];
                for stat in &stats {
                    lines.push(format!(
                        "  第{}页: text_items={}, needs_ocr={}, layout={}",
                        stat.page_number,
                        stat.text_length,
                        stat.text_coverage,
                        stat.has_substantial_images,
                    ));
                }
                Ok(lines.join("\n"))
            }
            Err(e) => Err(ToolError::ExecutionFailed(format!("复杂度分析失败: {e}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 4.3-A：临时配置必须继承全局 OCR 配置（含远程 OCR 地址）
    #[test]
    fn test_temp_config_keeps_global_ocr_settings() {
        let base = liteparse::LiteParseConfig {
            ocr_enabled: true,
            ocr_server_url: Some("http://ocr.local".into()),
            tessdata_path: Some("/tessdata".into()),
            dpi: 200.0,
            ..Default::default()
        };
        let cfg = build_temp_config(
            &base,
            &TempConfigOverrides {
                ocr_language: Some("chi_sim"),
                max_pages: Some(10),
                no_ocr: false,
                page_range: Some("1-3"),
                password: None,
                format: "markdown",
            },
        );
        assert!(cfg.ocr_enabled);
        assert_eq!(cfg.ocr_server_url.as_deref(), Some("http://ocr.local"));
        assert_eq!(cfg.tessdata_path.as_deref(), Some("/tessdata"));
        assert_eq!(cfg.dpi, 200.0);
        assert_eq!(cfg.max_pages, 10);
        assert_eq!(cfg.target_pages.as_deref(), Some("1-3"));
        assert_eq!(cfg.ocr_language, "chi_sim");
    }

    /// 4.3-A：未传 no_ocr 不得擅自开启 OCR；no_ocr=true 必须关闭
    #[test]
    fn test_temp_config_does_not_enable_ocr_implicitly() {
        let cfg = build_temp_config(
            &liteparse::LiteParseConfig::default(),
            &TempConfigOverrides {
                ocr_language: None,
                max_pages: None,
                no_ocr: false,
                page_range: None,
                password: None,
                format: "text",
            },
        );
        assert!(!cfg.ocr_enabled, "不传 no_ocr 不应擅自开启 OCR");
        assert_eq!(cfg.output_format, liteparse::OutputFormat::Text);

        let disabled = build_temp_config(
            &liteparse::LiteParseConfig {
                ocr_enabled: true,
                ..Default::default()
            },
            &TempConfigOverrides {
                ocr_language: None,
                max_pages: None,
                no_ocr: true,
                page_range: None,
                password: None,
                format: "markdown",
            },
        );
        assert!(!disabled.ocr_enabled, "no_ocr=true 必须关闭 OCR");
    }

    /// 4.3-A：带 max_pages 走临时实例时，不应因为缺 OCR 引擎而失败
    #[tokio::test]
    async fn test_parse_document_with_max_pages_does_not_require_ocr() {
        init_liteparse(&crate::core::LiteParseSettings::default());
        let ws = tempfile::tempdir().expect("创建临时目录失败");
        let src = ws.path().join("doc.png");
        std::fs::write(&src, PNG_1X1).expect("写测试文件失败");
        let scope = Arc::new(crate::core::SessionScope {
            workspace: ws
                .path()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
        });

        let result = crate::core::with_session_scope(scope, async move {
            ParseDocument
                .execute(serde_json::json!({
                    "file_path": src.to_string_lossy(),
                    "max_pages": 1,
                }))
                .await
        })
        .await;
        assert!(
            result.is_ok(),
            "带 max_pages 的解析不应要求 OCR: {result:?}"
        );
    }

    /// 4.2：文件名 = 原文件名_p页码.png（无 stem 时回落 document）
    #[test]
    fn test_screenshot_file_name_uses_stem_and_page() {
        assert_eq!(
            screenshot_file_name(Path::new("/tmp/report.pdf"), 3),
            "report_p3.png"
        );
        assert_eq!(screenshot_file_name(Path::new("a.b.docx"), 1), "a.b_p1.png");
        assert_eq!(screenshot_file_name(Path::new("/"), 2), "document_p2.png");
    }

    /// 4.2：不传 output_dir → 数据目录下 home/screenshots/
    #[test]
    fn test_default_output_dir_is_data_screenshots() {
        let dir = screenshot_output_dir(None).expect("默认目录应可解析");
        assert_eq!(
            dir.file_name().and_then(|n| n.to_str()),
            Some("screenshots")
        );
        assert!(dir.starts_with(crate::core::PathManager::detect().data_root()));
    }

    /// 4.2：显式 output_dir 必须在工作目录内
    #[tokio::test]
    async fn test_output_dir_must_stay_in_workspace() {
        let ws = tempfile::tempdir().expect("创建临时目录失败");
        let scope = Arc::new(crate::core::SessionScope {
            workspace: ws
                .path()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
        });

        let inside = crate::core::with_session_scope(scope.clone(), async {
            screenshot_output_dir(Some("shots"))
        })
        .await
        .expect("工作目录内应通过");
        let inside_str = inside
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let ws_str = ws
            .path()
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        assert!(
            inside_str.starts_with(&ws_str),
            "应在工作目录内: {inside_str}"
        );
        assert!(inside_str.ends_with("/shots"), "{inside_str}");

        let outside = crate::core::with_session_scope(scope, async {
            screenshot_output_dir(Some("../outside"))
        })
        .await
        .expect_err("越界目录应被拒绝");
        assert!(
            outside.to_string().contains("超出允许的工作目录范围"),
            "{outside}"
        );
    }

    /// 4.2：PNG 字节真正落盘且非空；空数据明确报错
    #[tokio::test]
    async fn test_save_screenshot_png_writes_file() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let png = [0x89u8, b'P', b'N', b'G'];
        let out = save_screenshot_png(dir.path(), Path::new("report.pdf"), 2, &png)
            .await
            .expect("保存应成功");
        assert_eq!(
            out.file_name().and_then(|n| n.to_str()),
            Some("report_p2.png")
        );
        let on_disk = std::fs::read(&out).expect("文件应存在");
        assert_eq!(on_disk, png, "落盘内容应与截图字节一致");

        let err = save_screenshot_png(dir.path(), Path::new("report.pdf"), 3, &[])
            .await
            .expect_err("空数据应报错");
        assert!(err.to_string().contains("截图数据为空"), "{err}");
    }

    /// 4.3-F：页码支持范围，非法输入明确报错
    #[test]
    fn test_parse_page_numbers_supports_ranges() {
        assert_eq!(parse_page_numbers("1-3,5").unwrap(), vec![1, 2, 3, 5]);
        assert_eq!(parse_page_numbers(" 2 ").unwrap(), vec![2]);
    }

    #[test]
    fn test_parse_page_numbers_rejects_invalid() {
        for bad in ["", "a", "0", "3-1", "1-", "1,,x"] {
            assert!(parse_page_numbers(bad).is_err(), "'{bad}' 应报错");
        }
    }

    /// 1x1 PNG（图片输入不需要 pdfium，可用于端到端验证「截图真正落盘」）
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    /// 4.2：端到端——截图写到 output_dir，文件存在、非空、路径出现在返回文本里
    #[tokio::test]
    async fn test_screenshot_document_saves_png_files() {
        init_liteparse(&crate::core::LiteParseSettings::default());
        let ws = tempfile::tempdir().expect("创建临时目录失败");
        let src = ws.path().join("doc.png");
        std::fs::write(&src, PNG_1X1).expect("写测试文件失败");
        let scope = Arc::new(crate::core::SessionScope {
            workspace: ws
                .path()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
        });

        let out = crate::core::with_session_scope(scope, async move {
            ScreenshotDocument
                .execute(serde_json::json!({
                    "file_path": src.to_string_lossy(),
                    "output_dir": "shots",
                    "pages": "1",
                }))
                .await
        })
        .await
        .expect("截图应成功");

        let saved = ws.path().join("shots").join("doc_p1.png");
        assert!(saved.exists(), "应有落盘文件: {out}");
        assert!(!std::fs::read(&saved).unwrap().is_empty(), "文件不应为空");
        assert!(
            out.contains(&saved.display().to_string()),
            "返回文本应列出完整路径: {out}"
        );
    }

    /// 截图目标位置被预置为指向 `.env` 的硬链接：tmp + rename 只替换目录项，`.env` 内容不变
    #[tokio::test]
    async fn test_screenshot_document_hardlink_target_does_not_overwrite_protected_file() {
        init_liteparse(&crate::core::LiteParseSettings::default());
        let ws = tempfile::tempdir().expect("创建临时目录失败");
        let src = ws.path().join("report.png");
        std::fs::write(&src, PNG_1X1).expect("写测试文件失败");
        let env = ws.path().join(".env");
        std::fs::write(&env, "KEEP=1").unwrap();
        let target = ws.path().join("report_p1.png");
        if std::fs::hard_link(&env, &target).is_err() {
            eprintln!("跳过：当前环境无法创建硬链接");
            return;
        }
        let scope = Arc::new(crate::core::SessionScope {
            workspace: ws
                .path()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
        });

        crate::core::with_session_scope(scope, async move {
            ScreenshotDocument
                .execute(serde_json::json!({
                    "file_path": src.to_string_lossy(),
                    "output_dir": ".",
                    "pages": "1",
                }))
                .await
        })
        .await
        .expect("截图应成功");
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            "KEEP=1",
            "受保护文件不应被经硬链接目标的写入改动"
        );
        assert!(
            std::fs::read(&target)
                .unwrap()
                .starts_with(&[0x89, b'P', b'N', b'G']),
            "目标应被替换为新生成的 PNG"
        );
    }

    /// 截图目标位置被预置为符号链接：指向 `.env` 直接拒绝；悬空指向工作目录外只替换链接本身
    #[cfg(unix)]
    #[tokio::test]
    async fn test_screenshot_document_symlink_target_not_followed() {
        init_liteparse(&crate::core::LiteParseSettings::default());
        let ws = tempfile::tempdir().expect("创建临时目录失败");
        let src = ws.path().join("report.png");
        std::fs::write(&src, PNG_1X1).expect("写测试文件失败");
        let env = ws.path().join(".env");
        std::fs::write(&env, "KEEP=1").unwrap();
        let link = ws.path().join("report_p1.png");
        if std::os::unix::fs::symlink(&env, &link).is_err() {
            eprintln!("跳过：当前环境无法创建符号链接");
            return;
        }
        let scope = Arc::new(crate::core::SessionScope {
            workspace: ws
                .path()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            context: Arc::new(std::sync::Mutex::new(crate::core::Context::new("test"))),
            origin: "tui".to_string(),
            approver: None,
            approval_gate_active: false,
            memory_scope: crate::agent::TUI_SCOPE.to_string(),
            incognito: false,
        });

        let err = crate::core::with_session_scope(scope.clone(), async {
            ScreenshotDocument
                .execute(serde_json::json!({
                    "file_path": src.to_string_lossy(),
                    "output_dir": ".",
                    "pages": "1",
                }))
                .await
        })
        .await
        .expect_err("目标经符号链接指向受保护文件时必须拒绝");
        assert!(
            err.to_string().contains("受保护文件"),
            "错误信息应说明受保护，实际: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            "KEEP=1",
            "受保护文件内容不应被改动"
        );

        // 换成悬空符号链接指向工作目录外：写入只替换链接本身，不在外部建出文件
        std::fs::remove_file(&link).unwrap();
        let outside_dir = tempfile::tempdir().expect("创建临时目录失败");
        let outside = outside_dir.path().join("pwn.png");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        crate::core::with_session_scope(scope, async move {
            ScreenshotDocument
                .execute(serde_json::json!({
                    "file_path": src.to_string_lossy(),
                    "output_dir": ".",
                    "pages": "1",
                }))
                .await
        })
        .await
        .expect("截图应成功");
        assert!(!outside.exists(), "不应经悬空链接在工作目录外建出文件");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_file(),
            "悬空链接应被替换成普通文件"
        );
    }
}
