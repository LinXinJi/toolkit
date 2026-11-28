//! 扫描噪音过滤：**可编辑的**忽略规则。
//!
//! 背景：`%PATH%` / 目录扫描的取舍一直是"宁可多扫、让人审"。实际用起来
//! conda 的 `activate.bat`、`site-packages` 里的脚本、`unins000.exe` 这类东西
//! 会占掉审核队列的一大半，审阅成本远超收益。
//!
//! 所以这里给一份**看得见、改得动**的规则：
//! * `dirs`  目录名（只匹配目录名，命中就整棵子树不遍历）
//! * `names` 文件名（匹配 `name.exe` 与不含扩展名的 `name`，命中就跳过该文件）
//! * `paths` 绝对路径前缀（例如 `C:\ProgramData\miniconda3`，命中则整片跳过）
//!
//! 规则存在 `settings` 表的 `scan.ignore` 键里（JSON），没有迁移。
//! 默认值只是为了"少噪音"，不是黑盒硬编码——界面上可以随时删改。

use std::path::Path;

use serde::{Deserialize, Serialize};
use toolkit_store::Store;

/// settings 表里的键名
pub const SETTING_KEY: &str = "scan.ignore";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreRules {
    /// 目录名（大小写不敏感，支持 `*` `?`），命中则整棵子树不遍历
    #[serde(default)]
    pub dirs: Vec<String>,
    /// 文件名（同时匹配 `x.exe` 与 `x`），命中则跳过该文件
    #[serde(default)]
    pub names: Vec<String>,
    /// 绝对路径前缀，命中则同一路径下的一切都不进队列
    #[serde(default)]
    pub paths: Vec<String>,
}

impl Default for IgnoreRules {
    fn default() -> Self {
        IgnoreRules {
            dirs: vec![
                "winsxs".into(),
                "installer".into(),
                "$recycle.bin".into(),
                "system volume information".into(),
                "node_modules".into(),
                ".git".into(),
                // Python / conda：环境目录里全是激活脚本和包内工具
                "site-packages".into(),
                "dist-packages".into(),
                "__pycache__".into(),
                "pkgs".into(),
                "conda-meta".into(),
                ".venv".into(),
                "venv".into(),
                // 版本管理器给每个版本一整套 exe，噪音大且不该进工具箱
                ".rbenv".into(),
                ".pyenv".into(),
            ],
            names: vec![
                // conda / venv 的激活脚本：真正的"工具"是 conda 命令本身
                "activate*".into(),
                "deactivate*".into(),
                "_conda_*".into(),
                "conda-unpack*".into(),
                // 卸载器 / 运行库安装器：装不上也用不到
                "unins*.exe".into(),
                "uninstall*.exe".into(),
                "vc_redist*.exe".into(),
                "vcredist*.exe".into(),
            ],
            paths: Vec::new(),
        }
    }
}

impl IgnoreRules {
    /// 去掉空规则、去首尾空白：界面上多敲一个空行不该把一切都忽略掉
    pub fn normalized(&self) -> IgnoreRules {
        let clean = |v: &Vec<String>| -> Vec<String> {
            v.iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        IgnoreRules {
            dirs: clean(&self.dirs),
            names: clean(&self.names),
            paths: clean(&self.paths),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.names.is_empty() && self.paths.is_empty()
    }

    /// 目录名是否命中（遍历时用，命中就不往下走）
    pub fn matches_dir(&self, dir_name: &str) -> bool {
        self.dirs.iter().any(|p| glob_match(p, dir_name.trim()))
    }

    /// 文件名是否命中（`x.exe` 与 `x` 都试，规则里写哪个都能生效）
    pub fn matches_name(&self, file_name: &str) -> bool {
        let name = file_name.trim();
        if name.is_empty() {
            return false;
        }
        let stem = Path::new(name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| name.to_string());
        self.names
            .iter()
            .any(|p| glob_match(p, name) || glob_match(p, &stem))
    }

    /// 完整路径是否命中：路径前缀 + 任一层目录名 + 文件名。
    /// 用于"清理已入库的待确认噪音"（那些记录是规则生效前扫进来的）。
    pub fn matches_path(&self, path: &Path) -> bool {
        let full = norm(path.to_string_lossy().as_ref());
        for prefix in &self.paths {
            let p = norm(prefix.trim_end_matches(['\\', '/']));
            if p.is_empty() {
                continue;
            }
            if full == p
                || full.starts_with(&format!("{p}\\"))
                || full.starts_with(&format!("{p}/"))
            {
                return true;
            }
        }
        for comp in path.iter() {
            let name = comp.to_string_lossy();
            if !name.is_empty() && self.matches_dir(&name) {
                return true;
            }
        }
        if let Some(name) = path.file_name() {
            return self.matches_name(&name.to_string_lossy());
        }
        false
    }
}

/// 统一成小写 + 正斜杠，方便做前缀比较（Windows 上两种分隔符都会出现）
fn norm(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

/// 极简通配符：`*` 任意串、`?` 单字符，大小写不敏感。
/// 规则都是几字符的短串，直接递归匹配足够，不引第三方 crate。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    glob(&p, &t)
}

fn glob(p: &[char], t: &[char]) -> bool {
    match p.first() {
        None => t.is_empty(),
        Some('*') => {
            // 连续的 * 等价于一个
            let mut rest = &p[1..];
            while rest.first() == Some(&'*') {
                rest = &rest[1..];
            }
            (0..=t.len()).any(|i| glob(rest, &t[i..]))
        }
        Some('?') => !t.is_empty() && glob(&p[1..], &t[1..]),
        Some(c) => t.first() == Some(c) && glob(&p[1..], &t[1..]),
    }
}

/// 读设置里的规则；没存过（或存坏了）就用默认值。
/// 坏 JSON 不该让扫描直接失败——规则是"减少噪音"的优化，不是前置条件。
pub fn load(store: &Store) -> IgnoreRules {
    match store.get_setting(SETTING_KEY) {
        Ok(Some(raw)) => match serde_json::from_str::<IgnoreRules>(&raw) {
            Ok(r) => r.normalized(),
            Err(e) => {
                tracing::warn!(error = %e, "scan.ignore 解析失败，改用默认规则");
                IgnoreRules::default()
            }
        },
        _ => IgnoreRules::default(),
    }
}

pub fn save(store: &Store, rules: &IgnoreRules) -> toolkit_store::Result<()> {
    let r = rules.normalized();
    let json = serde_json::to_string(&r)?;
    store.set_setting(SETTING_KEY, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_basics() {
        assert!(glob_match("activate*", "activate.bat"));
        assert!(glob_match("activate*", "activate"));
        assert!(glob_match("*a*", "abc"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "abbc"));
        assert!(glob_match("WIN*", "winsxs"));
        assert!(!glob_match("activate", "activate.bat"));
    }

    #[test]
    fn default_rules_catch_conda_noise() {
        let r = IgnoreRules::default();
        // 名字规则：激活脚本
        assert!(r.matches_name("activate.bat"));
        assert!(r.matches_name("deactivate.bat"));
        assert!(r.matches_name("_conda_activate.bat"));
        // 目录规则：site-packages 整棵跳过
        assert!(r.matches_dir("site-packages"));
        assert!(!r.matches_dir("Lib"));
        assert!(!r.matches_dir("Scripts"));
        // 正常工具不该被误伤
        assert!(!r.matches_name("conda.exe"));
        assert!(!r.matches_name("git.exe"));
        assert!(!r.matches_name("codex.exe"));
    }

    #[test]
    fn path_matching_covers_prefix_and_components() {
        let r = IgnoreRules {
            dirs: vec!["envs".into()],
            names: vec!["activate*".into()],
            paths: vec!["C:\\ProgramData\\miniconda3".into()],
        };
        assert!(r.matches_path(Path::new("C:\\ProgramData\\miniconda3\\Scripts\\conda.exe")));
        assert!(r.matches_path(Path::new("D:\\work\\proj\\.venv\\Scripts\\activate.bat")));
        assert!(r.matches_path(Path::new("D:\\envs\\py311\\python.exe")));
        assert!(!r.matches_path(Path::new("C:\\Program Files\\Git\\bin\\git.exe")));
    }

    #[test]
    fn blank_lines_are_not_wildcards() {
        let r = IgnoreRules {
            dirs: vec!["  ".into(), "".into(), " node_modules ".into()],
            names: vec![" ".into()],
            paths: vec!["  ".into()],
        }
        .normalized();
        assert_eq!(r.dirs.len(), 1);
        assert!(r.names.is_empty());
        assert!(r.paths.is_empty());
        assert!(!r.matches_name("anything.exe"));
    }
}
