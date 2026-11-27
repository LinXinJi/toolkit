//! 检索 DSL。
//!
//! 同一套解析器被三方复用：UI 搜索框、CLI `toolkit search`、M4 的 AI 自然语言检索
//! （LLM 只产出 DSL 字符串，SQL 由本地拼，防幻觉且省 token —— 见 docs/01 §6.4）。

use crate::model::{ToolKind, ToolStatus};

/// 确认状态过滤（docs/04）：默认只看已确认的
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewFilter {
    #[default]
    Confirmed,
    Pending,
    Rejected,
    All,
}

impl ReviewFilter {
    /// None = 不加条件
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            ReviewFilter::Confirmed => Some("confirmed"),
            ReviewFilter::Pending => Some("pending"),
            ReviewFilter::Rejected => Some("rejected"),
            ReviewFilter::All => None,
        }
    }

    pub fn parse(s: &str) -> ReviewFilter {
        match s.to_ascii_lowercase().as_str() {
            "pending" | "p" => ReviewFilter::Pending,
            "rejected" | "r" => ReviewFilter::Rejected,
            "all" | "*" => ReviewFilter::All,
            _ => ReviewFilter::Confirmed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// 自由词（参与 FTS）
    pub free: String,
    pub tags: Vec<String>,
    pub kinds: Vec<ToolKind>,
    pub category: Option<String>,
    pub status: Option<ToolStatus>,
    pub favorite_only: bool,
    /// 确认状态过滤（默认已确认）
    pub review: ReviewFilter,
    pub limit: usize,
    pub offset: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        SearchQuery {
            free: String::new(),
            tags: Vec::new(),
            kinds: Vec::new(),
            category: None,
            status: None,
            favorite_only: false,
            review: ReviewFilter::Confirmed,
            limit: 100,
            offset: 0,
        }
    }
}

impl SearchQuery {
    pub fn new(free: &str) -> Self {
        SearchQuery {
            free: free.trim().to_string(),
            ..Default::default()
        }
    }

    pub fn is_empty_filter(&self) -> bool {
        self.free.is_empty()
            && self.tags.is_empty()
            && self.kinds.is_empty()
            && self.category.is_none()
            && self.status.is_none()
            && !self.favorite_only
    }
}

/// 解析形如：`git tag:dev kind:cli cat:版本控制 fav:1 版本管理`
/// 未知前缀当普通词处理（不要因为用户打了冒号就吞掉查询）。
pub fn parse(input: &str) -> SearchQuery {
    let mut q = SearchQuery::default();
    let mut free_parts: Vec<String> = Vec::new();

    for raw in input.split_whitespace() {
        let (key, val) = match raw.split_once(':') {
            Some((k, v)) if !v.is_empty() => (k.to_ascii_lowercase(), v),
            _ => {
                free_parts.push(raw.to_string());
                continue;
            }
        };
        match key.as_str() {
            "tag" | "t" => q.tags.push(val.to_string()),
            "kind" | "k" => q.kinds.push(ToolKind::parse(val)),
            "cat" | "category" => q.category = Some(val.to_string()),
            "status" | "st" => q.status = Some(ToolStatus::parse(val)),
            "review" | "rv" => q.review = ReviewFilter::parse(val),
            "fav" | "favorite" | "星标" => {
                q.favorite_only = matches!(val, "1" | "true" | "yes" | "y" | "on")
            }
            _ => free_parts.push(raw.to_string()),
        }
    }

    q.free = free_parts.join(" ");
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words() {
        let q = parse("解压 工具");
        assert_eq!(q.free, "解压 工具");
        assert!(q.tags.is_empty());
    }

    #[test]
    fn tag_and_kind() {
        let q = parse("git tag:dev kind:cli");
        assert_eq!(q.free, "git");
        assert_eq!(q.tags, vec!["dev".to_string()]);
        assert_eq!(q.kinds, vec![ToolKind::Cli]);
    }

    #[test]
    fn unknown_prefix_kept_as_word() {
        let q = parse("http://x.co/a");
        assert!(q.free.contains("http://x.co/a"));
    }

    #[test]
    fn favorite_flag() {
        assert!(parse("fav:1").favorite_only);
        assert!(!parse("fav:0").favorite_only);
    }

    #[test]
    fn category_and_status() {
        let q = parse("cat:开发 status:missing");
        assert_eq!(q.category.as_deref(), Some("开发"));
        assert_eq!(q.status, Some(ToolStatus::Missing));
    }

    #[test]
    fn empty_input_is_empty_filter() {
        assert!(parse("   ").is_empty_filter());
        assert!(!parse("x").is_empty_filter());
    }
}
