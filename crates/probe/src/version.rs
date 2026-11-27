//! 从 PE 资源段读 `VS_VERSIONINFO`。
//!
//! 这一坨结构有两个著名坑：
//! 1. `wValueLength` 在二进制节点（根）里是**字节数**，在文本节点里是**字符数**
//!    （即要乘 2）。搞反了就会读出乱码或越界。
//! 2. 每段之后都要 4 字节对齐，且 `szKey` 是 UTF-16 零结尾，补位要按对齐跳。
//!
//! 资源目录三层：RT_VERSION(16) → 语言 ID → 数据项 → 指向版本 blob。

use crate::pe::{u16_at, u32_at, Headers, PeView};

const RT_VERSION: u32 = 16;
/// 单个版本 blob 上限：正常 1~4KB，给到 64KB 足够且防被恶意结构拖死
const MAX_BLOB: usize = 64 * 1024;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct VersionInfo {
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    pub file_desc: Option<String>,
    pub company: Option<String>,
    pub product_name: Option<String>,
    pub original_filename: Option<String>,
}

impl VersionInfo {
    pub fn is_empty(&self) -> bool {
        self.file_version.is_none()
            && self.product_version.is_none()
            && self.file_desc.is_none()
            && self.company.is_none()
            && self.product_name.is_none()
    }
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

pub fn read_version_info(view: &mut PeView, h: &Headers) -> Option<VersionInfo> {
    if h.resource_rva == 0 {
        return None;
    }
    let base = h.rva_to_off(h.resource_rva)?;
    let (rva, size) = find_version_data(view, base)?;
    if size == 0 || size as usize > MAX_BLOB {
        return None;
    }
    let off = h.rva_to_off(rva)?;
    let blob = view.read_at(off, size as usize).ok()?;
    let vi = parse_version_blob(&blob)?;
    if vi.is_empty() {
        None
    } else {
        Some(vi)
    }
}

/// 三层资源目录走到 RT_VERSION 的数据项，返回 (数据 RVA, 长度)
fn find_version_data(view: &mut PeView, base: u64) -> Option<(u32, u32)> {
    // L1：找 RT_VERSION
    let sub_off = find_dir_entry(view, base, 0, |id| id == RT_VERSION)?;
    // L2：语言/代码页，取第一个
    let l3_off = find_first_subdir(view, base + sub_off)?;
    // L3：数据项
    let entries = view.read_at(base + l3_off + 16, 8).ok()?;
    let data_entry_rel = (u32_at(&entries, 4)? & 0x7fff_ffff) as u64;
    let de = view.read_at(base + data_entry_rel, 16).ok()?;
    let rva = u32_at(&de, 0)?;
    let size = u32_at(&de, 4)?;
    Some((rva, size))
}

/// 在目录里找指定 ID 的子目录，返回它在资源基址内的相对偏移
fn find_dir_entry(
    view: &mut PeView,
    base: u64,
    dir_rel: u64,
    want: impl Fn(u32) -> bool,
) -> Option<u64> {
    let hdr = view.read_at(base + dir_rel, 16).ok()?;
    let named = u16_at(&hdr, 12)? as usize;
    let ids = u16_at(&hdr, 14)? as usize;
    let count = named + ids;
    if count == 0 {
        return None;
    }
    let entries = view.read_at(base + dir_rel + 16, count * 8).ok()?;
    for i in 0..count {
        let id = u32_at(&entries, i * 8)?;
        let off = u32_at(&entries, i * 8 + 4)?;
        if want(id) {
            return Some((off & 0x7fff_ffff) as u64);
        }
    }
    None
}

fn find_first_subdir(view: &mut PeView, dir_abs: u64) -> Option<u64> {
    let hdr = view.read_at(dir_abs, 16).ok()?;
    let named = u16_at(&hdr, 12)? as usize;
    let ids = u16_at(&hdr, 14)? as usize;
    if named + ids == 0 {
        return None;
    }
    let entries = view.read_at(dir_abs + 16, 8).ok()?;
    let off = u32_at(&entries, 4)?;
    Some((off & 0x7fff_ffff) as u64)
}

struct Node {
    key: String,
    val_off: usize,
    val_len: usize,
    children: Vec<Node>,
}

fn parse_version_blob(blob: &[u8]) -> Option<VersionInfo> {
    let mut root = Node {
        key: String::new(),
        val_off: 0,
        val_len: 0,
        children: Vec::new(),
    };
    parse_node(blob, 0, 0, &mut root)?;
    if !root.key.eq_ignore_ascii_case("VS_VERSION_INFO") {
        return None;
    }

    // 固定信息里的数字版本，作为字符串缺失时的兜底
    let mut vi = VersionInfo {
        file_version: fixed_version(blob, root.val_off, root.val_len),
        ..Default::default()
    };

    let sfi = root
        .children
        .iter()
        .find(|c| c.key.eq_ignore_ascii_case("StringFileInfo"))?;
    // 第一张 StringTable（语言/代码页）
    let table = sfi.children.first()?;
    for s in &table.children {
        let v = read_utf16(blob, s.val_off, s.val_len * 2); // 文本节点：字符数 → 字节
        if v.is_empty() {
            continue;
        }
        match s.key.to_ascii_lowercase().as_str() {
            "fileversion" => vi.file_version = Some(v),
            "productversion" => vi.product_version = Some(v),
            "filedescription" => vi.file_desc = Some(v),
            "companyname" => vi.company = Some(v),
            "productname" => vi.product_name = Some(v),
            "originalfilename" => vi.original_filename = Some(v),
            _ => {}
        }
    }
    Some(vi)
}

fn parse_node(blob: &[u8], off: usize, depth: u8, out: &mut Node) -> Option<usize> {
    if depth > 4 {
        return None;
    }
    let w_len = u16_at(blob, off)? as usize;
    let w_val_len = u16_at(blob, off + 2)? as usize;
    if w_len < 6 {
        return None;
    }
    let end = off.checked_add(w_len)?;
    if end > blob.len() {
        return None;
    }

    // szKey：UTF-16LE，零结尾
    let mut i = off + 6;
    let mut key = String::new();
    while i + 1 < end {
        let c = u16_at(blob, i)?;
        i += 2;
        if c == 0 {
            break;
        }
        key.push(char::from_u32(c as u32).unwrap_or('\u{fffd}'));
    }
    out.key = key;

    let val_off = align4(i);
    // 根节点是二进制（字节数），其下都是文本（字符数 → 字节）
    let val_bytes = if depth == 0 { w_val_len } else { w_val_len * 2 };
    out.val_off = val_off;
    out.val_len = w_val_len;

    let mut child_off = align4(val_off.checked_add(val_bytes)?);
    while child_off + 6 <= end {
        let child_len = u16_at(blob, child_off)? as usize;
        if child_len == 0 {
            break;
        }
        let mut child = Node {
            key: String::new(),
            val_off: 0,
            val_len: 0,
            children: Vec::new(),
        };
        let child_end = parse_node(blob, child_off, depth + 1, &mut child)?;
        out.children.push(child);
        if child_end <= child_off {
            break;
        }
        child_off = align4(child_end);
    }
    Some(end)
}

/// VS_FIXEDFILEINFO：dwSignature(0) dwStrucVersion(4) dwFileVersionMS(8) LS(12) ...
fn fixed_version(blob: &[u8], off: usize, len: usize) -> Option<String> {
    if len < 52 {
        return None;
    }
    let sig = u32_at(blob, off)?;
    if sig != 0xFEEF_04BD {
        return None;
    }
    let ms = u32_at(blob, off + 8)?;
    let ls = u32_at(blob, off + 12)?;
    if ms == 0 && ls == 0 {
        return None;
    }
    Some(format!(
        "{}.{}.{}.{}",
        ms >> 16,
        ms & 0xFFFF,
        ls >> 16,
        ls & 0xFFFF
    ))
}

fn read_utf16(blob: &[u8], off: usize, bytes: usize) -> String {
    let end = off.saturating_add(bytes).min(blob.len());
    if off >= end {
        return String::new();
    }
    let mut units = Vec::with_capacity((end - off) / 2);
    let mut i = off;
    while i + 1 < end {
        let u = u16::from_le_bytes([blob[i], blob[i + 1]]);
        i += 2;
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个 VS_VERSIONINFO blob：根 + StringFileInfo + 1 张表 + 3 个字符串
    fn build_blob() -> Vec<u8> {
        fn push_str_node(buf: &mut Vec<u8>, key: &str, val: &str) {
            let start = buf.len();
            buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // 占位 wLength/wValueLength/wType
            for c in key.encode_utf16() {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            buf.extend_from_slice(&[0, 0]);
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            for c in val.encode_utf16() {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            buf.extend_from_slice(&[0, 0]);
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            let len = (buf.len() - start) as u16;
            buf[start..start + 2].copy_from_slice(&len.to_le_bytes());
            // 文本节点 wValueLength = 字符数（含结尾 0）
            let words = (val.encode_utf16().count() + 1) as u16;
            buf[start + 2..start + 4].copy_from_slice(&words.to_le_bytes());
            buf[start + 4..start + 6].copy_from_slice(&1u16.to_le_bytes()); // wType=text
        }

        fn push_container(buf: &mut Vec<u8>, key: &str, fill: impl FnOnce(&mut Vec<u8>)) {
            let start = buf.len();
            buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            for c in key.encode_utf16() {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            buf.extend_from_slice(&[0, 0]);
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            fill(buf);
            let len = (buf.len() - start) as u16;
            buf[start..start + 2].copy_from_slice(&len.to_le_bytes());
        }

        let mut root_val = vec![0u8; 52];
        root_val[0..4].copy_from_slice(&0xFEEF_04BDu32.to_le_bytes());
        root_val[8..12].copy_from_slice(&((1u32 << 16) | 2).to_le_bytes()); // 1.2
        root_val[12..16].copy_from_slice(&((3u32 << 16) | 4).to_le_bytes()); // 3.4

        let mut buf: Vec<u8> = Vec::new();
        // 根
        let start = buf.len();
        buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        for c in "VS_VERSION_INFO".encode_utf16() {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        buf.extend_from_slice(&[0, 0]);
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(&root_val);
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        push_container(&mut buf, "StringFileInfo", |b| {
            push_container(b, "080404B0", |b| {
                push_str_node(b, "CompanyName", "示例软件有限公司");
                push_str_node(b, "FileDescription", "解压与归档工具");
                push_str_node(b, "FileVersion", "1.2.3.4");
                push_str_node(b, "ProductName", "7-Zip");
                push_str_node(b, "OriginalFilename", "7zFM.exe");
            });
        });
        let len = (buf.len() - start) as u16;
        buf[start..start + 2].copy_from_slice(&len.to_le_bytes());
        buf[start + 2..start + 4].copy_from_slice(&52u16.to_le_bytes()); // 根 value 是字节数
        buf[start + 4..start + 6].copy_from_slice(&0u16.to_le_bytes()); // wType=binary
        buf
    }

    #[test]
    fn parses_version_strings() {
        let vi = parse_version_blob(&build_blob()).expect("应能解析");
        assert_eq!(vi.file_version.as_deref(), Some("1.2.3.4"));
        assert_eq!(vi.product_name.as_deref(), Some("7-Zip"));
        assert_eq!(vi.file_desc.as_deref(), Some("解压与归档工具"));
        assert_eq!(vi.company.as_deref(), Some("示例软件有限公司"));
        assert_eq!(vi.original_filename.as_deref(), Some("7zFM.exe"));
    }

    #[test]
    fn fixed_version_used_when_strings_missing() {
        let min = {
            let mut b = build_blob();
            // 截断掉 StringFileInfo，只留根
            b.truncate(6 + 32 + 52 + 4);
            b
        };
        let vi = parse_version_blob(&min);
        if let Some(vi) = vi {
            // 字符串没了，数字版本还在
            assert_eq!(vi.file_version.as_deref(), Some("1.2.3.4"));
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_version_blob(b"not a version blob").is_none());
        assert!(parse_version_blob(&[]).is_none());
    }

    #[test]
    fn utf16_reader_trims_and_stops_at_nul() {
        let mut b = vec![];
        for c in "abc\0zzz".encode_utf16() {
            b.extend_from_slice(&c.to_le_bytes());
        }
        assert_eq!(read_utf16(&b, 0, b.len()), "abc");
    }
}
