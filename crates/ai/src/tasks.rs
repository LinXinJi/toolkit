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
    /// 一句话（写入 `desc_short`）
    pub desc_short: String,
    /// 完整说明（写入 `desc_long`），模型没给就是 None
    pub desc_long: Option<String>,
    pub tags: Vec<String>,
    pub category: Option<String>,
    /// 模型自述的依据（展示给用户看"它凭什么这么说"）
    pub basis: Option<String>,
    /// 是否来自解析失败的降级（只取了首行）
    pub degraded: bool,
}

/// 从（可能被截断的）JSON 里抠出某个字段的字符串值。
/// 之所以要有这一步：模型被 `max_tokens` 掐断时，整个 `{...}` 不合法，
/// 以前的做法是"降级取首行"，于是用户看到的一句话描述变成了
/// `{"summary":"Piik 的控制台入口程序：…`——比没有还糟。
fn grab_field(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let start = text.find(&pat)? + pat.len();
    let rest = &text[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let rest = rest.strip_prefix('"')?;
    // 手写扫描：处理转义，遇到未闭合的引号就吃到结尾（截断情形）
    let mut out = String::new();
    let mut escaped = false;
    for c in rest.chars() {
        if escaped {
            out.push(match c {
                'n' => '\n',
                't' => '\t',
                other => other,
            });
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => return Some(out.trim().to_string()).filter(|s| !s.is_empty()),
            other => out.push(other),
        }
    }
    let tail = out.trim().to_string();
    (!tail.is_empty()).then_some(tail)
}

/// 尽量把截断的 JSON 补成合法的（补引号/补右括号），成功则交给 serde
fn repair_json(slice: &str) -> Option<serde_json::Value> {
    let mut text = slice.trim().to_string();
    // 先试原样
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
        return Some(v);
    }
    // 逐级修补：截断通常停在字符串中间
    for _ in 0..3 {
        let mut fixed = text.clone();
        if !fixed.ends_with('}') {
            // 数一下未闭合的引号
            let mut in_str = false;
            let mut esc = false;
            for c in fixed.chars() {
                if esc {
                    esc = false;
                    continue;
                }
                match c {
                    '\\' => esc = true,
                    '"' => in_str = !in_str,
                    _ => {}
                }
            }
            if in_str {
                fixed.push('"');
            }
            // 去掉可能悬空的逗号，再补右括号
            while fixed.ends_with(',') || fixed.ends_with(' ') {
                fixed.pop();
            }
            fixed.push('}');
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&fixed) {
            return Some(v);
        }
        text = fixed;
    }
    None
}

/// 解析模型返回的 JSON；解析不了就降级取首行（不报错，别让一个脏输出打断批量）
pub fn parse_describe(raw: &str) -> DescribeDraft {
    // 容错：剥掉可能的 ```json 包裹，找到第一个 { 到最后一个 }
    let cleaned = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```");
    if let Some(a) = cleaned.find('{') {
        // 有右括号就截到最后一个 }（跳过 ``` 之类的尾巴）；没有（被截断）就取到结尾
        let end = cleaned.rfind('}').map(|i| i + 1).unwrap_or(cleaned.len());
        let slice = &cleaned[a..end];
        if let Some(v) = repair_json(slice) {
            // 兼容两代字段名：新 prompt 用 summary/detail，老缓存/模型可能仍给 desc
            let pick = |keys: &[&str]| -> String {
                keys.iter()
                    .find_map(|k| v.get(*k).and_then(|d| d.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            let desc = pick(&["summary", "desc"]);
            let detail = pick(&["detail", "desc_long", "description"]);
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
            let basis = v
                .get("basis")
                .and_then(|c| c.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if !desc.is_empty() {
                // 原来这里 `take(60)` 会把长句**硬砍在中间**（还没有省略号），
                // 用户看到的就是"描述不完整"。改成：短句上限 160，超了才截并加省略号；
                // 详细说明上限 600，也带省略号，绝不无声截断。
                let cap = |s: &str, max: usize| -> String {
                    if s.chars().count() <= max {
                        s.to_string()
                    } else {
                        let mut out: String = s.chars().take(max).collect();
                        out.push('…');
                        out
                    }
                };
                return DescribeDraft {
                    desc_short: cap(&desc, 160),
                    desc_long: if detail.is_empty() {
                        None
                    } else {
                        Some(cap(&detail, 600))
                    },
                    tags,
                    category,
                    basis,
                    degraded: false,
                };
            }
        }
    }
    // 走到这里说明 JSON 不合法（多半是被 max_tokens 掐断）。
    // 先按字段名硬抠：截断的 JSON 里 summary 通常在 detail 之前，能抠出来
    let looked_like_json = raw.trim_start().starts_with('{');
    if looked_like_json {
        if let Some(summary) = grab_field(raw, "summary").or_else(|| grab_field(raw, "desc")) {
            let detail = grab_field(raw, "detail").or_else(|| grab_field(raw, "desc_long"));
            return DescribeDraft {
                desc_short: summary.chars().take(160).collect(),
                desc_long: detail.map(|d| d.chars().take(600).collect()),
                tags: Vec::new(),
                category: None,
                basis: None,
                degraded: false,
            };
        }
        // 一个字段都抠不出来 → 明确告诉用户"输出被截断了"，而不是贴半截 JSON
        return DescribeDraft {
            desc_short: "（模型输出被截断，请点「跳过缓存再生成」重试）".to_string(),
            desc_long: None,
            tags: Vec::new(),
            category: None,
            basis: None,
            degraded: true,
        };
    }
    // 降级：取首行（纯文本输出，不是 JSON）
    let first = raw
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("用途不明");
    DescribeDraft {
        desc_short: first.chars().take(160).collect(),
        desc_long: None,
        tags: Vec::new(),
        category: None,
        basis: None,
        degraded: true,
    }
}

/// 给一个工具生成描述草稿（含文档片段增强）
/// 收集到的证据（自有字符串版本，便于调用方持有所有权）
#[derive(Debug, Clone, Default)]
pub struct EvidenceOwned {
    pub source: Option<String>,
    pub dir_listing: Option<String>,
    pub readme: Option<String>,
    pub help: Option<String>,
}

impl EvidenceOwned {
    pub fn as_evidence(&self) -> Evidence<'_> {
        Evidence {
            source: self.source.as_deref(),
            dir_listing: self.dir_listing.as_deref(),
            readme: self.readme.as_deref(),
            help: self.help.as_deref(),
        }
    }
}

/// 现场收集证据：文档索引里的 `--help` 与 README、安装来源、同目录清单。
///
/// 放这里而不是壳/CLI 里，是因为**两个前端必须喂同样的料**——否则同一台机器上
/// GUI 生成得准、CLI 生成得虚，用户会以为模型抽风。
pub fn collect_evidence(store: &Store, tool: &Tool) -> EvidenceOwned {
    let mut ev = EvidenceOwned::default();
    let tool_id = tool.id.unwrap_or(0);

    if let Ok(docs) = store.list_docs(Some(tool_id), 50) {
        let read = |kinds: &[&str]| -> Option<String> {
            docs.iter()
                .find(|d| kinds.contains(&d.kind.as_str()))
                .and_then(|d| store.read_doc_text(d.id))
        };
        // `--help` 是命令行工具最权威的功能清单
        ev.help = read(&["help"]);
        ev.readme = read(&["readme", "manual"]);
    }

    if let Ok(sources) = store.list_sources(tool_id) {
        ev.source = sources.into_iter().next().map(|s| {
            match s.reference.as_deref().filter(|r| !r.is_empty()) {
                Some(r) => format!("{}:{}", s.channel, r),
                None => s.channel,
            }
        });
    }

    // 同目录前 14 项：能看出是 GUI 套件、带 runtime 的打包程序、还是纯命令行
    ev.dir_listing = tool
        .path
        .as_deref()
        .map(std::path::Path::new)
        .and_then(|p| p.parent())
        .filter(|p| p.is_dir())
        .and_then(|dir| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .ok()?
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.len() > 40 {
                        return None;
                    }
                    Some(if e.path().is_dir() {
                        format!("{name}/")
                    } else {
                        name
                    })
                })
                .collect();
            names.sort();
            names.truncate(14);
            (!names.is_empty()).then(|| names.join("  "))
        });

    ev
}

/// 喂给模型的证据（除 Tool 自带字段之外的东西）
#[derive(Debug, Clone, Default)]
pub struct Evidence<'a> {
    /// 安装来源，如 `scoop:7zip`
    pub source: Option<&'a str>,
    /// 同目录文件清单（目录以 / 结尾）
    pub dir_listing: Option<&'a str>,
    /// README / 手册摘录
    pub readme: Option<&'a str>,
    /// `<程序> --help` 输出（证据强度最高）
    pub help: Option<&'a str>,
}

pub fn describe(
    store: &Store,
    cfg: &AiConfig,
    tool: &Tool,
    ev: &Evidence<'_>,
    refresh: bool,
) -> AiResult<DescribeDraft> {
    let path = tool.path.clone().unwrap_or_default();
    let input = prompts::DescribeInput {
        name: &tool.name,
        path: &redact(&path),
        vendor: tool.vendor.as_deref(),
        version: tool.version.as_deref(),
        arch: tool.arch.as_deref(),
        subsystem: tool.subsystem.as_deref(),
        // PE 里的文件描述是"作者自己写的定位"，比我们猜准得多
        pe_desc: if tool.desc_src.as_deref() == Some("pe") {
            tool.desc_short.as_deref()
        } else {
            None
        },
        source: ev.source,
        existing_desc: tool.desc_short.as_deref(),
        dir_listing: ev.dir_listing,
        readme: ev.readme,
        help: ev.help,
    };
    let user = prompts::describe_user(&input);
    let rep = chat(store, cfg, "describe", prompts::SYSTEM_DESCRIBE, &user, refresh)?;
    Ok(parse_describe(&rep.text))
}

/// 自然语言 → DSL。模型失败时退化为"原样关键词"，绝不影响可用性。
pub fn nl_to_dsl(store: &Store, cfg: &AiConfig, query: &str) -> AiResult<(String, bool)> {
    let kinds: Vec<&str> = toolkit_core::model::ToolKind::all()
        .iter()
        .map(|k| k.as_str())
        .collect();
    let user = prompts::dsl_user(query, &kinds, &[]);
    let rep = chat(store, cfg, "dsl", prompts::SYSTEM_DSL, &user, false)?;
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
    let rep = chat(store, cfg, "ask", prompts::SYSTEM_ANSWER, &user, false)?;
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
    fn long_descriptions_are_not_silently_cut() {
        // 回归：以前 desc 被 `take(60)` 硬砍在中间，用户看到的是半截句子
        let long = concat!(
            "批量把散落各处的压缩包解压到指定目录，并按压缩包名字建好子文件夹，",
            "支持 7z/zip/rar 等常见格式，常用于整理下载目录里的零散归档文件。"
        );
        assert!(long.chars().count() > 60, "样本必须比旧的 60 字上限长");
        let d = parse_describe(&format!(r#"{{"summary":"{long}","detail":"{long}{long}"}}"#));
        assert!(!d.degraded);
        assert_eq!(d.desc_short, long, "短描述不该被截断");
        let detail = d.desc_long.expect("应解析出详细描述");
        assert!(detail.chars().count() >= long.chars().count(), "详细描述要完整保留");
    }

    #[test]
    fn truncated_json_still_yields_summary_instead_of_raw_json() {
        // 真实事故：max_tokens 掐断后，一段大白话被当成"一句话描述"显示，内容是
        // {"summary":"Piik 的控制台入口程序：…（detail 停在 "-port"）
        let half = r#"{"summary":"Piik 的控制台入口程序：它在本地启动 Piik 服务（默认端口 8787）。","detail":"运行时由命令行参数控制：-local 使用自带的本地 room authority，-port"#;
        let d = parse_describe(half);
        assert!(!d.degraded, "字段能抠出来就不该标降级");
        assert_eq!(d.desc_short, "Piik 的控制台入口程序：它在本地启动 Piik 服务（默认端口 8787）。");
        let detail = d.desc_long.expect("截断的 detail 也要保留");
        assert!(detail.contains("-port"), "{detail}");
        assert!(!detail.contains('{'), "不能把 JSON 语法漏进正文: {detail}");

        // 连字段都抠不出来 → 明确提示重试，绝不把裸 JSON 当描述
        let d2 = parse_describe(r#"{"summ"#);
        assert!(d2.degraded);
        assert!(!d2.desc_short.starts_with('{'), "{}", d2.desc_short);
        assert!(d2.desc_short.contains("截断"), "{}", d2.desc_short);
    }

    #[test]
    fn parses_two_part_schema_and_legacy_desc() {
        let d = parse_describe(
            r#"```json
{"summary":"解读本机安装的串口设备并做协议收发调试","detail":"支持自定义波特率与校验位，可保存常用指令集。命令行形态，适合脚本化批量测试。","tags":["serial","cli"],"category":"硬件工具"}
```"#,
        );
        assert!(!d.degraded);
        assert_eq!(d.desc_short, "解读本机安装的串口设备并做协议收发调试");
        assert!(d.desc_long.unwrap().contains("波特率"));
        assert_eq!(d.tags.len(), 2);
        assert_eq!(d.category.as_deref(), Some("硬件工具"));

        // 老格式（只有 desc）仍然能解析，desc_long 为空
        let legacy = parse_describe(r#"{"desc":"解压工具","tags":[]}"#);
        assert_eq!(legacy.desc_short, "解压工具");
        assert!(legacy.desc_long.is_none());
    }

    #[test]
    fn fallback_strips_filler() {
        let s = fallback_dsl("帮我找一个能解压 7z 的命令行工具");
        assert!(s.contains("解压"), "{s}");
        assert!(s.contains("7z"), "{s}");
        assert!(!s.contains("帮我"), "{s}");
    }
}
