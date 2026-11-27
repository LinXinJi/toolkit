//! 中文友好的分词：FTS5 的 unicode61 把整段汉字当一个 token，
//! 导致「解压」搜不到「好用的解压工具」。这里在写入前把汉字切成 bigram + 单字，
//! 空格分隔后交给 unicode61，实现 2 字查询可命中、1 字查询也能命中。
//!
//! 索引侧：`好用的解压工具` → `好用 好用 …… 解压 压工 工具 好 用 的 解 压 工 具`
//! 查询侧：`好用的解压工具` → `好用 解压 工具`（只出 bigram，AND/OR 由 store 决定）

/// 是否 CJK 表意文字（含扩展 A、兼容区、假名/谚文之外的常用汉字区）
pub fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3400}'..='\u{4DBF}'   // 扩展 A
        | '\u{4E00}'..='\u{9FFF}' // 基本区
        | '\u{F900}'..='\u{FAFF}' // 兼容表意
        | '\u{20000}'..='\u{2FA1F}' // 扩展 B~F（代理对后仍是 char）
    )
}

fn is_word_char(c: char) -> bool {
    !is_cjk(c) && (c.is_alphanumeric() || c == '_' || c == '+' || c == '#' || c == '.')
}

/// 索引侧分词：ASCII 词原样小写 + 汉字 bigram + 汉字单字
pub fn index_tokens(s: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut run: Vec<char> = Vec::new();

    let flush_word = |w: &mut String, out: &mut Vec<String>| {
        if !w.is_empty() {
            out.push(w.to_lowercase());
            w.clear();
        }
    };
    let flush_run = |r: &mut Vec<char>, out: &mut Vec<String>| {
        if r.is_empty() {
            return;
        }
        for c in r.iter() {
            out.push(c.to_string()); // 单字：支持 1 字查询
        }
        if r.len() >= 2 {
            for i in 0..r.len() - 1 {
                out.push(format!("{}{}", r[i], r[i + 1])); // bigram
            }
        }
        r.clear();
    };

    for c in s.chars() {
        if is_cjk(c) {
            flush_word(&mut word, &mut out);
            run.push(c);
        } else if is_word_char(c) {
            flush_run(&mut run, &mut out);
            word.push(c);
        } else {
            flush_run(&mut run, &mut out);
            flush_word(&mut word, &mut out);
        }
    }
    flush_run(&mut run, &mut out);
    flush_word(&mut word, &mut out);

    // 去重但保序：同一个 bigram 重复出现没有增益，只会让 bm25 失真
    let mut seen = std::collections::HashSet::new();
    out.retain(|t| seen.insert(t.clone()));
    out.join(" ")
}

/// 把一个任意字符串拆成"检索词"（查询侧）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tokens {
    /// 全部词（ASCII 词 + 汉字 bigram/单字）
    pub terms: Vec<String>,
    /// 拉丁/数字词：这些是"精确词"，必须 AND
    pub ascii: Vec<String>,
    /// 汉字 bigram：这些是"碎片"，只能 OR（否则多字查询会过度收窄）
    pub cjk: Vec<String>,
    /// 原文小写，用于"精确命中优先"的 LIKE 加权
    pub raw: String,
}

pub fn query_tokens(q: &str) -> Tokens {
    let mut terms: Vec<String> = Vec::new();
    let mut ascii: Vec<String> = Vec::new();
    let mut cjk: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut run: Vec<char> = Vec::new();

    let flush_word = |w: &mut String, terms: &mut Vec<String>| {
        if !w.is_empty() {
            terms.push(w.to_lowercase());
            w.clear();
        }
    };
    let flush_run = |r: &mut Vec<char>, terms: &mut Vec<String>| {
        if r.is_empty() {
            return;
        }
        if r.len() == 1 {
            terms.push(r[0].to_string());
        } else {
            for i in 0..r.len() - 1 {
                terms.push(format!("{}{}", r[i], r[i + 1]));
            }
        }
        r.clear();
    };

    for c in q.chars() {
        if is_cjk(c) {
            flush_word(&mut word, &mut ascii);
            run.push(c);
        } else if is_word_char(c) {
            flush_run(&mut run, &mut cjk);
            word.push(c);
        } else {
            flush_run(&mut run, &mut cjk);
            flush_word(&mut word, &mut ascii);
        }
    }
    flush_run(&mut run, &mut cjk);
    flush_word(&mut word, &mut ascii);

    let mut seen = std::collections::HashSet::new();
    ascii.retain(|t| seen.insert(t.clone()));
    let mut seen = std::collections::HashSet::new();
    cjk.retain(|t| seen.insert(t.clone()));

    terms.extend(ascii.iter().cloned());
    terms.extend(cjk.iter().cloned());

    Tokens {
        terms,
        ascii,
        cjk,
        raw: q.trim().to_lowercase(),
    }
}

/// FTS5 MATCH 表达式。
///
/// 分层拼接（这决定了中文检索的精度/召回平衡）：
/// * 拉丁/数字词 → **AND**（`解压工具0000` 里的 `0000` 必须命中）
/// * 汉字 bigram → **OR**（`解压工具` 切成 `解压/压工/工具`，AND 会把
///   "解压好的工具"这类只命中部分 bigram 的结果漏掉）
/// * 两组之间 AND，排序交给 bm25 + 精确名加分
pub fn match_expr(t: &Tokens) -> Option<String> {
    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('"', ""))
    }

    let mut groups: Vec<String> = Vec::new();
    if !t.ascii.is_empty() {
        // 拉丁/数字词用**前缀**查询：FTS5 是词级匹配，
        // 不加星号的话 "note" 永远找不到 "notepad"
        groups.push(
            t.ascii
                .iter()
                .map(|s| format!("{}*", quote(s)))
                .collect::<Vec<_>>()
                .join(" AND "),
        );
    }
    if !t.cjk.is_empty() {
        let inner = t
            .cjk
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(" OR ");
        groups.push(if t.cjk.len() > 1 {
            format!("({inner})")
        } else {
            inner
        });
    }

    if groups.is_empty() {
        None
    } else {
        Some(groups.join(" AND "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_contains_bigrams_and_singles() {
        let t = index_tokens("好用的解压工具");
        assert!(t.contains("解压"));
        assert!(t.contains("压工"));
        assert!(t.contains("工具"));
        assert!(t.contains("解"));
    }

    #[test]
    fn two_char_query_hits() {
        let idx = index_tokens("好用的解压工具 7-Zip 解压缩");
        let q = query_tokens("解压");
        assert_eq!(q.terms, vec!["解压".to_string()]);
        // 索引里有 "解压" 这个词，FTS 才能命中
        assert!(idx.split(' ').any(|w| w == "解压"));
    }

    #[test]
    fn mixed_latin_and_cjk() {
        let t = index_tokens("Git 版本控制 v2.45");
        assert!(t.contains("git"));
        assert!(t.contains("版本"));
        assert!(t.contains("v2"));
    }

    #[test]
    fn punctuation_splits() {
        let q = query_tokens("7-Zip, 解压/归档");
        assert!(q.terms.iter().any(|t| t == "7-zip" || t == "7"));
        assert!(q.terms.iter().any(|t| t == "解压"));
        assert!(q.terms.iter().any(|t| t == "归档"));
    }

    #[test]
    fn single_char_query() {
        let q = query_tokens("压");
        assert_eq!(q.terms, vec!["压".to_string()]);
    }

    #[test]
    fn match_expr_quotes_and_ors() {
        let e = match_expr(&query_tokens("解压 归档")).unwrap();
        assert_eq!(e, "(\"解压\" OR \"归档\")");
        assert!(match_expr(&query_tokens("   ")).is_none());
    }

    #[test]
    fn mixed_query_ands_ascii_and_ors_cjk() {
        // “解压工具0000” 必须精确到那个 0000，而不是所有解压类工具
        let e = match_expr(&query_tokens("解压工具0000")).unwrap();
        assert!(e.starts_with("\"0000\"* AND ("), "实际: {e}");
        assert!(e.contains("解压"));
    }

    #[test]
    fn multiple_ascii_terms_are_anded_with_prefix() {
        // 拉丁词必须带 * 前缀：FTS5 是词级匹配，否则 "note" 搜不到 "notepad"
        let e = match_expr(&query_tokens("git cli")).unwrap();
        assert_eq!(e, "\"git\"* AND \"cli\"*");
    }

    #[test]
    fn cjk_terms_get_no_prefix_star() {
        // 汉字已经是 bigram 碎片，再加 * 会把召回放大成噪音
        let e = match_expr(&query_tokens("解压")).unwrap();
        assert_eq!(e, "\"解压\"");
        assert!(!e.contains('*'));
    }

    #[test]
    fn quote_in_query_cannot_break_syntax() {
        // `"` 不是词字符，会被当作分隔符；关键是不能把裸引号递进 FTS 表达式
        let e = match_expr(&query_tokens("a\"b")).unwrap();
        assert_eq!(e, "\"a\"* AND \"b\"*");
        // 注入防御：裸引号不能漏进表达式（"a b" 这类会变成两个词）
        assert!(!e.contains("\"\""));
    }
}
