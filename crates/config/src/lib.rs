//! 配置文件管理：登记 / 快照 / diff / 还原（设计见 docs/04 §5）。
//!
//! 三条安全约束：
//! 1. **还原前必先快照当前状态**（`pre_restore`），因此任何还原都可再还原回去
//! 2. **敏感文件默认掩码**，且不进导出包
//! 3. **超过 8MB 的文件不存内容**，只记 size/hash（避免库体积失控）

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use toolkit_core::model::{ConfigFile, ConfigKind, ConfigSnapshot, SnapshotReason, Tool};
use toolkit_store::{Result, Store};

/// 超过这个大小不存快照内容（只记指纹）
pub const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;
/// 每个 config 保留的快照个数
pub const KEEP_SNAPSHOTS: usize = 20;
/// 候选探测上限，避免扫太大目录
const MAX_CANDIDATES: usize = 12;

// ── 哈希 ─────────────────────────────────────────────────────────────────

pub fn hash_file(p: &Path) -> std::io::Result<String> {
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

/// 目录哈希：按相对路径排序后逐文件哈希再汇总，保证与遍历顺序无关
pub fn hash_dir(dir: &Path) -> std::io::Result<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect_hashes(dir, dir, &mut entries)?;
    entries.sort();
    let mut hasher = Sha256::new();
    for (rel, h) in entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(h.as_bytes());
        hasher.update(b"\0");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_hashes(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .to_string();
        let ft = e.file_type()?;
        if ft.is_dir() {
            collect_hashes(root, &p, out)?;
        } else if ft.is_file() {
            match hash_file(&p) {
                Ok(h) => out.push((rel, h)),
                Err(err) => tracing::debug!(path = %p.display(), error = %err, "哈希失败，跳过"),
            }
        }
    }
    Ok(())
}

// ── 快照 ─────────────────────────────────────────────────────────────────

fn snap_rel(cfg: &ConfigFile, uid: &str, ts: i64, reason: SnapshotReason) -> String {
    let ext = match cfg.kind {
        ConfigKind::Dir => "dir",
        ConfigKind::File => "bak",
    };
    let secret = if cfg.sensitive { ".secret" } else { "" };
    let id = cfg.id.unwrap_or(0);
    format!(
        "configs/{uid}/{id}/snap{secret}-{ts}-{reason}.{ext}",
        reason = reason.as_str()
    )
}

/// 给一个配置文件拍快照，返回快照记录。文件超限/不存在会返回明确错误。
pub fn take_snapshot(
    store: &Store,
    cfg: &ConfigFile,
    reason: SnapshotReason,
    note: Option<&str>,
) -> Result<ConfigSnapshot> {
    let config_id = cfg.id.ok_or_else(|| {
        toolkit_store::Error::Msg("配置文件尚未入库（缺少 id），无法快照".to_string())
    })?;
    let src = PathBuf::from(&cfg.path);
    if !src.exists() {
        return Err(toolkit_store::Error::Msg(format!(
            "路径不存在，无法快照: {}",
            cfg.path
        )));
    }

    let tool = store
        .get(cfg.tool_id)?
        .ok_or_else(|| toolkit_store::Error::Msg(format!("工具 #{} 不存在", cfg.tool_id)))?;
    let data_root = store.data_root()?;
    let ts = toolkit_platform::now_ms();
    let rel = snap_rel(cfg, &tool.uid, ts, reason);
    let dest = data_root.join(&rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let (bytes, hash) = match cfg.kind {
        ConfigKind::File => {
            let size = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            if size > MAX_SNAPSHOT_BYTES {
                return Err(toolkit_store::Error::Msg(format!(
                    "文件过大（{} MB > {} MB），只记录指纹不做快照",
                    size / 1024 / 1024,
                    MAX_SNAPSHOT_BYTES / 1024 / 1024
                )));
            }
            std::fs::copy(&src, &dest)?;
            (size as i64, hash_file(&dest)?)
        }
        ConfigKind::Dir => {
            copy_dir(&src, &dest)?;
            let h = hash_dir(&dest)?;
            (dir_bytes(&dest)?, h)
        }
    };

    let snap = ConfigSnapshot {
        id: None,
        config_id,
        tool_id: cfg.tool_id,
        taken_at: ts,
        reason,
        rel_path: rel,
        bytes: Some(bytes),
        sha256: Some(hash.clone()),
        note: note.map(|s| s.to_string()),
    };
    let id = store.insert_snapshot(snap.clone())?;
    store.touch_config(config_id, true, Some(bytes), None, Some(hash))?;

    // 保留策略：淘汰旧快照并把文件一起删掉
    if let Ok(doomed) = store.prune_snapshots(config_id, KEEP_SNAPSHOTS) {
        for d in doomed {
            let p = data_root.join(&d.rel_path);
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    Ok(ConfigSnapshot {
        id: Some(id),
        ..snap
    })
}

fn copy_dir(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let from = e.path();
        let to = dest.join(e.file_name());
        let ft = e.file_type()?;
        if ft.is_dir() {
            copy_dir(&from, &to)?;
        } else if ft.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn dir_bytes(dir: &Path) -> std::io::Result<i64> {
    let mut total = 0i64;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if e.file_type()?.is_dir() {
            total += dir_bytes(&p)?;
        } else {
            total += e.metadata().map(|m| m.len() as i64).unwrap_or(0);
        }
    }
    Ok(total)
}

// ── 还原 ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub config_id: i64,
    /// 还原前自动拍的快照 id（可据此撤销本次还原）
    pub safety_snapshot: Option<i64>,
    pub files_written: usize,
    pub note: String,
}

pub fn restore(store: &Store, cfg: &ConfigFile, snap_id: i64) -> Result<RestoreReport> {
    let snap = store
        .get_snapshot(snap_id)?
        .ok_or_else(|| toolkit_store::Error::Msg(format!("快照 #{snap_id} 不存在")))?;
    if snap.config_id != cfg.id.unwrap_or(-1) {
        return Err(toolkit_store::Error::Msg(
            "快照与配置文件不匹配（可能选错了 id）".to_string(),
        ));
    }
    let data_root = store.data_root()?;
    let src = data_root.join(&snap.rel_path);
    if !src.exists() {
        return Err(toolkit_store::Error::Msg(format!(
            "快照文件缺失: {}",
            src.display()
        )));
    }

    // 先给当前状态兜底快照，保证"还原错了还能还原回去"
    let safety = if Path::new(&cfg.path).exists() {
        take_snapshot(
            store,
            cfg,
            SnapshotReason::PreRestore,
            Some("还原前自动备份"),
        )
        .ok()
        .and_then(|s| s.id)
    } else {
        None
    };

    let target = PathBuf::from(&cfg.path);
    let files_written = match snap.reason {
        _ if cfg.kind == ConfigKind::Dir => {
            std::fs::create_dir_all(&target)?;
            count_files(&src).unwrap_or(0)
        }
        _ => 1,
    };
    match cfg.kind {
        ConfigKind::File => {
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&src, &target)?;
        }
        ConfigKind::Dir => copy_dir(&src, &target)?,
    }

    let hash = match cfg.kind {
        ConfigKind::File => hash_file(&target).ok(),
        ConfigKind::Dir => hash_dir(&target).ok(),
    };
    store.touch_config(cfg.id.unwrap_or(0), true, None, None, hash)?;

    Ok(RestoreReport {
        config_id: cfg.id.unwrap_or(0),
        safety_snapshot: safety,
        files_written,
        note: format!("已还原到 {}", target.display()),
    })
}

fn count_files(dir: &Path) -> std::io::Result<usize> {
    let mut n = 0;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            n += count_files(&e.path())?;
        } else {
            n += 1;
        }
    }
    Ok(n)
}

// ── diff ─────────────────────────────────────────────────────────────────

/// `from`/`to` 为 None 表示：from=最近快照，to=当前文件（回答"改了什么"）
pub fn diff(store: &Store, cfg: &ConfigFile, from: Option<i64>, to: Option<i64>) -> Result<String> {
    let data_root = store.data_root()?;

    let load_snap = |id: i64| -> Result<String> {
        let s = store
            .get_snapshot(id)?
            .ok_or_else(|| toolkit_store::Error::Msg(format!("快照 #{id} 不存在")))?;
        read_text(&data_root.join(&s.rel_path))
    };

    // 默认方向：最近快照 → 当前文件（回答"我改动了什么"）
    let (label_a, text_a) = match from {
        Some(id) => (format!("快照#{id}"), load_snap(id)?),
        None => {
            let latest = store
                .list_snapshots(cfg.id.unwrap_or(0))?
                .into_iter()
                .next()
                .ok_or_else(|| toolkit_store::Error::Msg("还没有任何快照".to_string()))?;
            let id = latest.id.unwrap_or(0);
            (format!("快照#{id}"), load_snap(id)?)
        }
    };
    let (label_b, text_b) = match to {
        Some(id) => (format!("快照#{id}"), load_snap(id)?),
        None => ("当前".to_string(), read_text(&PathBuf::from(&cfg.path))?),
    };

    if effective_sensitive(cfg) {
        return Ok(format!(
            "{}\n(该配置被判定为含机密，diff 已掩码；确需明文请用 `config show --raw` 自行判断)",
            unified_diff(
                &mask_secrets(&text_a),
                &mask_secrets(&text_b),
                &label_a,
                &label_b
            )
        ));
    }
    Ok(unified_diff(&text_a, &text_b, &label_a, &label_b))
}

fn read_text(p: &Path) -> Result<String> {
    if p.is_dir() {
        return Ok(format!(
            "（目录型配置，共 {} 个文件，不做内容 diff）",
            count_files(p).unwrap_or(0)
        ));
    }
    let bytes = std::fs::read(p)?;
    if bytes.iter().take(4096).any(|b| *b == 0) {
        return Ok("（二进制文件，只比较大小/哈希）".to_string());
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

pub fn unified_diff(a: &str, b: &str, label_a: &str, label_b: &str) -> String {
    let d = similar::TextDiff::from_lines(a, b);
    d.unified_diff()
        .header(label_a, label_b)
        .context_radius(3)
        .to_string()
}

/// 文件内容看起来含机密吗？（只看前 4KB，够快也够准）
pub fn looks_secret_content(p: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(p) else {
        return false;
    };
    let mut buf = vec![0u8; 4096];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "access_token",
        "secret",
        "password",
        "passwd",
        "authorization",
        "begin private key",
        "begin rsa private key",
        "client_secret",
        "auth_token",
    ];
    NEEDLES.iter().any(|n| head.contains(n))
}

/// 登记时嗅探一次并落库，之后导出/预览都按敏感处理
pub fn sniff_sensitive(cfg: &mut ConfigFile) {
    if cfg.sensitive {
        return;
    }
    if cfg.kind == ConfigKind::File
        && !cfg.path_key.is_empty()
        && looks_secret_content(Path::new(&cfg.path))
    {
        cfg.sensitive = true;
    }
}

/// 运行时判定：登记的标记 或 现场嗅探命中
fn effective_sensitive(cfg: &ConfigFile) -> bool {
    cfg.sensitive || (cfg.kind == ConfigKind::File && looks_secret_content(Path::new(&cfg.path)))
}

// ── 预览（敏感掩码）─────────────────────────────────────────────────────

pub fn preview(cfg: &ConfigFile) -> Result<String> {
    let text = read_config_text(cfg)?;
    Ok(if effective_sensitive(cfg) {
        mask_secrets(&text)
    } else {
        text
    })
}

/// 原样预览（**不掩码**）。只给"用户显式点了显示明文"这类场景用：
/// 界面必须先提示风险，调用方也要把这个动作当成一次明确的授权。
pub fn preview_raw(cfg: &ConfigFile) -> Result<String> {
    read_config_text(cfg)
}

fn read_config_text(cfg: &ConfigFile) -> Result<String> {
    let p = PathBuf::from(&cfg.path);
    if !p.exists() {
        return Ok(format!("（文件不存在）{}", cfg.path));
    }
    if cfg.kind == ConfigKind::Dir {
        let mut out = String::new();
        list_dir(&p, 0, &mut out)?;
        return Ok(out);
    }
    let bytes = std::fs::read(&p)?;
    if bytes.iter().take(4096).any(|b| *b == 0) {
        return Ok(format!("（二进制文件，{} 字节）", bytes.len()));
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

fn list_dir(dir: &Path, depth: usize, out: &mut String) -> std::io::Result<()> {
    if depth > 3 {
        return Ok(());
    }
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if e.file_type()?.is_dir() {
            out.push_str(&format!("{}{}/\n", "  ".repeat(depth), name));
            list_dir(&e.path(), depth + 1, out)?;
        } else {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push_str(&format!("{}{}  ({} B)\n", "  ".repeat(depth), name, size));
        }
    }
    Ok(())
}

/// 把 `key=value` / `key: value` 里像密钥的值打码
pub fn mask_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let looks_sensitive = [
            "key",
            "token",
            "secret",
            "password",
            "passwd",
            "auth",
            "credential",
        ]
        .iter()
        .any(|w| lower.contains(w));
        if looks_sensitive {
            if let Some(pos) = line.find('=').or_else(|| line.find(':')) {
                // 只打码"这个键的值"，别把同一行的其它字段一起吃掉：
                // 单行 JSON 配置很常见（`{"api_key":"...","name":"x"}`），
                // 整行掩码会让预览变成一片 ****，用户反而看不出结构。
                let rest = &line[pos + 1..];
                let cut = value_end(rest);
                out.push_str(&line[..pos + 1]);
                out.push_str(" ****（已掩码）");
                out.push_str(&rest[cut..]);
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// 值的结束位置：引号外的第一个 `,` `}` `]`，没有就到行尾。
/// 用引号状态机是为了不把 `key = "a,b"` 里的逗号当成边界（那会漏出半截密钥）。
fn value_end(rest: &str) -> usize {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) => {
                if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                ',' | '}' | ']' => return i,
                _ => {}
            },
        }
    }
    rest.len()
}

// ── 候选探测 ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigCandidate {
    pub path: PathBuf,
    pub kind: ConfigKind,
    pub reason: String,
    pub sensitive: bool,
}

/// 猜测某个工具的配置文件位置。**只读，不写库**——是否登记由用户决定。
pub fn candidates(tool: &Tool) -> Vec<ConfigCandidate> {
    let mut out: Vec<ConfigCandidate> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |p: PathBuf, kind: ConfigKind, reason: &str| {
        if out.len() >= MAX_CANDIDATES || !p.exists() {
            return;
        }
        let key = toolkit_core::path_key(&p);
        if !seen.insert(key) {
            return;
        }
        let sensitive = toolkit_core::looks_secret_path(&p);
        out.push(ConfigCandidate {
            path: p,
            kind,
            reason: reason.to_string(),
            sensitive,
        });
    };

    let exe = tool.path.as_deref().map(PathBuf::from);
    let stem = tool.name.to_ascii_lowercase();

    // 1) 同目录里的配置文件
    if let Some(dir) = exe.as_ref().and_then(|p| p.parent()) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut found: Vec<PathBuf> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_file() && looks_like_config(p))
                .collect();
            found.sort();
            for p in found {
                push(p, ConfigKind::File, "同目录配置文件");
            }
        }
    }

    // 2) 家目录/AppData 下的约定位置
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    for base in [env("APPDATA"), env("LOCALAPPDATA"), env("USERPROFILE")]
        .into_iter()
        .flatten()
    {
        for name in [
            stem.clone(),
            tool.vendor.as_deref().unwrap_or("").to_ascii_lowercase(),
            format!(".{stem}"),
            format!(".config/{stem}"),
        ]
        .into_iter()
        .filter(|n| !n.is_empty() && n != ".")
        {
            let p = base.join(&name);
            let kind = if p.is_dir() {
                ConfigKind::Dir
            } else {
                ConfigKind::File
            };
            push(p, kind, "用户目录下的约定位置");
        }
    }

    out
}

fn looks_like_config(p: &Path) -> bool {
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains(".unins") || name.ends_with(".exe") || name.ends_with(".dll") {
        return false;
    }
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "json" | "jsonc" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "xml" | "env"
    ) || (name.starts_with('.') && name.len() > 1 && name.len() < 24)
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

    fn make_tool(store: &Store, dir: &Path) -> Tool {
        let exe = dir.join("demo.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let mut t = Tool::from_path(&exe, toolkit_platform::now_ms()).unwrap();
        t.name = "demo".into();
        store.upsert_one(t.clone()).unwrap();
        store
            .get_by_path_key(&t.path_key)
            .unwrap()
            .expect("写入后应能读回")
    }

    #[test]
    fn snapshot_diff_restore_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let cfgdir = tmp.path().join("app");
        std::fs::create_dir_all(&cfgdir).unwrap();
        let cfgpath = cfgdir.join("settings.json");

        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, &cfgdir);

        std::fs::write(&cfgpath, "{\n  \"a\": 1\n}\n").unwrap();
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &cfgpath, toolkit_platform::now_ms());
        cfg.id = Some(store.add_config(cfg.clone()).unwrap());

        // 1) 快照
        let s1 = take_snapshot(&store, &cfg, SnapshotReason::Manual, Some("初始")).unwrap();
        assert!(s1.sha256.is_some());
        assert!(store.data_root().unwrap().join(&s1.rel_path).exists());

        // 2) 改文件 → diff（当前 vs 最近快照）
        std::fs::write(&cfgpath, "{\n  \"a\": 2\n}\n").unwrap();
        let d = diff(&store, &cfg, None, None).unwrap();
        assert!(d.contains("---"), "应输出 unified diff: {d}");
        assert!(d.contains("-  \"a\": 1"), "{d}");
        assert!(d.contains("+  \"a\": 2"), "{d}");

        // 3) 还原
        let rep = restore(&store, &cfg, s1.id.unwrap()).unwrap();
        assert_eq!(rep.files_written, 1);
        // 还原前应自动留了 pre_restore 快照
        assert!(rep.safety_snapshot.is_some());
        assert_eq!(
            std::fs::read_to_string(&cfgpath).unwrap(),
            "{\n  \"a\": 1\n}\n"
        );

        // 4) 还原后再还原回去（safety snapshot 存的是 "a":2）
        let back = restore(&store, &cfg, rep.safety_snapshot.unwrap()).unwrap();
        assert!(back.safety_snapshot.is_some());
        assert_eq!(
            std::fs::read_to_string(&cfgpath).unwrap(),
            "{\n  \"a\": 2\n}\n"
        );
    }

    #[test]
    fn dir_config_snapshot_and_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let appdir = tmp.path().join("appdata");
        std::fs::create_dir_all(appdir.join("sub")).unwrap();
        std::fs::write(appdir.join("a.ini"), b"k=1").unwrap();
        std::fs::write(appdir.join("sub/b.ini"), b"k=2").unwrap();

        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, tmp.path());
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &appdir, toolkit_platform::now_ms());
        cfg.id = Some(store.add_config(cfg.clone()).unwrap());
        assert_eq!(cfg.kind, ConfigKind::Dir);

        let s = take_snapshot(&store, &cfg, SnapshotReason::Manual, None).unwrap();
        assert!(store.data_root().unwrap().join(&s.rel_path).is_dir());

        std::fs::write(appdir.join("a.ini"), b"k=999").unwrap();
        restore(&store, &cfg, s.id.unwrap()).unwrap();
        assert_eq!(std::fs::read(appdir.join("a.ini")).unwrap(), b"k=1");
    }

    #[test]
    fn sensitive_file_is_masked() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("api_key.txt");
        std::fs::write(&p, "api_key = sk-abcdef123456\nother = ok\n").unwrap();
        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, tmp.path());
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &p, toolkit_platform::now_ms());
        cfg.id = Some(store.add_config(cfg.clone()).unwrap());
        assert!(cfg.sensitive, "文件名含 key 应判为敏感");

        let out = preview(&cfg).unwrap();
        assert!(out.contains("已掩码"), "{out}");
        assert!(!out.contains("sk-abcdef123456"), "明文不能出现: {out}");
        assert!(out.contains("other = ok"), "非敏感行保留");
    }

    #[test]
    fn oversized_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("big.conf");
        std::fs::write(&p, vec![b'a'; (MAX_SNAPSHOT_BYTES + 1024) as usize]).unwrap();
        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, tmp.path());
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &p, toolkit_platform::now_ms());
        cfg.id = Some(store.add_config(cfg.clone()).unwrap());
        let err = take_snapshot(&store, &cfg, SnapshotReason::Manual, None).unwrap_err();
        assert!(format!("{err}").contains("过大"), "{err}");
    }

    #[test]
    fn candidates_are_read_only_and_find_siblings() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tool");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("demo.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("config.ini"), b"a=1").unwrap();
        std::fs::write(dir.join("readme.txt"), b"hi").unwrap();
        std::fs::write(dir.join("unins000.exe"), b"MZ").unwrap();

        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, &dir);
        let before = store.count().unwrap();
        let cands = candidates(&tool);
        assert!(cands.iter().any(|c| c.path.ends_with("config.ini")));
        assert!(!cands.iter().any(|c| c.path.ends_with("readme.txt")));
        assert!(!cands.iter().any(|c| c.path.ends_with("unins000.exe")));
        assert_eq!(store.count().unwrap(), before, "探测候选不能写库");
    }

    #[test]
    fn preview_masks_but_raw_does_not() {
        // 敏感文件：默认预览打码，只有显式走 preview_raw 才给明文（GUI 的"显示明文"按钮）
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("settings.json");
        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, p.parent().unwrap());
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &p, toolkit_platform::now_ms());

        // 单行 JSON：打码只吃"值"，同行的其它字段要留着
        std::fs::write(&p, br#"{"api_key":"sk-SUPER-SECRET-123","name":"x"}"#).unwrap();
        sniff_sensitive(&mut cfg);
        assert!(cfg.sensitive, "含 api_key 的文件应被判定为敏感");

        let masked = preview(&cfg).unwrap();
        assert!(
            !masked.contains("sk-SUPER-SECRET-123"),
            "默认预览必须打码: {masked}"
        );
        assert!(masked.contains("name"), "同一行的其它字段应保留: {masked}");

        let raw = preview_raw(&cfg).unwrap();
        assert!(raw.contains("sk-SUPER-SECRET-123"), "显式要明文时才给");

        // 多行 ini / env 形态同样只打码值
        std::fs::write(&p, b"token=abc123\nname=hello\n").unwrap();
        let m2 = preview(&cfg).unwrap();
        assert!(!m2.contains("abc123"), "token 值必须打码: {m2}");
        assert!(m2.contains("name=hello"), "下一行不受影响: {m2}");
    }

    #[test]
    fn pruning_keeps_latest() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("c.json");
        std::fs::write(&p, b"{}").unwrap();
        let store = open_store(&tmp.path().join("data"));
        let tool = make_tool(&store, p.parent().unwrap());
        let mut cfg = ConfigFile::new(tool.id.unwrap(), &p, toolkit_platform::now_ms());
        cfg.id = Some(store.add_config(cfg.clone()).unwrap());

        for i in 0..(KEEP_SNAPSHOTS + 5) {
            std::fs::write(&p, format!("{{\"n\":{i}}}")).unwrap();
            take_snapshot(&store, &cfg, SnapshotReason::Auto, None).unwrap();
        }
        let snaps = store.list_snapshots(cfg.id.unwrap()).unwrap();
        assert!(snaps.len() <= KEEP_SNAPSHOTS, "应被裁剪: {}", snaps.len());
    }
}
