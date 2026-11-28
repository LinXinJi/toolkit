//! 三个具体任务：描述补全 / 自然语言检索 / 文档问答。
//!
//! 共同点：**产出都是"建议"**，写入或执行由本地代码与用户决定。

use serde::{Deserialize, Serialize};
use toolkit_core::model::Tool;
use toolkit_store::{DocHit, Store};

use crate::prompts;
use crate::{chat, redact, sanitize_dsl, AiConfig, AiResult};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DescribeDraft {
    pub desc_short: String,
    pub tags: Vec<String>,
    pub category: Option<String>,
    /// 是否来自解析失败的降级（只取了首行）
    pub degraded: bool,
}

/// 解析模型返回的 JSON；解析不了就降级取首行（不报错，别让一个脏输出打断批量）
pub fn parse_describe(raw: &str) -> DescribeDraft {
    // 容错：剥掉可能的 ```json 包裹，找到第一个 { 到最后一个 }
    let cleaned = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```");
    if let (Some(a), Some(b)) = (cleaned.find('{'), cleaned.rfind('}')) {
        let slice = &cleaned[a..=b];
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(slice) {
            let desc = v
                .get("desc")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let tags = v
                .get("tags")
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .take(3)
                        .collect()
                })
                .unwrap_or_default();
            let category = v
                .get("category")
                .and_then(|c| c.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if !desc.is_empty() {
                return DescribeDraft {
                    desc_short: desc.chars().take(60).collect(),
                    tags,
                    category,
                    degraded: false,
                };
            }
        }
    }
    // 降级：取首行
    let first = raw
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("用途不明");
    DescribeDraft {
        desc_short: first.chars().take(60).collect(),
        tags: Vec::new(),
        category: None,
        degraded: true,
    }
}

/// 给一个工具生成描述草稿（含文档片段增强）
pub fn describe(
    store: &Store,
    cfg: &AiConfig,
    tool: &Tool,
    doc_excerpt: Option<&str>,
) -> AiResult<DescribeDraft> {
    let path = tool.path.clone().unwrap_or_default();
    let user = prompts::describe_user(
        &tool.name,
        &redact(&path),
        tool.vendor.as_deref(),
        tool.version.as_deref(),
        tool.arch.as_deref(),
        tool.subsystem.as_deref(),
        tool.desc_short.as_deref(),
        doc_excerpt,
    );
    let rep = chat(store, cfg, "describe", prompts::SYSTEM_DESCRIBE, &user)?;
    Ok(parse_describe(&rep.text))
}

/// 自然语言 → DSL。模型失败时退化为"原样关键词"，绝不影响可用性。
pub fn nl_to_dsl(store: &Store, cfg: &AiConfig, query: &str) -> AiResult<(String, bool)> {
    let kinds: Vec<&str> = toolkit_core::model::ToolKind::all()
        .iter()
        .map(|k| k.as_str())
        .collect();
    let user = prompts::dsl_user(query, &kinds, &[]);
    let rep = chat(store, cfg, "dsl", prompts::SYSTEM_DSL, &user)?;
    let dsl = sanitize_dsl(&rep.text);
    if dsl.is_empty() {
        Ok((fallback_dsl(query), true))
    } else {
        Ok((dsl, false))
    }
}

/// 没有模型时的退化：去掉明显的中文口语词，保留实词
pub fn fallback_dsl(query: &str) -> String {
    const FILLER: &[&str] = &[
        "帮我",
        "帮我找",
        "找一下",
        "那个",
        "可以",
        "可以用的",
        "能",
        "用来",
        "的",
        "一个",
        "有没有",
        "我想要",
        "想找",
        "请",
        "麻烦",
    ];
    let mut s = query.to_string();
    for f in FILLER {
        s = s.replace(f, " ");
    }
    sanitize_dsl(&s)
}

#[derive(Debug, Clone, Default)]
pub struct Answer {
    pub text: String,
    pub citations: Vec<DocHit>,
    pub cached: bool,
}

/// 文档问答：先本地 FTS 粗排（DeepSeek 没有 embedding 接口），再让模型基于片段作答
pub fn ask(
    store: &Store,
    cfg: &AiConfig,
    _data_root: &std::path::Path,
    question: &str,
    k: usize,
) -> AiResult<Answer> {
    let mut q = toolkit_core::query::parse(question);
    q.limit = k.max(1);
    q.review = toolkit_core::query::ReviewFilter::All;
    let hits = store.search_docs(&q)?;
    if hits.is_empty() {
        return Ok(Answer {
            text: "本地文档索引里没有找到相关片段。先运行 `toolkit doc discover --all --yes`。"
                .to_string(),
            citations: Vec::new(),
            cached: false,
        });
    }

    let mut snippets: Vec<(String, String)> = Vec::new();
    for h in &hits {
        let body = store.read_doc_text(h.doc_id).unwrap_or_default();
        snippets.push((format!("{} · {}", h.tool_name, h.title), body));
    }
    let user = prompts::answer_user(question, &snippets);
    let rep = chat(store, cfg, "ask", prompts::SYSTEM_ANSWER, &user)?;
    Ok(Answer {
        text: rep.text,
        citations: hits,
        cached: rep.cached,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_json_variants() {
        let d = parse_describe(
            r#"{"desc":"解压与归档工具","tags":["archive","7z"],"category":"文件工具"}"#,
        );
        assert_eq!(d.desc_short, "解压与归档工具");
        assert_eq!(d.tags, vec!["archive", "7z"]);
        assert_eq!(d.category.as_deref(), Some("文件工具"));
        assert!(!d.degraded);

        // ```json 包裹
        let d2 = parse_describe("```json\n{\"desc\":\"串口调试\"}\n```");
        assert_eq!(d2.desc_short, "串口调试");

        // 完全不是 JSON → 降级取首行
        let d3 = parse_describe("这是一个用来解压文件的工具\n第二行");
        assert!(d3.degraded);
        assert_eq!(d3.desc_short, "这是一个用来解压文件的工具");
    }

    #[test]
    fn fallback_strips_filler() {
        let s = fallback_dsl("帮我找一个能解压 7z 的命令行工具");
        assert!(s.contains("解压"), "{s}");
        assert!(s.contains("7z"), "{s}");
        assert!(!s.contains("帮我"), "{s}");
    }
}
