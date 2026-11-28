//! 离线安装包仓：把安装包按 sha256 存在 `data/pkgs/`，换机时无需联网。
//!
//! 三个设计取舍：
//! 1. **文件名就是 sha256**：天然去重，也不怕同名文件互相覆盖
//! 2. 下载用系统自带的 `curl.exe`（Win10 1803+ 起内置），不引 reqwest/openssl 那一坨
//! 3. 校验永远重算哈希（不信 DB 里的字节数），防止半截文件/被替换

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use toolkit_store::{ArtifactRow, Result, Store};

/// `data/` 下的包仓目录名
pub const PKG_DIR: &str = "pkgs";

pub fn pkg_dir(data_root: &Path) -> PathBuf {
    data_root.join(PKG_DIR)
}

pub fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 按扩展名判断安装包类型
pub fn kind_of(p: &Path) -> &'static str {
    match p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("msi") => "msi",
        Some("exe") => "installer",
        Some("zip") | Some("7z") => "zip",
        _ => "other",
    }
}

#[derive(Debug, Clone)]
pub struct StoredArtifact {
    pub row: ArtifactRow,
    pub path: PathBuf,
}

/// 把一个本地文件登记进包仓（复制到 `data/pkgs/<sha256>.<ext>`）
pub fn store_file(
    store: &Store,
    data_root: &Path,
    src: &Path,
    tool_id: Option<i64>,
    url: Option<&str>,
    origin: &str,
) -> Result<StoredArtifact> {
    if !src.is_file() {
        return Err(toolkit_store::Error::Msg(format!(
            "文件不存在：{}",
            src.display()
        )));
    }
    let sha = sha256_file(src)?;
    let ext = src
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let filename = if ext.is_empty() {
        sha.clone()
    } else {
        format!("{sha}.{ext}")
    };

    let dir = pkg_dir(data_root);
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&filename);
    if !dest.is_file() {
        std::fs::copy(src, &dest)?;
    }

    let bytes = std::fs::metadata(&dest)
        .map(|m| m.len() as i64)
        .unwrap_or(0);
    let row = ArtifactRow {
        id: 0,
        sha256: sha.clone(),
        tool_id,
        filename: filename.clone(),
        bytes: Some(bytes),
        kind: Some(kind_of(src).to_string()),
        url: url.map(|s| s.to_string()),
        fetched_at: Some(toolkit_platform::now_ms()),
        origin: Some(origin.to_string()),
    };
    let id = store.add_artifact(row.clone())?;
    Ok(StoredArtifact {
        row: ArtifactRow { id, ..row },
        path: dest,
    })
}

/// 用系统 curl 下载到临时文件，再登记进包仓。
pub fn fetch(store: &Store, data_root: &Path, tool_id: i64, url: &str) -> Result<StoredArtifact> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(toolkit_store::Error::Msg(format!(
            "不是 http(s) 链接：{url}"
        )));
    }
    let dir = pkg_dir(data_root);
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".download-{}", toolkit_platform::now_ms()));
    let ext_guess = url
        .split('?')
        .next()
        .and_then(|u| {
            Path::new(u)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
        })
        .unwrap_or_else(|| "exe".to_string());
    let tmp_file = tmp.with_extension(ext_guess);

    let out = std::process::Command::new("curl")
        .args([
            "-L",
            "--fail",
            "--silent",
            "--show-error",
            "--output",
            &tmp_file.display().to_string(),
            url,
        ])
        .output();

    let out = match out {
        Ok(o) => o,
        Err(e) => {
            return Err(toolkit_store::Error::Msg(format!(
            "调用 curl 失败（{e}）。Windows 10 1803+ 自带 curl，若缺失请手动下载后用 `pkg import`"
        )))
        }
    };
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_file);
        return Err(toolkit_store::Error::Msg(format!(
            "下载失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    let stored = store_file(
        store,
        data_root,
        &tmp_file,
        Some(tool_id),
        Some(url),
        "download",
    );
    let _ = std::fs::remove_file(&tmp_file);
    stored
}

/// 找某个工具已缓存的安装包（并确认文件真的还在）
pub fn find_for_tool(
    store: &Store,
    data_root: &Path,
    tool_id: i64,
) -> Result<Option<StoredArtifact>> {
    let Some(row) = store.artifact_for_tool(tool_id)? else {
        return Ok(None);
    };
    let path = pkg_dir(data_root).join(&row.filename);
    if path.is_file() {
        Ok(Some(StoredArtifact { row, path }))
    } else {
        Ok(None)
    }
}

/// 逐个重算哈希，返回 (记录, 是否完好)
pub fn verify_all(store: &Store, data_root: &Path) -> Result<Vec<(ArtifactRow, bool)>> {
    let rows = store.list_artifacts(100_000)?;
    let dir = pkg_dir(data_root);
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let path = dir.join(&row.filename);
        let ok = if !path.is_file() {
            false
        } else {
            match sha256_file(&path) {
                Ok(h) => h == row.sha256,
                Err(_) => false,
            }
        };
        out.push((row, ok));
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneMode {
    /// 只清理"文件已不存在"的记录
    Missing,
    /// 只清理没有关联工具的记录
    Unlinked,
    /// 全清
    All,
}

#[derive(Debug, Clone, Default)]
pub struct PruneReport {
    pub removed: usize,
    pub freed_bytes: i64,
}

pub fn prune(
    store: &Store,
    data_root: &Path,
    mode: PruneMode,
    dry_run: bool,
) -> Result<PruneReport> {
    let rows = store.list_artifacts(100_000)?;
    let dir = pkg_dir(data_root);
    let mut rep = PruneReport::default();
    for row in rows {
        let path = dir.join(&row.filename);
        let should = match mode {
            PruneMode::Missing => !path.is_file(),
            PruneMode::Unlinked => row.tool_id.is_none(),
            PruneMode::All => true,
        };
        if !should {
            continue;
        }
        rep.removed += 1;
        if path.is_file() {
            rep.freed_bytes += std::fs::metadata(&path)
                .map(|m| m.len() as i64)
                .unwrap_or(0);
        }
        if dry_run {
            continue;
        }
        if path.is_file() {
            let _ = std::fs::remove_file(&path);
        }
        store.delete_artifact(row.id)?;
    }
    Ok(report_with_rep(rep))
}

fn report_with_rep(r: PruneReport) -> PruneReport {
    r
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

    #[test]
    fn store_file_hashes_and_dedupes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let art = tmp.path().join("setup.msi");
        std::fs::write(&art, b"pretend msi").unwrap();

        let a = store_file(&store, tmp.path(), &art, None, None, "manual").unwrap();
        assert_eq!(a.row.kind.as_deref(), Some("msi"));
        assert_eq!(
            a.path.file_name().unwrap().to_string_lossy(),
            format!("{}.msi", a.row.sha256)
        );
        assert!(a.path.is_file());

        // 同一内容再登记：不应该产生第二条记录
        let b = store_file(&store, tmp.path(), &art, None, None, "manual").unwrap();
        assert_eq!(a.row.sha256, b.row.sha256);
        assert_eq!(store.list_artifacts(10).unwrap().len(), 1);
    }

    #[test]
    fn kind_detection() {
        assert_eq!(kind_of(Path::new("a.MSI")), "msi");
        assert_eq!(kind_of(Path::new("a.exe")), "installer");
        assert_eq!(kind_of(Path::new("a.zip")), "zip");
        assert_eq!(kind_of(Path::new("a.dmg")), "other");
    }

    #[test]
    fn verify_detects_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let art = tmp.path().join("a.exe");
        std::fs::write(&art, b"original").unwrap();
        let stored = store_file(&store, tmp.path(), &art, None, None, "manual").unwrap();

        let ok = verify_all(&store, tmp.path()).unwrap();
        assert!(ok[0].1, "刚存的应该校验通过");

        std::fs::write(&stored.path, b"tampered").unwrap();
        let bad = verify_all(&store, tmp.path()).unwrap();
        assert!(!bad[0].1, "内容变了必须校验失败");
    }

    #[test]
    fn prune_missing_and_unlinked() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let art = tmp.path().join("x.exe");
        std::fs::write(&art, b"x").unwrap();
        let stored = store_file(&store, tmp.path(), &art, None, None, "manual").unwrap();

        // 文件还在、且无关联工具 → Unlinked 清掉
        let rep = prune(&store, tmp.path(), PruneMode::Missing, false).unwrap();
        assert_eq!(rep.removed, 0, "文件还在，Missing 不该删");
        let rep = prune(&store, tmp.path(), PruneMode::Unlinked, false).unwrap();
        assert_eq!(rep.removed, 1);
        assert!(!stored.path.is_file(), "文件应被删除");
        assert!(store.list_artifacts(10).unwrap().is_empty());
    }

    #[test]
    fn find_for_tool_requires_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));

        // artifacts.tool_id 有外键约束，必须先有真实工具
        let mut tool = toolkit_core::Tool::from_path(
            std::path::Path::new(r"C:\ghost\a.exe"),
            1_800_000_000_000,
        )
        .unwrap();
        tool.name = "ghost".into();
        store.upsert_one(tool.clone()).unwrap();
        let tool_id = store
            .get_by_path_key(&tool.path_key)
            .unwrap()
            .unwrap()
            .id
            .unwrap();

        let art = tmp.path().join("y.exe");
        std::fs::write(&art, b"y").unwrap();
        let stored = store_file(&store, tmp.path(), &art, Some(tool_id), None, "manual").unwrap();

        assert!(find_for_tool(&store, tmp.path(), tool_id)
            .unwrap()
            .is_some());

        std::fs::remove_file(&stored.path).unwrap();
        assert!(
            find_for_tool(&store, tmp.path(), tool_id)
                .unwrap()
                .is_none(),
            "文件没了就不该返回命中"
        );
    }
}
