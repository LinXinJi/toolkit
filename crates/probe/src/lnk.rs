//! Windows 快捷方式（`.lnk`）解析 —— MS-SHLLINK 二进制格式，不走 COM。
//!
//! 为什么不用 `IShellLink`：
//! * COM 要在调用线程初始化 apartment，CLI/后台线程里很容易踩坑漏掉
//! * 解析器可以纯函数测试（构造字节 → 断言结果），COM 只能靠真实文件
//! * 不引 `windows` crate；整个文件零 `unsafe`
//!
//! 只取我们真正需要的四个字段：目标路径、参数、工作目录、描述。
//! 拿不到目标路径的快捷方式不硬编，交给上层降级（用 `cmd /c start` 启动 .lnk 本身）。

/// ShellLinkHeader 结构
const HEADER_SIZE: usize = 0x4C;

const HAS_LINK_TARGET_ID_LIST: u32 = 0x01;
const HAS_LINK_INFO: u32 = 0x02;
const HAS_NAME: u32 = 0x04;
const HAS_RELATIVE_PATH: u32 = 0x08;
const HAS_WORKING_DIR: u32 = 0x10;
const HAS_ARGUMENTS: u32 = 0x20;
const HAS_ICON_LOCATION: u32 = 0x40;
const IS_UNICODE: u32 = 0x80;

const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x01;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LnkInfo {
    /// 本地目标路径（已拼上 CommonPathSuffix）
    pub target: Option<String>,
    pub arguments: Option<String>,
    pub working_dir: Option<String>,
    pub description: Option<String>,
    pub icon_location: Option<String>,
}

fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// 读 null 结尾的 ANSI 串（按 CP1252/GBK 之类的"字节即字符"近似处理）
fn ansi_z(b: &[u8], off: usize) -> Option<String> {
    let rest = b.get(off..)?;
    let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
    Some(String::from_utf8_lossy(&rest[..end]).to_string())
}

fn utf16_z(b: &[u8], off: usize) -> Option<String> {
    let rest = b.get(off..)?;
    let mut units = Vec::new();
    let mut i = 0;
    while i + 1 < rest.len() {
        let u = u16::from_le_bytes([rest[i], rest[i + 1]]);
        i += 2;
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units))
}

/// StringData 段：2 字节字符数 + 内容（UTF-16 或 ANSI）
fn read_string_data(b: &[u8], off: usize, unicode: bool) -> Option<(String, usize)> {
    let count = rd_u16(b, off)? as usize;
    let start = off + 2;
    if unicode {
        let len = count * 2;
        let bytes = b.get(start..start + len)?;
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some((String::from_utf16_lossy(&units), start + len))
    } else {
        let bytes = b.get(start..start + count)?;
        Some((String::from_utf8_lossy(bytes).to_string(), start + count))
    }
}

/// 解析 `.lnk` 字节。任何结构不对都返回 None，绝不 panic。
pub fn parse(bytes: &[u8]) -> Option<LnkInfo> {
    if bytes.len() < HEADER_SIZE {
        return None;
    }
    if rd_u32(bytes, 0)? != HEADER_SIZE as u32 {
        return None;
    }
    // LinkCLSID 必须是 {00021401-0000-0000-C000-000000000046}
    const CLSID: [u8; 16] = [
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ];
    if bytes.get(4..20)? != CLSID {
        return None;
    }
    let flags = rd_u32(bytes, 20)?;
    let unicode = flags & IS_UNICODE != 0;

    let mut off = HEADER_SIZE;

    // 1) LinkTargetIDList：整段跳过（不解析 shell item，性价比低）
    if flags & HAS_LINK_TARGET_ID_LIST != 0 {
        let id_list_size = rd_u16(bytes, off)? as usize;
        off += 2 + id_list_size;
    }

    let mut info = LnkInfo::default();

    // 2) LinkInfo：拿本地目标路径
    if flags & HAS_LINK_INFO != 0 {
        let size = rd_u32(bytes, off)? as usize;
        let header_size = rd_u32(bytes, off + 4)? as usize;
        let li_flags = rd_u32(bytes, off + 8)?;
        let local_base_off = rd_u32(bytes, off + 16)? as usize;
        let common_suffix_off = rd_u32(bytes, off + 24)? as usize;
        let unicode_base_off = if header_size >= 0x24 {
            rd_u32(bytes, off + 28).map(|v| v as usize)
        } else {
            None
        };
        let unicode_suffix_off = if header_size >= 0x24 {
            rd_u32(bytes, off + 32).map(|v| v as usize)
        } else {
            None
        };

        if li_flags & VOLUME_ID_AND_LOCAL_BASE_PATH != 0 {
            let base = unicode_base_off
                .filter(|v| *v > 0)
                .and_then(|v| utf16_z(bytes, off + v))
                .or_else(|| {
                    if local_base_off > 0 {
                        ansi_z(bytes, off + local_base_off)
                    } else {
                        None
                    }
                });
            let suffix = unicode_suffix_off
                .filter(|v| *v > 0)
                .and_then(|v| utf16_z(bytes, off + v))
                .or_else(|| {
                    if common_suffix_off > 0 {
                        ansi_z(bytes, off + common_suffix_off)
                    } else {
                        None
                    }
                })
                .unwrap_or_default();

            if let Some(base) = base.filter(|s| !s.is_empty()) {
                info.target = Some(format!("{base}{suffix}"));
            }
        }
        off += size;
    }

    // 3) StringData（顺序固定：NAME → RELATIVE_PATH → WORKING_DIR → ARGUMENTS → ICON）
    let next = |off: &mut usize| -> Option<String> {
        let (s, end) = read_string_data(bytes, *off, unicode)?;
        *off = end;
        Some(s)
    };
    if flags & HAS_NAME != 0 {
        info.description = next(&mut off).filter(|s| !s.is_empty());
    }
    if flags & HAS_RELATIVE_PATH != 0 {
        let _ = next(&mut off);
    }
    if flags & HAS_WORKING_DIR != 0 {
        info.working_dir = next(&mut off).filter(|s| !s.is_empty());
    }
    if flags & HAS_ARGUMENTS != 0 {
        info.arguments = next(&mut off).filter(|s| !s.is_empty());
    }
    if flags & HAS_ICON_LOCATION != 0 {
        info.icon_location = next(&mut off).filter(|s| !s.is_empty());
    }

    Some(info)
}

/// 读文件并解析
pub fn parse_file(path: &std::path::Path) -> Option<LnkInfo> {
    let bytes = std::fs::read(path).ok()?;
    parse(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clsid() -> [u8; 16] {
        [
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]
    }

    /// 造一个带 LinkInfo + 全部 StringData 的 UTF-16 快捷方式
    fn build_lnk(target: &str, args: &str, wd: &str, desc: &str) -> Vec<u8> {
        let mut b = vec![0u8; 0]; // 先空，最后填 header
                                  // header 占位
        b.extend_from_slice(&[0u8; HEADER_SIZE]);
        b[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        b[4..20].copy_from_slice(&clsid());

        // LinkInfo（无 IDList）
        let li_start = b.len();
        let unicode_base = target
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let unicode_base_bytes: Vec<u8> =
            unicode_base.iter().flat_map(|u| u.to_le_bytes()).collect();
        let header_size: u32 = 0x24;
        let local_base_off: u32 = header_size;
        let suffix_off: u32 = local_base_off + unicode_base_bytes.len() as u32;
        let li_size: u32 = suffix_off + 2; // 只放个空的 unicode suffix
        b.extend_from_slice(&li_size.to_le_bytes());
        b.extend_from_slice(&header_size.to_le_bytes());
        b.extend_from_slice(&VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // VolumeIDOffset
        b.extend_from_slice(&local_base_off.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // CommonNetworkRelativeLinkOffset
        b.extend_from_slice(&suffix_off.to_le_bytes());
        // header_size >= 0x24 → 两个 Unicode 偏移
        b.extend_from_slice(&local_base_off.to_le_bytes()); // LocalBasePathOffsetUnicode
        b.extend_from_slice(&suffix_off.to_le_bytes()); // CommonPathSuffixOffsetUnicode
        assert_eq!(b.len() - li_start, header_size as usize);
        b.extend_from_slice(&unicode_base_bytes);
        b.extend_from_slice(&[0, 0]); // 空 suffix

        // StringData：NAME / WORKING_DIR / ARGUMENTS
        let mut push_str = |s: &str| {
            let units: Vec<u16> = s.encode_utf16().collect();
            b.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for u in units {
                b.extend_from_slice(&u.to_le_bytes());
            }
        };
        push_str(desc);
        push_str(wd);
        push_str(args);

        // 回填 flags
        let flags = HAS_LINK_INFO | HAS_NAME | HAS_WORKING_DIR | HAS_ARGUMENTS | IS_UNICODE;
        b[20..24].copy_from_slice(&flags.to_le_bytes());
        b
    }

    #[test]
    fn parses_unicode_shortcut() {
        let raw = build_lnk(
            r"C:\Program Files\7-Zip\7zFM.exe",
            r#"/x "D:\a.zip""#,
            r"C:\Program Files\7-Zip",
            "7-Zip 文件管理器",
        );
        let info = parse(&raw).expect("应能解析");
        assert_eq!(
            info.target.as_deref(),
            Some(r"C:\Program Files\7-Zip\7zFM.exe")
        );
        assert_eq!(info.arguments.as_deref(), Some(r#"/x "D:\a.zip""#));
        assert_eq!(info.working_dir.as_deref(), Some(r"C:\Program Files\7-Zip"));
        assert_eq!(info.description.as_deref(), Some("7-Zip 文件管理器"));
    }

    #[test]
    fn rejects_non_lnk() {
        assert!(parse(b"not a shortcut").is_none());
        assert!(parse(&[]).is_none());
        // 头部大小不对
        let mut b = build_lnk(r"C:\a.exe", "", "", "");
        b[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse(&b).is_none());
        // CLSID 被破坏
        let mut b2 = build_lnk(r"C:\a.exe", "", "", "");
        b2[4] = 0xFF;
        assert!(parse(&b2).is_none());
    }

    #[test]
    fn truncated_input_does_not_panic() {
        let raw = build_lnk(r"C:\a.exe", "x", r"C:\", "d");
        for cut in 0..raw.len() {
            let _ = parse(&raw[..cut]);
        }
    }

    #[test]
    fn lnk_without_linkinfo_yields_no_target() {
        // 只有 NAME 段，没有 LinkInfo
        let mut b = vec![0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        b[4..20].copy_from_slice(&clsid());
        let flags = HAS_NAME | IS_UNICODE;
        b[20..24].copy_from_slice(&flags.to_le_bytes());
        let name: Vec<u16> = "Stub".encode_utf16().collect();
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        for u in name {
            b.extend_from_slice(&u.to_le_bytes());
        }
        let info = parse(&b).expect("header 合法就该返回");
        assert!(
            info.target.is_none(),
            "没有 LinkInfo 就该是 None，交给上层降级"
        );
        assert_eq!(info.description.as_deref(), Some("Stub"));
    }
}
