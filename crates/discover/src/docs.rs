//! 文档发现与抽取：把工具旁边的 README / 手册 / `--help` 变成可全文检索的条目。
//!
//! 三条取舍：
//! 1. **正文落盘不落库**：抽出的文本存 `data/docs/<doc_id>.txt`，
//!    DB 只留元数据 + FTS 索引。PDF/CHM 全塞进 SQLite 会让库几十倍膨胀
//! 2. **PDF/CHM 只登记不抽取**：抽 PDF 要引整个 pdf 解析栈，CHM 要解压 + 解 HTML，
//!    收益远小于成本；先把"它在哪"记住，点开用系统默认程序看
//! 3. **`--help` 抓取带超时**：有的 CLI 会等输入，不设超时会卡死扫描

use std::path::{Path, PathBuf};

use toolkit_core::model::Tool;
use toolkit_store::{DocRow, Result, Store};

/// 单个文档最多抽这么多字符（约 2MB 文本），超了截断
const MAX_TEXT: usize = 2 * 1024 * 1024;
/// `--help` 输出上限
const MAX_HELP: usize = 64 * 1024;
/// 每个工具最多收这么多文档
const MAX_CANDIDATES: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct DocCandidate {
    pub path: PathBuf,
    /// readme | manual | pdf | chm | license
    pub kind: &'static str,
    pub title: String,
}

#[derive(Debug, Clone, Default)]
pub struct DocStats {
    pub candidates: u64,
    pub indexed: u64,
    /// 抽出了正文的（能全文搜）
    pub text_docs: u64,
    pub skipped: u64,
    pub elapsed_ms: u128,
}

impl DocStats {
    pub fn note(&self) -> String {
        format!(
            "candidates={} indexed={} text={} skipped={} {}ms",
            self.candidates, self.indexed, self.text_docs, self.skipped, self.elapsed_ms
        )
    }
}

fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 工具目录里像文档的文件（含一层 `docs/` 子目录）
pub fn candidates(tool: &Tool) -> Vec<DocCandidate> {
    let Some(exe) = tool.path.as_deref().map(PathBuf::from) else {
        return Vec::new();
    };
    // UWP/快捷方式这类伪路径没有目录
    if exe.to_string_lossy().starts_with("shell:") {
        return Vec::new();
    }
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let mut out: Vec<DocCandidate> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut push = |p: PathBuf, kind: &'static str| {
        if out.len() >= MAX_CANDIDATES || !p.is_file() {
            return;
        }
        let key = toolkit_core::path_key(&p);
        if !seen.insert(key) {
            return;
        }
        let title = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        out.push(DocCandidate {
            path: p,
            kind,
            title,
        });
    };

    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for p in files {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let ext = ext_of(&p);
            match ext.as_str() {
                "md" | "markdown" | "rst" => {
                    let kind = if name.starts_with("readme") {
                        "readme"
                    } else {
                        "manual"
                    };
                    push(p, kind);
                }
                "txt" | "log" => {
                    let kind = if name.starts_with("readme") {
                        "readme"
                    } else if name.starts_with("licen") || name.starts_with("copying") {
                        "license"
                    } else {
                        "manual"
                    };
                    push(p, kind);
                }
                "chm" => push(p, "chm"),
                "pdf" => push(p, "pdf"),
                _ => {}
            }
        }
    }

    // 一层 docs/ 或 doc/ 子目录
    for sub in ["docs", "doc", "documentation"] {
        let d = dir.join(sub);
        if !d.is_dir() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            let mut files: Vec<PathBuf> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            files.sort();
            for p in files {
                let ext = ext_of(&p);
                let kind = match ext.as_str() {
                    "md" | "markdown" | "rst" | "txt" => "manual",
                    "pdf" => "pdf",
                    "chm" => "chm",
                    _ => continue,
                };
                push(p, kind);
            }
        }
    }

    out
}

/// 抽取正文。抽不出来（PDF/CHM/二进制）返回 None。
pub fn extract_text(path: &Path) -> Option<String> {
    let ext = ext_of(path);
    // 已知二进制格式一律不抽：假 PDF/CHM 可能恰好是纯 ASCII，
    // 但真实的一定是二进制，按扩展名判定比"看有没有 NUL"更可靠
    if matches!(
        ext.as_str(),
        "pdf"
            | "chm"
            | "zip"
            | "7z"
            | "rar"
            | "exe"
            | "dll"
            | "msi"
            | "ico"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
    ) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_TEXT as u64 * 4 {
        return None; // 超大文件不抽
    }
    let bytes = std::fs::read(path).ok()?;
    // 二进制（含 NUL）直接放弃
    if bytes.iter().take(4096).any(|b| *b == 0) {
        return None;
    }
    let raw = String::from_utf8_lossy(&bytes).to_string();
    let text = match ext.as_str() {
        "html" | "htm" => strip_html(&raw),
        _ => raw,
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else if text.len() > MAX_TEXT {
        Some(text[..MAX_TEXT].to_string())
    } else {
        Some(text)
    }
}

/// 极简 HTML → 文本（去 script/style，再扒标签，解常见实体）
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() / 2);
    let lower = s.to_ascii_lowercase();
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        // 跳过 <script>...</script> / <style>...</style>
        if lower[i..].starts_with("<script") || lower[i..].starts_with("<style") {
            let tag_end = lower[i..]
                .find('>')
                .map(|x| i + x + 1)
                .unwrap_or(bytes.len());
            let close = if lower[i..].starts_with("<script") {
                "</script"
            } else {
                "</style"
            };
            i = lower[tag_end..]
                .find(close)
                .map(|x| tag_end + x + close.len())
                .unwrap_or(bytes.len());
            continue;
        }
        if bytes[i] == b'<' {
            let end = lower[i..]
                .find('>')
                .map(|x| i + x + 1)
                .unwrap_or(bytes.len());
            // 块级标签转成换行，避免文字黏在一起
            let tag = &lower[i..end.min(lower.len())];
            if tag.starts_with("<br")
                || tag.starts_with("</p")
                || tag.starts_with("</div")
                || tag.starts_with("</li")
                || tag.starts_with("</h")
                || tag.starts_with("</tr")
            {
                out.push('\n');
            }
            i = end;
            continue;
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
}

fn doc_text_path(data_root: &Path, doc_id: i64) -> PathBuf {
    data_root.join("docs").join(format!("{doc_id}.txt"))
}

pub fn read_doc_text(data_root: &Path, doc_id: i64) -> Option<String> {
    std::fs::read_to_string(doc_text_path(data_root, doc_id)).ok()
}

/// 手动登记一篇文档（用户指定的路径或 URL 文本文件）。
///
/// 自动发现只覆盖"程序旁边的 README / 一层 docs/"，但真实世界还有：
/// 网上下载的手册、别的目录里的 CHANGELOG、自己写的笔记。所以给一个显式入口。
///
/// 返回 doc id；抽不出正文（PDF/CHM/二进制）也会登记，只是不参与全文检索。
pub fn add_doc(
    store: &Store,
    data_root: &Path,
    tool: &Tool,
    path: &Path,
    title: Option<&str>,
) -> Result<i64> {
    let tool_id = tool
        .id
        .ok_or_else(|| toolkit_store::Error::Msg("工具缺少 id，无法挂文档".to_string()))?;
    let meta = std::fs::metadata(path).ok();
    let body = extract_text(path);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let title = title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| name.clone())
        });
    // 类型：按扩展名给个合理的 kind，便于「文档」页签按类型筛
    let kind = match ext_of(path).as_str() {
        "pdf" => "pdf",
        "chm" => "chm",
        "html" | "htm" => "manual",
        _ => "manual",
    };
    let row = DocRow {
        id: 0,
        tool_id: Some(tool_id),
        title,
        uri: path.display().to_string(),
        kind: kind.to_string(),
        lang: None,
        bytes: meta.as_ref().map(|m| m.len() as i64),
        mtime: meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64),
        summary: None,
        summary_src: None,
        last_open: None,
    };
    let text = body.clone().unwrap_or_default();
    let id = store.upsert_doc(row, text.clone())?;
    if body.is_some() {
        let dir = data_root.join("docs");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(doc_text_path(data_root, id), &text)?;
    }
    Ok(id)
}

/// 把一个工具的文档全部登记 + 建索引
pub fn index_tool_docs(
    store: &Store,
    data_root: &Path,
    tool: &Tool,
    dry_run: bool,
) -> Result<DocStats> {
    let started = std::time::Instant::now();
    let mut st = DocStats::default();
    let Some(tool_id) = tool.id else {
        return Ok(st);
    };
    let cands = candidates(tool);
    st.candidates = cands.len() as u64;
    if dry_run {
        st.elapsed_ms = started.elapsed().as_millis();
        return Ok(st);
    }

    let dir = data_root.join("docs");
    std::fs::create_dir_all(&dir)?;

    for c in cands {
        let meta = std::fs::metadata(&c.path).ok();
        let body = extract_text(&c.path);
        let row = DocRow {
            id: 0,
            tool_id: Some(tool_id),
            title: c.title.clone(),
            uri: c.path.display().to_string(),
            kind: c.kind.to_string(),
            lang: None,
            bytes: meta.as_ref().map(|m| m.len() as i64),
            mtime: meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            summary: None,
            summary_src: None,
            last_open: None,
        };
        let text = body.clone().unwrap_or_default();
        let id = store.upsert_doc(row, text.clone())?;
        st.indexed += 1;
        if body.is_some() {
            std::fs::write(doc_text_path(data_root, id), &text)?;
            st.text_docs += 1;
        } else {
            st.skipped += 1;
        }
    }
    st.elapsed_ms = started.elapsed().as_millis();
    Ok(st)
}

/// 抓 `--help` 输出存成文档（CLI 工具最有用的"文档"）
pub fn index_help_text(store: &Store, data_root: &Path, tool: &Tool) -> Result<Option<i64>> {
    let Some(exe) = tool.path.as_deref() else {
        return Ok(None);
    };
    if !Path::new(exe).is_file() {
        return Ok(None);
    }
    // 先试 --help，拿不到再试 -h
    let out =
        run_with_timeout(exe, &["--help"], 3000).or_else(|| run_with_timeout(exe, &["-h"], 3000));
    let Some(out) = out else {
        return Ok(None);
    };
    let out = out.trim();
    if out.len() < 16 {
        return Ok(None); // 太短的多半是"不支持该参数"
    }
    let text: String = out.chars().take(MAX_HELP).collect();
    let tool_id = tool.id.unwrap_or(0);
    let row = DocRow {
        id: 0,
        tool_id: Some(tool_id),
        title: format!("{} --help", tool.name),
        uri: format!("help://{}", tool.uid),
        kind: "help".to_string(),
        lang: None,
        bytes: Some(text.len() as i64),
        mtime: Some(toolkit_platform::now_ms()),
        summary: None,
        summary_src: None,
        last_open: None,
    };
    let id = store.upsert_doc(row, text.clone())?;
    let dir = data_root.join("docs");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(doc_text_path(data_root, id), &text)?;
    Ok(Some(id))
}

/// 带超时地跑命令并抓输出（有的 CLI 会等 stdin，不设超时会卡死）
fn run_with_timeout(exe: &str, args: &[&str], ms: u64) -> Option<String> {
    use std::process::Stdio;
    let mut child = std::process::Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
    let out = child.wait_with_output().ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&out.stderr).to_string();
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit_platform::portable::{DataDir, Mode};

    fn open_store(dir: &Path) -> Store {
        let data = DataDir {
            root: dir.to_path_buf(),
            mode: Mode::Overridden,
            reason: "test".into(),
        };
        Store::open(&data).expect("开库")
    }

    fn tool_at(exe: &Path) -> Tool {
        let mut t = Tool::from_path(exe, 1_800_000_000_000).unwrap();
        t.name = "demo".into();
        t
    }

    #[test]
    fn finds_readme_and_manual() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("app.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("README.md"), b"# hi").unwrap();
        std::fs::write(dir.join("guide.txt"), b"guide").unwrap();
        std::fs::write(dir.join("manual.pdf"), b"%PDF").unwrap();
        std::fs::write(dir.join("unrelated.dll"), b"x").unwrap();

        let t = tool_at(&dir.join("app.exe"));
        let c = candidates(&t);
        assert!(c
            .iter()
            .any(|x| x.title == "README.md" && x.kind == "readme"));
        assert!(c.iter().any(|x| x.title == "guide.txt"));
        assert!(c.iter().any(|x| x.title == "manual.pdf" && x.kind == "pdf"));
        assert!(!c.iter().any(|x| x.title == "unrelated.dll"));
    }

    #[test]
    fn extracts_markdown_and_html() {
        let tmp = tempfile::tempdir().unwrap();
        let md = tmp.path().join("a.md");
        std::fs::write(&md, "# 标题\n内容").unwrap();
        let text = extract_text(&md).unwrap();
        assert!(text.contains("标题"));

        let html = tmp.path().join("b.html");
        std::fs::write(
            &html,
            "<html><style>x{}</style><body><h1>Title</h1><p>Hello &amp; bye</p><script>var x=1;</script></body></html>",
        )
        .unwrap();
        let t = extract_text(&html).unwrap();
        assert!(t.contains("Title"), "{t}");
        assert!(t.contains("Hello & bye"), "{t}");
        assert!(!t.contains("var x"), "script 内容要去掉: {t}");
    }

    #[test]
    fn skips_binary_and_pdf() {
        let tmp = tempfile::tempdir().unwrap();
        // 含 NUL 的二进制
        let bin = tmp.path().join("x.bin");
        std::fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
        assert!(extract_text(&bin).is_none());

        // 关键用例："假 PDF" 内容是纯 ASCII，也必须按扩展名拒绝，
        // 否则会把二进制当正文索引进 FTS
        let fake_pdf = tmp.path().join("manual.pdf");
        std::fs::write(&fake_pdf, b"%PDF-1.4 fake but ascii").unwrap();
        assert!(extract_text(&fake_pdf).is_none(), "pdf 必须按扩展名跳过");

        let chm = tmp.path().join("help.chm");
        std::fs::write(&chm, b"ITSFAKE").unwrap();
        assert!(extract_text(&chm).is_none());
    }

    #[test]
    fn indexing_is_deduped_and_searchable() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let dir = tmp.path().join("app");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("README.md"), "这是一个解压工具的说明文档").unwrap();

        let mut t = tool_at(&dir.join("app.exe"));
        store.upsert_one(t.clone()).unwrap();
        t = store.get_by_path_key(&t.path_key).unwrap().unwrap();

        let st = index_tool_docs(&store, tmp.path(), &t, false).unwrap();
        assert_eq!(st.indexed, 1);
        assert_eq!(st.text_docs, 1);
        assert_eq!(store.count_docs().unwrap(), 1);

        // 再跑一次不该产生第二条（tool_id + uri 唯一）
        index_tool_docs(&store, tmp.path(), &t, false).unwrap();
        assert_eq!(store.count_docs().unwrap(), 1);

        // 中文能搜到
        let q = toolkit_core::query::parse("解压");
        let hits = store.search_docs(&q).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tool_name, "demo");

        // 正文可回读（供片段展示）
        let text = read_doc_text(tmp.path(), hits[0].doc_id).unwrap();
        assert!(text.contains("解压"));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let dir = tmp.path().join("a");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("README.txt"), "doc").unwrap();
        let mut t = tool_at(&dir.join("a.exe"));
        store.upsert_one(t.clone()).unwrap();
        t = store.get_by_path_key(&t.path_key).unwrap().unwrap();

        let st = index_tool_docs(&store, tmp.path(), &t, true).unwrap();
        assert_eq!(st.candidates, 1);
        assert_eq!(st.indexed, 0);
        assert_eq!(store.count_docs().unwrap(), 0);
    }
}
