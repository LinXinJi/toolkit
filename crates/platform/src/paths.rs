//! 用户手输路径的清洗：`%VAR%` 展开、去引号、去尾部反斜杠、盘符根保护。
//!
//! GUI 与 CLI 收到的路径来源五花八门：资源管理器「复制为路径」带引号、
//! 手动敲的带尾分隔符、从文档里抄来的带 `%USERPROFILE%`。这些都该按同一路径处理，
//! 否则用户看到的是"明明存在却说不是目录"。放在 platform 里是为了让两个前端共用一份。

use std::path::PathBuf;

/// 展开 `%NAME%`；找不到的变量原样保留（宁可报错也别静默变成空串）
pub fn expand_env(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end) = chars[i + 1..].iter().position(|c| *c == '%') {
                let name: String = chars[i + 1..i + 1 + end].iter().collect();
                if let Ok(v) = std::env::var(&name) {
                    out.push_str(&v);
                    i += end + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 引号、首尾空白、结尾分隔符、`%VAR%` 一次清干净。
/// 只去掉结尾多余分隔符；盘符根（`C:\`）要保留。
pub fn clean_input_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let unquoted = trimmed
        .trim_start_matches('"')
        .trim_end_matches('"')
        .trim_start_matches('\'')
        .trim_end_matches('\'')
        .trim();
    let expanded = expand_env(unquoted);
    let mut p = expanded.trim_end_matches(['\\', '/']).to_string();
    if p.len() == 2 && p.ends_with(':') {
        p.push('\\');
    }
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_quoted_and_trailing_separator() {
        // 从资源管理器"复制为路径"来的形式
        assert_eq!(
            clean_input_path(r#""C:\Program Files\""#),
            PathBuf::from(r"C:\Program Files")
        );
        assert_eq!(
            clean_input_path(r"C:\Program Files\\"),
            PathBuf::from(r"C:\Program Files")
        );
        assert_eq!(clean_input_path("  D:/Tools/  "), PathBuf::from("D:/Tools"));
    }

    #[test]
    fn keeps_drive_root() {
        assert_eq!(clean_input_path(r"C:\"), PathBuf::from(r"C:\"));
        assert_eq!(clean_input_path("D:"), PathBuf::from(r"D:\"));
    }

    #[test]
    fn expands_known_var() {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        assert_eq!(expand_env("%USERPROFILE%\\bin"), format!("{home}\\bin"));
    }

    #[test]
    fn unknown_env_var_left_alone() {
        assert_eq!(
            clean_input_path("%NOT_A_REAL_VAR_XYZ%\\a"),
            PathBuf::from("%NOT_A_REAL_VAR_XYZ%\\a")
        );
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(clean_input_path("   "), PathBuf::new());
        assert_eq!(clean_input_path("\"\""), PathBuf::new());
    }
}
