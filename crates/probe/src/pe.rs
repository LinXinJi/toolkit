//! PE 头解析。只依赖 std + blake3。
//!
//! 布局速查（x64）：
//! ```text
//! 0x00  IMAGE_DOS_HEADER  e_magic="MZ"  e_lfanew@0x3C
//! e_lfanew  "PE\0\0" + COFF(20B) + OptionalHeader
//!   COFF:   Machine@0x00  NumberOfSections@0x02  SizeOfOptionalHeader@0x10
//!   Opt:    Magic@0x00 (0x10b=PE32 / 0x20b=PE32+)  Subsystem@0x44
//!           DataDirectory@0x60 (PE32) / 0x70 (PE32+)，每项 8B
//!           [2]=资源表RVA  [4]=证书表(含 Authenticode 签名)
//! +SizeOfOptionalHeader  节表，每节 40B
//! ```

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 只读的头部长度。绝大多数 exe 的节表都落在这里面。
pub const HEAD_LEN: usize = 64 * 1024;

pub(crate) fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

pub(crate) fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[derive(Debug, Clone)]
pub struct Section {
    pub va: u32,
    pub vsize: u32,
    pub raw_size: u32,
    pub raw_ptr: u32,
}

#[derive(Debug, Clone)]
pub struct Headers {
    pub machine: u16,
    pub pe_kind: &'static str,
    pub subsystem_raw: u16,
    pub sections: Vec<Section>,
    pub resource_rva: u32,
    /// 证书表非空 → 存在 Authenticode 签名（不做验签，验签很贵且要证书链）
    pub has_certificate: bool,
}

impl Headers {
    pub fn arch(&self) -> &'static str {
        match self.machine {
            0x014c => "x86",
            0x8664 => "x64",
            0xaa64 => "arm64",
            0x01c0 | 0x01c4 => "arm",
            0x0200 => "ia64",
            _ => "unknown",
        }
    }

    pub fn subsystem(&self) -> &'static str {
        match self.subsystem_raw {
            2 => "gui",
            3 => "console",
            _ => "other",
        }
    }

    /// RVA → 文件偏移。落在哪一节就按那一节换算。
    pub fn rva_to_off(&self, rva: u32) -> Option<u64> {
        for s in &self.sections {
            let span = s.vsize.max(s.raw_size);
            if rva >= s.va && (rva as u64) < s.va as u64 + span as u64 {
                let delta = (rva - s.va) as u64;
                let off = s.raw_ptr as u64 + delta;
                // 头部没数据（如 .bss）时直接放弃，别读到别的节里去
                if delta < s.raw_size as u64 {
                    return Some(off);
                }
                return None;
            }
        }
        None
    }
}

/// 打开文件并读入头部。头之后再按需 seek。
pub struct PeView {
    pub head: Vec<u8>,
    pub len: u64,
    pub mtime: i64,
    file: File,
}

impl PeView {
    pub fn open(path: &Path) -> std::io::Result<PeView> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let len = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let want = (HEAD_LEN as u64).min(len) as usize;
        let mut head = vec![0u8; want];
        if want > 0 {
            file.read_exact(&mut head)?;
        }
        Ok(PeView {
            head,
            len,
            mtime,
            file,
        })
    }

    /// 头部指纹（128 bit）。用于识别"同一个程序被装了多份"。
    pub fn head_hash(&self) -> String {
        blake3::hash(&self.head).to_hex()[..32].to_string()
    }

    pub fn read_at(&mut self, off: u64, len: usize) -> std::io::Result<Vec<u8>> {
        if off.saturating_add(len as u64) > self.len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "读取越界",
            ));
        }
        if off.saturating_add(len as u64) <= self.head.len() as u64 {
            let s = off as usize;
            return Ok(self.head[s..s + len].to_vec());
        }
        self.file.seek(SeekFrom::Start(off))?;
        let mut buf = vec![0u8; len];
        self.file.read_exact(&mut buf)?;
        Ok(buf)
    }
}

/// 是否是 PE 映射文件的头（只看 MZ + e_lfanew 指向 PE 签名）
pub fn is_pe(head: &[u8]) -> bool {
    parse_headers(head).is_some()
}

pub fn parse_headers(head: &[u8]) -> Option<Headers> {
    if head.len() < 0x40 || &head[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32_at(head, 0x3C)? as usize;
    if pe_off.checked_add(24)? > head.len() {
        return None;
    }
    if &head[pe_off..pe_off + 4] != b"PE\0\0" {
        return None;
    }

    let coff = pe_off + 4;
    let machine = u16_at(head, coff)?;
    let n_sections = u16_at(head, coff + 2)? as usize;
    let opt_size = u16_at(head, coff + 16)? as usize;
    let opt = coff + 20;

    let magic = u16_at(head, opt)?;
    let pe_kind = match magic {
        0x10b => "PE32",
        0x20b => "PE32+",
        _ => return None,
    };
    let subsystem_raw = u16_at(head, opt + 68)?;

    let dd_off = if pe_kind == "PE32" {
        opt + 96
    } else {
        opt + 112
    };
    let resource_rva = u32_at(head, dd_off + 2 * 8).unwrap_or(0);
    let cert_size = u32_at(head, dd_off + 4 * 8 + 4).unwrap_or(0);

    let sec_off = opt + opt_size;
    let mut sections = Vec::with_capacity(n_sections);
    for i in 0..n_sections {
        let s = sec_off + i * 40;
        sections.push(Section {
            vsize: u32_at(head, s + 8)?,
            va: u32_at(head, s + 12)?,
            raw_size: u32_at(head, s + 16)?,
            raw_ptr: u32_at(head, s + 20)?,
        });
    }

    Some(Headers {
        machine,
        pe_kind,
        subsystem_raw,
        sections,
        resource_rva,
        has_certificate: cert_size > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个最小合法 PE32+（x64 / console / 一个 .rsrc 节）
    pub fn fake_pe() -> Vec<u8> {
        let mut b = vec![0u8; 0x600];
        b[0..2].copy_from_slice(b"MZ");
        let pe = 0x40usize;
        b[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        b[pe..pe + 4].copy_from_slice(b"PE\0\0");

        let coff = pe + 4;
        b[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // x64
        b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        b[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes()); // opt size 240

        let opt = coff + 20;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes()); // PE32+
        b[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // console
        let dd = opt + 112;
        b[dd + 2 * 8..dd + 2 * 8 + 4].copy_from_slice(&0x1000u32.to_le_bytes()); // 资源表 RVA
        b[dd + 4 * 8 + 4..dd + 4 * 8 + 8].copy_from_slice(&0u32.to_le_bytes()); // 无证书

        let sec = opt + 0xF0;
        b[sec..sec + 5].copy_from_slice(b".rsrc");
        b[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // vsize
        b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // va
        b[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // raw_size
        b[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes()); // raw_ptr
        b
    }

    #[test]
    fn parses_minimal_pe() {
        let h = parse_headers(&fake_pe()).expect("应识别为 PE");
        assert_eq!(h.arch(), "x64");
        assert_eq!(h.subsystem(), "console");
        assert_eq!(h.pe_kind, "PE32+");
        assert_eq!(h.resource_rva, 0x1000);
        assert!(!h.has_certificate);
        assert_eq!(h.rva_to_off(0x1000), Some(0x400));
        assert_eq!(h.rva_to_off(0x1100), Some(0x500));
    }

    #[test]
    fn rejects_non_pe() {
        assert!(parse_headers(b"#!/bin/sh\necho hi\n").is_none());
        assert!(parse_headers(b"MZ").is_none());
        let mut b = fake_pe();
        b[0x40] = b'X'; // 破坏 PE 签名
        assert!(parse_headers(&b).is_none());
    }

    #[test]
    fn rva_outside_section_is_none() {
        let h = parse_headers(&fake_pe()).unwrap();
        assert_eq!(h.rva_to_off(0x9000), None);
    }

    #[test]
    fn view_reads_across_head_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        let payload = vec![7u8; HEAD_LEN + 512];
        std::fs::write(&p, &payload).unwrap();
        let mut v = PeView::open(&p).unwrap();
        assert_eq!(v.len as usize, payload.len());
        let tail = v.read_at((HEAD_LEN - 16) as u64, 32).unwrap();
        assert_eq!(tail.len(), 32);
        assert!(tail.iter().all(|b| *b == 7));
        // 越界必须报错而不是 panic
        assert!(v.read_at((HEAD_LEN + 500) as u64, 64).is_err());
    }
}
