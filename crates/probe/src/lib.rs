//! PE 静态探测：架构 / GUI-CLI / 版本 / 厂商，**只读必要字节，绝不加载镜像**。
//!
//! 性能设计（见 docs/01 §6.2）：
//! * 只读文件头 64KB 做一次 IO，头之后的资源段按需 seek 读
//! * 唯一例外是全文件哈希；默认只哈希前 64KB（`head_hash`），足够做去重
//! * 任何解析失败都返回 `None`/默认值，绝不 panic —— 扫描器要能跳过任意脏文件

pub mod lnk;
pub mod pe;
pub mod version;

use std::path::Path;

use pe::{Headers, PeView};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProbeResult {
    pub is_pe: bool,
    /// x86 / x64 / arm64 / arm
    pub arch: Option<String>,
    /// gui / console（决定启动时要不要挂终端）
    pub subsystem: Option<String>,
    /// PE32 / PE32+（x86 的 PE32+ 说明是"anycpu"类不常见组合）
    pub pe_kind: Option<String>,
    pub version: Option<String>,
    pub version_raw: Option<String>,
    pub product_name: Option<String>,
    pub file_desc: Option<String>,
    pub company: Option<String>,
    pub original_filename: Option<String>,
    /// 前 64KB 的 blake3，用于识别"同一个程序被装了多份"
    pub head_hash: Option<String>,
    /// 有无 Authenticode 签名（只看证书表存在性，不做验签）
    pub signed: bool,
    pub bytes: u64,
    pub mtime: i64,
}

/// 探测一个文件。非 PE（脚本、快捷方式）也可调用：只会填 size/mtime/head_hash。
pub fn probe(path: &Path) -> std::io::Result<ProbeResult> {
    let mut view = PeView::open(path)?;
    let mut out = ProbeResult {
        bytes: view.len,
        mtime: view.mtime,
        head_hash: Some(view.head_hash()),
        ..Default::default()
    };

    let headers: Headers = match pe::parse_headers(&view.head) {
        Some(h) => h,
        None => return Ok(out), // 不是 PE
    };

    out.is_pe = true;
    out.arch = Some(headers.arch().to_string());
    out.subsystem = Some(headers.subsystem().to_string());
    out.pe_kind = Some(headers.pe_kind.to_string());
    out.signed = headers.has_certificate;

    if let Some(vi) = version::read_version_info(&mut view, &headers) {
        out.version_raw = vi
            .file_version
            .clone()
            .or_else(|| vi.product_version.clone());
        out.version = normalize_version(out.version_raw.as_deref());
        out.product_name = vi.product_name;
        out.file_desc = vi.file_desc;
        out.company = vi.company;
        out.original_filename = vi.original_filename;
    }

    Ok(out)
}

/// PE 版本字符串清洗：去掉尾部 `.0`、噪声后缀
pub fn normalize_version(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    // 常见形式： "1.2.3.4"、"1.2.3"、"v1.2.3"、"1.2.3.4 (abc123)"
    let core: String = s
        .trim_start_matches(['v', 'V'])
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let core = core.trim_end_matches('.').to_string();
    if core.is_empty() {
        return Some(s.to_string());
    }
    // 1.2.3.0 → 1.2.3（保留至少 3 段）
    let mut parts: Vec<&str> = core.split('.').collect();
    while parts.len() > 3 && parts.last().is_some_and(|p| *p == "0") {
        parts.pop();
    }
    Some(parts.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_normalization() {
        assert_eq!(normalize_version(Some("1.2.3.0")), Some("1.2.3".into()));
        assert_eq!(normalize_version(Some("1.2.3.4")), Some("1.2.3.4".into()));
        assert_eq!(normalize_version(Some("v24.08")), Some("24.08".into()));
        assert_eq!(
            normalize_version(Some("1.2.3.4 (x64)")),
            Some("1.2.3.4".into())
        );
        assert_eq!(normalize_version(Some("   ")), None);
        assert_eq!(normalize_version(None), None);
        // 纯文字版本号不要被清洗掉
        assert_eq!(normalize_version(Some("beta")), Some("beta".into()));
    }
}
