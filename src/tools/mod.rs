//! RHermes 工具系统
//!
//! 工具注册表 + 元数据模型 + 37 个内置工具实现 + 并行调度器。

pub use bcp_tools::*;
pub use builtin::*;
pub use dispatcher::*;
pub use registry::*;

/// BCP 上下文折叠工具组（D23: compress / decompress / search_context / bcp_status）
mod bcp_tools;

/// WASM 插件系统
pub mod wasm_host_functions;
pub mod wasm_plugin;

mod builtin;
mod dispatcher;
pub mod liteparse;
pub mod office;
mod registry;
pub mod search;

// ---------------------------------------------------------------------------
// 工具下发策略（P1 动态筛选的单一事实来源）
// ---------------------------------------------------------------------------

/// 常驻工具：每轮请求都下发，不依赖关键词
pub const ALWAYS_ON_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "run_command",
    "get_current_time",
    "memory",
    "search_content",
    "glob",
    // D23 BCP 四工具：系统提示词与软 nudge 都会引导模型主动折叠，
    // 必须随请求下发定义，否则模型无法调用（软折叠路径形同虚设）。
    "compress",
    "decompress",
    "search_context",
    "bcp_status",
];

/// 可选工具分组：用户消息命中该组任一关键词时才下发组内工具
pub struct ToolGroup {
    /// 中文分组名（每轮提示与 `/tools` 展示用）
    pub label: &'static str,
    /// 触发关键词（中文按子串，英文按词边界匹配）
    pub keywords: &'static [&'static str],
    /// 组内工具名
    pub tools: &'static [&'static str],
}

/// 全部分组（顺序即 `/tools` 展示顺序）
pub const TOOL_GROUPS: &[ToolGroup] = &[
    ToolGroup {
        label: "技能",
        keywords: &["技能", "skill"],
        tools: &[
            "run_skill",
            "skill_list",
            "skill_search",
            "skill_create",
            "skill_patch",
            "skill_manage",
        ],
    },
    ToolGroup {
        label: "联网搜索",
        keywords: &["搜索", "查一下", "search", "百度"],
        tools: &["web_search"],
    },
    ToolGroup {
        label: "网页抓取",
        keywords: &["网页", "url", "fetch"],
        tools: &["web_fetch"],
    },
    ToolGroup {
        label: "Excel",
        // 「成表」覆盖做成表/整理成表/生成表等常见说法
        keywords: &["excel", "表格", "xlsx", "成表", "报表", "数据表"],
        tools: &["read_excel", "write_excel"],
    },
    ToolGroup {
        label: "Word",
        keywords: &["word", "docx", "文档", "报告"],
        tools: &["read_docx", "write_docx"],
    },
    ToolGroup {
        label: "PPT",
        keywords: &["ppt", "pptx", "幻灯片", "演示文稿"],
        tools: &["read_pptx"],
    },
    ToolGroup {
        label: "PDF",
        keywords: &["pdf", "扫描件"],
        // 扫描件没有文字层，必须同时下发解析/复杂度探测工具
        tools: &["read_pdf", "parse_document", "check_document_complexity"],
    },
    ToolGroup {
        label: "文档解析",
        keywords: &["解析", "parse", "截图"],
        tools: &[
            "parse_document",
            "screenshot_document",
            "check_document_complexity",
        ],
    },
    ToolGroup {
        label: "委派",
        keywords: &["委派", "delegate", "子任务"],
        tools: &["delegate_task"],
    },
    ToolGroup {
        label: "知识库",
        keywords: &["学习", "知识库", "kb_", "/learn"],
        tools: &[
            "kb_create",
            "kb_append",
            "kb_graph",
            "kb_learn",
            "kb_quiz",
            "kb_stats",
            "kb_list",
            "kb_reset",
        ],
    },
];

/// 关键词是否命中（`msg_lower` 需已转小写）
///
/// 中文按子串匹配；英文/数字关键词要求词边界，避免
/// `excel ⊂ excellent`、`word ⊂ password`、`url ⊂ curl`、`search ⊂ research`。
/// 带非字母数字边界的关键词（`kb_`、`/learn`）仍按子串匹配。
pub fn keyword_matches(msg_lower: &str, keyword: &str) -> bool {
    let word_bounded = keyword
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && keyword
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if !word_bounded {
        return msg_lower.contains(keyword);
    }
    msg_lower.match_indices(keyword).any(|(start, _)| {
        let before = msg_lower[..start].chars().next_back();
        let after = msg_lower[start + keyword.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric())
            && !after.is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

/// 本轮命中的工具分组
pub fn active_tool_groups(msg_lower: &str) -> Vec<&'static ToolGroup> {
    TOOL_GROUPS
        .iter()
        .filter(|group| {
            group
                .keywords
                .iter()
                .any(|kw| keyword_matches(msg_lower, kw))
        })
        .collect()
}

/// `/tools` 输出：常驻工具 + 各可选分组的关键词
pub fn tool_policy_text() -> String {
    let mut out = String::from("🧰 工具下发规则：常驻工具每轮都下发，其余按消息关键词启用\n");
    out.push_str(&format!(
        "常驻（{}）：{}\n",
        ALWAYS_ON_TOOLS.len(),
        ALWAYS_ON_TOOLS.join("、")
    ));
    for group in TOOL_GROUPS {
        out.push_str(&format!(
            "· {} ← 关键词 {}：{}\n",
            group.label,
            group.keywords.join(" / "),
            group.tools.join("、")
        ));
    }
    out.push_str("提示：消息未命中某组关键词时，该组工具本轮不下发。");
    out
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    /// 每个分组至少有一个典型中文说法和一个典型英文说法能命中
    #[test]
    fn test_each_group_has_cn_and_en_keyword() {
        for group in TOOL_GROUPS {
            let cn = group.keywords.iter().find(|k| !k.is_ascii());
            let en = group.keywords.iter().find(|k| k.is_ascii());
            assert!(cn.is_some(), "{} 缺少中文关键词", group.label);
            assert!(en.is_some(), "{} 缺少英文关键词", group.label);
            let cn = cn.unwrap();
            let en = en.unwrap();
            assert!(
                keyword_matches(&format!("请帮我{cn}一下"), cn),
                "{} 的中文关键词 {cn} 未命中",
                group.label
            );
            assert!(
                keyword_matches(&format!("please use {en} now"), en),
                "{} 的英文关键词 {en} 未命中",
                group.label
            );
        }
    }

    /// 常见说法要覆盖：做成表 → Excel、写个报告 → Word、读一下这个文件（常驻）
    #[test]
    fn test_common_phrases_hit_expected_groups() {
        let labels = |s: &str| -> Vec<&'static str> {
            active_tool_groups(&s.to_lowercase())
                .iter()
                .map(|g| g.label)
                .collect()
        };
        assert!(labels("帮我把这份数据整理成表").contains(&"Excel"));
        assert!(labels("写个报告明天交").contains(&"Word"));
        assert!(labels("做成表发我").contains(&"Excel"));
        assert!(ALWAYS_ON_TOOLS.contains(&"read_file"));
    }

    /// 4.3-D：含 pdf / 扫描件 时要能用到解析工具，而不是只有 read_pdf
    #[test]
    fn test_pdf_group_exposes_parse_document() {
        for msg in ["这个 pdf 帮我看看", "扫描件怎么提取文字"] {
            let groups = active_tool_groups(&msg.to_lowercase());
            let pdf = groups
                .iter()
                .find(|g| g.label == "PDF")
                .unwrap_or_else(|| panic!("{msg} 应命中 PDF 组"));
            assert!(pdf.tools.contains(&"read_pdf"), "{msg}");
            assert!(pdf.tools.contains(&"parse_document"), "{msg}");
        }
    }

    /// 英文子串不得误命中
    #[test]
    fn test_english_keywords_require_word_boundary() {
        let labels = |s: &str| -> Vec<&'static str> {
            active_tool_groups(&s.to_lowercase())
                .iter()
                .map(|g| g.label)
                .collect()
        };
        assert!(!labels("excellent work").contains(&"Excel"));
        assert!(!labels("my password is here").contains(&"Word"));
        assert!(!labels("use curl to download").contains(&"网页抓取"));
        assert!(!labels("do some research").contains(&"联网搜索"));
        // 词边界内仍应命中
        assert!(labels("open excel file").contains(&"Excel"));
        assert!(labels("write a word doc").contains(&"Word"));
    }

    /// 关键词表覆盖注册表里的每一个内置工具（无遗漏、无多余）
    #[test]
    fn test_policy_covers_all_builtin_tools() {
        let registry = builtin_registry(&crate::core::Config::default());
        let mut policy: Vec<&str> = ALWAYS_ON_TOOLS.to_vec();
        for group in TOOL_GROUPS {
            policy.extend(group.tools.iter().copied());
        }
        for tool in registry.all_names() {
            assert!(
                policy.contains(&tool.as_str()),
                "工具 {tool} 既非常驻也不在任何分组，模型永远拿不到"
            );
        }
        let known: Vec<String> = registry.all_names();
        for name in &policy {
            assert!(
                known.iter().any(|n| n == name),
                "策略里的 {name} 不在注册表中"
            );
        }
    }
}
