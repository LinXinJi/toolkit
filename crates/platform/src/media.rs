//! 存储介质自适应。
//!
//! 为什么必须做：便携版一定会被放在 U 盘上。WAL 依赖 `-shm` 共享内存文件，
//! 在 FAT32/exFAT 上要么不支持、要么拔盘/换机后残留导致库损坏。
//! 因此 journal 模式按介质一次决定，并写进 meta 表留痕。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsKind {
    Ntfs,
    Refs,
    Fat32,
    Exfat,
    Apfs,
    Ext4,
    Network,
    Unknown,
}

impl FsKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FsKind::Ntfs => "NTFS",
            FsKind::Refs => "ReFS",
            FsKind::Fat32 => "FAT32",
            FsKind::Exfat => "exFAT",
            FsKind::Apfs => "APFS",
            FsKind::Ext4 => "EXT4",
            FsKind::Network => "NETWORK",
            FsKind::Unknown => "UNKNOWN",
        }
    }

    fn parse(name: &str) -> FsKind {
        let n = name.trim().to_ascii_uppercase();
        match n.as_str() {
            "NTFS" => FsKind::Ntfs,
            "REFS" => FsKind::Refs,
            "FAT32" | "FAT" | "FAT16" => FsKind::Fat32,
            "EXFAT" => FsKind::Exfat,
            "APFS" | "HFS" => FsKind::Apfs,
            "EXT4" | "EXT3" | "EXT2" | "XFS" | "BTRFS" => FsKind::Ext4,
            _ if n.starts_with("CDFS") || n.starts_with("UDF") => FsKind::Unknown,
            _ => FsKind::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Remote,
    Ram,
    Unknown,
}

impl DriveKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DriveKind::Fixed => "fixed",
            DriveKind::Removable => "removable",
            DriveKind::Remote => "remote",
            DriveKind::Ram => "ram",
            DriveKind::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Journal {
    Wal,
    Truncate,
}

impl Journal {
    pub fn as_str(self) -> &'static str {
        match self {
            Journal::Wal => "WAL",
            Journal::Truncate => "TRUNCATE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MediaProfile {
    pub fs: FsKind,
    pub drive: DriveKind,
    pub journal: Journal,
    /// `NORMAL` / `FULL`
    pub synchronous: &'static str,
    /// 单事务批量条数（写吞吐 vs 掉电安全）
    pub batch_size: usize,
    /// 卷序列号（十六进制），盘符漂移重定位用
    pub volume_id: Option<String>,
    pub probe_path: String,
    /// 需要提示用户的注意项
    pub warning: Option<String>,
}

impl MediaProfile {
    /// 按路径所在卷探测。路径可以还不存在（取存在的最近祖先目录）。
    pub fn detect(path: &Path) -> MediaProfile {
        let anchor = existing_anchor(path);
        #[cfg(windows)]
        {
            detect_windows(&anchor)
        }
        #[cfg(not(windows))]
        {
            detect_unix(&anchor)
        }
    }

    /// 给 writer/reader 连接用的 PRAGMA 语句（journal 需在写连接上执行并留痕）
    pub fn pragmas(&self) -> Vec<String> {
        vec![
            format!("PRAGMA journal_mode={};", self.journal.as_str()),
            format!("PRAGMA synchronous={};", self.synchronous),
            "PRAGMA foreign_keys=ON;".to_string(),
            "PRAGMA busy_timeout=5000;".to_string(),
            "PRAGMA cache_size=-32000;".to_string(),
            "PRAGMA mmap_size=268435456;".to_string(),
            "PRAGMA temp_store=MEMORY;".to_string(),
        ]
    }

    /// 只读连接用（不动 journal_mode）
    pub fn read_pragmas(&self) -> Vec<String> {
        vec![
            "PRAGMA foreign_keys=ON;".to_string(),
            "PRAGMA busy_timeout=5000;".to_string(),
            "PRAGMA cache_size=-16000;".to_string(),
            "PRAGMA mmap_size=268435456;".to_string(),
            "PRAGMA query_only=ON;".to_string(),
        ]
    }

    pub fn describe(&self) -> String {
        format!(
            "fs={} drive={} journal={} sync={} batch={}{}",
            self.fs.as_str(),
            self.drive.as_str(),
            self.journal.as_str(),
            self.synchronous,
            self.batch_size,
            self.warning
                .as_deref()
                .map(|w| format!(" warn={w}"))
                .unwrap_or_default()
        )
    }

    /// 可移动/网络介质启动时做一次快速完整性检查（廉价保险）
    pub fn needs_quick_check(&self) -> bool {
        matches!(self.drive, DriveKind::Removable | DriveKind::Remote)
    }
}

fn existing_anchor(path: &Path) -> std::path::PathBuf {
    let mut p = path.to_path_buf();
    loop {
        if p.exists() {
            return p;
        }
        match p.parent() {
            Some(parent) if parent != p => p = parent.to_path_buf(),
            _ => return path.to_path_buf(),
        }
    }
}

#[cfg(windows)]
mod win {
    // 直接 FFI，不引入 windows crate（省依赖、避免版本漂移）
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationW(
            root: *const u16,
            volume_name: *mut u16,
            volume_name_len: u32,
            serial: *mut u32,
            max_component_len: *mut u32,
            fs_flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }

    pub const DRIVE_REMOVABLE: u32 = 2;
    pub const DRIVE_FIXED: u32 = 3;
    pub const DRIVE_REMOTE: u32 = 4;
    pub const DRIVE_RAMDISK: u32 = 6;

    pub fn drive_type(root_wide: &[u16]) -> u32 {
        unsafe { GetDriveTypeW(root_wide.as_ptr()) }
    }

    /// 返回 (卷序列号, 文件系统名)
    pub fn volume_info(root_wide: &[u16]) -> Option<(u32, String)> {
        let mut serial: u32 = 0;
        let mut fs_buf = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                root_wide.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_buf.as_mut_ptr(),
                fs_buf.len() as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let len = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
        Some((serial, String::from_utf16_lossy(&fs_buf[..len])))
    }
}

#[cfg(windows)]
fn detect_windows(path: &Path) -> MediaProfile {
    use std::path::Component;

    // UNC 路径（\\server\share）直接判网络
    let mut comps = path.components();
    let root = match comps.next() {
        Some(Component::Prefix(p)) => {
            let mut s = p.as_os_str().to_string_lossy().to_string();
            if !s.ends_with('\\') {
                s.push('\\');
            }
            s
        }
        _ => {
            return unknown_profile(path, Some("无法确定卷（相对路径？）".to_string()));
        }
    };
    if path.to_string_lossy().starts_with(r"\\") && !root.contains(':') {
        return MediaProfile {
            fs: FsKind::Network,
            drive: DriveKind::Remote,
            journal: Journal::Truncate,
            synchronous: "NORMAL",
            batch_size: 200,
            volume_id: None,
            probe_path: path.display().to_string(),
            warning: Some("网络路径：数据库放这里会明显变慢，建议本地库 + 定期导出".to_string()),
        };
    }

    let mut wide: Vec<u16> = root.encode_utf16().collect();
    wide.push(0);

    let dtype = win::drive_type(&wide);
    let drive = match dtype {
        win::DRIVE_REMOVABLE => DriveKind::Removable,
        win::DRIVE_FIXED => DriveKind::Fixed,
        win::DRIVE_REMOTE => DriveKind::Remote,
        win::DRIVE_RAMDISK => DriveKind::Ram,
        _ => DriveKind::Unknown,
    };

    let (serial, fs_name) = match win::volume_info(&wide) {
        Some((s, n)) => (Some(s), n),
        None => (None, String::new()),
    };
    let mut fs = FsKind::parse(&fs_name);
    if drive == DriveKind::Remote {
        fs = FsKind::Network;
    }

    let (journal, sync, batch, warning) = match (drive, fs) {
        (DriveKind::Remote, _) => (
            Journal::Truncate,
            "NORMAL",
            200,
            Some("网络路径：建议把库放本地，用导出/导入同步".to_string()),
        ),
        (_, FsKind::Fat32 | FsKind::Exfat) => (
            Journal::Truncate,
            "FULL",
            100,
            Some("FAT32/exFAT 不支持 WAL：已降级为 TRUNCATE + 全同步写入".to_string()),
        ),
        // 可移动介质即使是 NTFS 也用 TRUNCATE：拔盘不会留下 -shm 脏状态
        (DriveKind::Removable, _) => (
            Journal::Truncate,
            "FULL",
            200,
            Some("可移动介质：为保证跨机拔插安全已降级为 TRUNCATE".to_string()),
        ),
        _ if matches!(fs, FsKind::Ntfs | FsKind::Refs) => (Journal::Wal, "NORMAL", 500, None),
        _ => (
            Journal::Truncate,
            "FULL",
            200,
            Some(format!(
                "未知文件系统 {fs_name:?}：保守使用 TRUNCATE + 全同步"
            )),
        ),
    };

    MediaProfile {
        fs,
        drive,
        journal,
        synchronous: sync,
        batch_size: batch,
        volume_id: serial.map(|s| format!("{s:08X}")),
        probe_path: path.display().to_string(),
        warning,
    }
}

#[cfg(not(windows))]
fn detect_unix(path: &Path) -> MediaProfile {
    // WSL 里访问 /mnt/* 实际落在 NTFS/DrvFs 上；Linux 原生路径按本地盘处理
    let s = path.to_string_lossy();
    if s.starts_with("/mnt/") {
        return MediaProfile {
            fs: FsKind::Ntfs,
            drive: DriveKind::Fixed,
            journal: Journal::Wal,
            synchronous: "NORMAL",
            batch_size: 500,
            volume_id: None,
            probe_path: s.to_string(),
            warning: Some("路径经 WSL DrvFs 访问 Windows 卷：性能低于原生".to_string()),
        };
    }
    MediaProfile {
        fs: FsKind::Ext4,
        drive: DriveKind::Unknown,
        journal: Journal::Wal,
        synchronous: "NORMAL",
        batch_size: 500,
        volume_id: None,
        probe_path: s.to_string(),
        warning: None,
    }
}

fn unknown_profile(path: &Path, warning: Option<String>) -> MediaProfile {
    MediaProfile {
        fs: FsKind::Unknown,
        drive: DriveKind::Unknown,
        journal: Journal::Truncate,
        synchronous: "FULL",
        batch_size: 200,
        volume_id: None,
        probe_path: path.display().to_string(),
        warning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_name_parse() {
        assert_eq!(FsKind::parse("NTFS"), FsKind::Ntfs);
        assert_eq!(FsKind::parse("exfat"), FsKind::Exfat);
        assert_eq!(FsKind::parse("FAT32"), FsKind::Fat32);
        assert_eq!(FsKind::parse("ReFS"), FsKind::Refs);
        assert_eq!(FsKind::parse("weird"), FsKind::Unknown);
    }

    #[test]
    fn detect_on_temp_dir_gives_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let p = MediaProfile::detect(tmp.path());
        assert!(
            matches!(p.journal, Journal::Wal),
            "本地盘应为 WAL: {}",
            p.describe()
        );
        assert!(p.batch_size >= 100);
        assert!(p.pragmas().iter().any(|s| s.contains("journal_mode")));
    }

    #[test]
    fn detect_nonexistent_path_uses_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let p = MediaProfile::detect(&tmp.path().join("a/b/c/toolkit.db"));
        assert!(matches!(p.journal, Journal::Wal));
    }
}
