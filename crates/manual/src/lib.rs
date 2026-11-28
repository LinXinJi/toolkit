//! 手动导入（Manual Add）：扫描看不见的东西，用户自己指定。
//!
//! 与 CLI 的 7 步向导是同一套铁律（docs/04）：
//! * 先给**预览**（每个值标来源：PE 头 / 文件名 / 你手填），`preview` 只读不写
//! * 预览里的命令行就是 `toolkit_launch` 真执行的那一条（同一个函数拼的）
//! * `import` 是唯一写库点，写进去就是 `confirmed`
//!
//! 逻辑放这里而不是 Tauri 壳里，是因为壳的约束是"不写业务逻辑"，
//! 也因为这里能被测试真正跑到（见文末 tests）。

use std::path::{Path, PathBuf};

use serde::Serialize;
use toolkit_core::model::{LaunchSpec, ReviewState, ShellKind, Tool, ToolKind, ToolStatus};
use toolkit_probe::ProbeResult;
use toolkit_store::Store;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("路径为空")]
    EmptyPath,
    #[error("{0} 是目录，导入请选具体文件")]
    IsDir(String),
    #[error("构造工具记录失败: {0}")]
    Core(#[from] toolkit_core::Error),
    #[error("数据目录不可写: {0}")]
    Store(#[from] toolkit_store::Error),
    #[error("写入后读不回来：{0}")]
    LostAfterWrite(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// 用户能改的一切。后端只做校验与落库，不替用户决定。
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub path: String,
    pub name: String,
    /// None = 用探测器判定
    pub kind: Option<ToolKind>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// None = 按扩展名推荐
    pub shell: Option<ShellKind>,
    pub elevate: bool,
    pub desc_short: Option<String>,
    pub desc_long: Option<String>,
    /// 手填版本（覆盖 PE 资源）
    pub version: Option<String>,
}

/// 预览：字段全部可序列化给前端，每个值都能说清来源。
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    /// 清洗后的路径（展开 %VAR%、去引号）
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub name: String,
    pub kind: String,
    pub version: Option<String>,
    pub arch: Option<String>,
    pub subsystem: Option<String>,
    pub vendor: Option<String>,
    pub desc_short: Option<String>,
    pub size_bytes: Option<i64>,
    pub head_hash: Option<String>,
    pub signed: bool,
    /// 按扩展名推荐的 shell
    pub shell: String,
    pub cwd: Option<String>,
    /// 将执行的完整命令行
    pub command_line: String,
    /// 库里同路径已有记录时给 id：导入会更新它，不会重复
    pub existing_id: Option<i64>,
    pub existing_name: Option<String>,
    /// 需要用户先知道的风险点
    pub warnings: Vec<String>,
}

/// 脚本类：靠文件关联启动，必须包一层 shell，否则 CreateProcess 直接失败
pub fn shell_for(ext: &str) -> ShellKind {
    match ext {
        "bat" | "cmd" => ShellKind::Cmd,
        "ps1" => ShellKind::PowerShell,
        "py" | "pyw" | "js" | "vbs" => ShellKind::Cmd,
        _ => ShellKind::None,
    }
}

fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 把 PE 读到的事实填进记录：**只补空字段**，用户改过的值优先
fn apply_probe(tool: &mut Tool, pr: &ProbeResult) {
    tool.size_bytes = Some(pr.bytes as i64);
    tool.mtime = Some(pr.mtime);
    tool.head_hash = pr.head_hash.clone();
    if !pr.is_pe {
        tool.kind = ToolKind::Script;
        return;
    }
    tool.arch = pr.arch.clone();
    tool.subsystem = pr.subsystem.clone();
    tool.vendor = pr.company.clone();
    if pr.subsystem.as_deref() == Some("console") && tool.kind == ToolKind::Exe {
        tool.kind = ToolKind::Cli;
    }
    if tool.version.is_none() {
        tool.version = pr.version.clone();
        tool.version_raw = pr.version_raw.clone();
        tool.version_src = Some("pe".to_string());
    }
    if tool.desc_short.is_none() {
        tool.desc_short = pr.file_desc.clone();
        tool.desc_src = Some("pe".to_string());
    }
}

/// 用户填的 shell；留空则按扩展名推荐
fn picked_shell(raw: Option<&str>, fallback: ShellKind, ext: &str) -> ShellKind {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => ShellKind::parse(s),
        None if fallback != ShellKind::None => fallback,
        None => shell_for(ext),
    }
}

/// 脚本靠关联启动这类坑，比"导入失败"更值得先说
fn script_warnings(ext: &str, warnings: &mut Vec<String>) {
    match ext {
        "py" | "pyw" | "js" | "vbs" => warnings.push(
            "脚本：默认用 cmd 走文件关联启动；想固定解释器就把启动方式改成 none、参数最前面填解释器"
                .to_string(),
        ),
        "sh" => warnings.push("sh 脚本需要 bash（Git Bash / WSL）：建议在参数里写明解释器".into()),
        "" => warnings.push("没有扩展名：按「其它」登记，启动方式请自行确认".into()),
        _ => {}
    }
}

fn dir_preview(p: &Path) -> Preview {
    Preview {
        path: p.display().to_string(),
        exists: true,
        is_dir: true,
        name: p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        kind: "plugin".to_string(),
        version: None,
        arch: None,
        subsystem: None,
        vendor: None,
        desc_short: None,
        size_bytes: None,
        head_hash: None,
        signed: false,
        shell: "none".to_string(),
        cwd: None,
        command_line: String::new(),
        existing_id: None,
        existing_name: None,
        warnings: vec!["这是目录：要整目录批量导入请用「扫描目录」".to_string()],
    }
}

/// 识别一个路径：只读文件头，**不执行、不写库**
pub fn preview(store: &Store, raw_path: &str) -> Result<Preview> {
    let p = toolkit_platform::paths::clean_input_path(raw_path);
    if p.as_os_str().is_empty() {
        return Err(Error::EmptyPath);
    }
    let exists = p.exists();
    let is_dir = p.is_dir();
    if is_dir {
        return Ok(dir_preview(&p));
    }

    let mut warnings = Vec::new();
    if !exists {
        warnings.push("路径不存在：仍可登记，但启动会失败（列表里标为缺失）".to_string());
    }

    let mut tool = Tool::from_path(&p, toolkit_platform::now_ms())?;
    let ext = ext_of(&p);
    let probe = toolkit_probe::probe(&p).ok();
    if let Some(pr) = &probe {
        apply_probe(&mut tool, pr);
    }
    script_warnings(&ext, &mut warnings);

    let shell = picked_shell(None, tool.launch_spec.shell, &ext);
    let mut spec = tool.launch_spec.clone();
    spec.shell = shell;

    let existing = store.get_by_path_key(&tool.path_key)?;
    if let Some(old) = &existing {
        warnings.push(format!(
            "库里已有同一路径（#{} {}）：导入会更新它，不会重复登记",
            old.id.unwrap_or(0),
            old.name
        ));
    }

    Ok(Preview {
        path: p.display().to_string(),
        exists,
        is_dir,
        name: tool.name,
        kind: tool.kind.as_str().to_string(),
        version: tool.version,
        arch: tool.arch,
        subsystem: tool.subsystem,
        vendor: tool.vendor,
        desc_short: tool.desc_short,
        size_bytes: tool.size_bytes,
        head_hash: tool.head_hash,
        signed: probe.map(|p| p.signed).unwrap_or(false),
        shell: shell.as_str().to_string(),
        cwd: spec.cwd.clone(),
        command_line: toolkit_launch::preview(&spec, &[]),
        existing_id: existing.as_ref().and_then(|t| t.id),
        existing_name: existing.map(|t| t.name),
        warnings,
    })
}

/// 由草稿构造完整记录（不写库，方便测试与"只看不写"）
pub fn build_tool(draft: &Draft, now: i64) -> Result<Tool> {
    let p: PathBuf = toolkit_platform::paths::clean_input_path(&draft.path);
    if p.as_os_str().is_empty() {
        return Err(Error::EmptyPath);
    }
    if p.is_dir() {
        return Err(Error::IsDir(p.display().to_string()));
    }
    let mut tool = Tool::from_path(&p, now)?;
    let ext = ext_of(&p);
    if let Ok(pr) = toolkit_probe::probe(&p) {
        apply_probe(&mut tool, &pr);
    }

    let name = draft.name.trim();
    if !name.is_empty() {
        tool.name = name.to_string();
    }
    if let Some(k) = draft.kind {
        tool.kind = k;
    }
    if let Some(v) = draft
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tool.version = Some(v.to_string());
        tool.version_src = Some("manual".to_string());
    }

    let shell = picked_shell(
        draft.shell.map(|s| s.as_str()),
        tool.launch_spec.shell,
        &ext,
    );
    tool.launch_spec = LaunchSpec {
        exe: p.display().to_string(),
        args: draft
            .args
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        cwd: draft
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| p.parent().map(|d| d.display().to_string())),
        env: Default::default(),
        shell,
        elevate: draft.elevate,
    };

    if let Some(d) = draft
        .desc_short
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tool.desc_short = Some(d.to_string());
        tool.desc_src = Some("manual".to_string());
    }
    tool.desc_long = draft
        .desc_long
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    tool.status = if p.exists() {
        ToolStatus::Ok
    } else {
        ToolStatus::Missing
    };
    tool.review_state = ReviewState::Confirmed; // 你亲手确认过
    tool.source = Some("manual".to_string());
    tool.reviewed_at = Some(now);
    tool.review_note = Some("手动导入".to_string());
    tool.first_seen = now;
    tool.last_seen = now;
    Ok(tool)
}

/// 写入：唯一写库点。返回落库后的完整记录（带 id）
pub fn import(store: &Store, draft: &Draft, now: i64) -> Result<Tool> {
    let tool = build_tool(draft, now)?;
    let key = tool.path_key.clone();
    store.upsert_one(tool)?;
    let mut saved = store
        .get_by_path_key(&key)?
        .ok_or_else(|| Error::LostAfterWrite(key.clone()))?;
    // upsert 的 UPDATE 分支按设计不碰确认状态：被丢弃的墓碑、扫描来的草稿
    // 都得显式抬成 confirmed，否则"导入了却搜不到"
    if saved.review_state != ReviewState::Confirmed {
        let id = saved.id.ok_or_else(|| Error::LostAfterWrite(key.clone()))?;
        store.set_review(
            vec![id],
            ReviewState::Confirmed,
            Some("手动导入".to_string()),
        )?;
        saved = store
            .get_by_path_key(&key)?
            .ok_or_else(|| Error::LostAfterWrite(key))?;
    }
    Ok(saved)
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

    fn write_fake_pe(path: &Path) {
        // 最小 PE：MZ + PE32+ + console 子系统 + 一个节（与 discover 测试同一构造）
        let mut b = vec![0u8; 0x600];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        let coff = 0x44;
        b[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes());
        b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        b[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = coff + 20;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        b[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // console
        let sec = opt + 0xF0;
        b[sec..sec + 5].copy_from_slice(b".text");
        b[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes());
        b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        b[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
        b[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes());
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn preview_reads_pe_but_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("mytool.exe");
        write_fake_pe(&exe);
        let store = open_store(&tmp.path().join("data"));

        let pv = preview(&store, &exe.display().to_string()).unwrap();
        assert!(pv.exists && !pv.is_dir);
        assert_eq!(pv.name, "mytool");
        assert_eq!(pv.kind, "cli", "console 子系统应判成命令行");
        assert_eq!(pv.arch.as_deref(), Some("x64"));
        assert!(pv.head_hash.is_some());
        assert_eq!(store.count().unwrap(), 0, "预览不能写库");
    }

    #[test]
    fn import_is_confirmed_and_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("mytool.exe");
        write_fake_pe(&exe);
        let store = open_store(&tmp.path().join("data"));

        let draft = Draft {
            path: exe.display().to_string(),
            name: "我的工具".into(),
            desc_short: Some("手写描述".into()),
            ..Default::default()
        };
        let first = import(&store, &draft, 1_800_000_000_000).unwrap();
        assert_eq!(first.review_state, ReviewState::Confirmed);
        assert_eq!(first.source.as_deref(), Some("manual"));
        assert_eq!(first.name, "我的工具");
        assert_eq!(first.desc_short.as_deref(), Some("手写描述"));
        assert_eq!(first.desc_src.as_deref(), Some("manual"));
        assert_eq!(first.status, ToolStatus::Ok);
        assert_eq!(
            first.launch_spec.cwd.as_deref(),
            Some(tmp.path().to_str().unwrap())
        );
        // 导入即入库，正常搜索就能搜到
        assert_eq!(
            store
                .search(&toolkit_core::query::parse("我的工具"))
                .unwrap()
                .len(),
            1
        );

        // 同路径再来一次：更新而不是新增
        let again = import(&store, &draft, 1_800_000_001_000).unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn import_resurrects_rejected_tombstone() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("revived.exe");
        write_fake_pe(&exe);
        let store = open_store(&tmp.path().join("data"));

        let draft = Draft {
            path: exe.display().to_string(),
            name: "revived".into(),
            ..Default::default()
        };
        let t = import(&store, &draft, 1).unwrap();
        store
            .set_review(
                vec![t.id.unwrap()],
                ReviewState::Rejected,
                Some("不要它".into()),
            )
            .unwrap();

        // 手动导入必须把它扶正（upsert 的 UPDATE 分支不会自己改 review_state）
        let back = import(&store, &draft, 2).unwrap();
        assert_eq!(back.review_state, ReviewState::Confirmed);
        assert_eq!(store.count_review(ReviewState::Confirmed).unwrap(), 1);
    }

    #[test]
    fn scripts_get_a_shell_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let ps1 = tmp.path().join("deploy.ps1");
        std::fs::write(&ps1, b"Write-Host hi").unwrap();
        let store = open_store(&tmp.path().join("data"));

        // 预览：.ps1 推荐 powershell，并给出真会执行的命令行
        let pv = preview(&store, ps1.display().to_string().as_str()).unwrap();
        assert_eq!(pv.shell, "powershell");
        assert!(pv.command_line.contains("-File"));
        assert!(pv.command_line.contains("deploy.ps1"));

        // 用户显式选 cmd 就听用户的
        let draft = Draft {
            path: ps1.display().to_string(),
            name: "deploy".into(),
            shell: Some(ShellKind::Cmd),
            args: vec!["-v".into()],
            ..Default::default()
        };
        let t = import(&store, &draft, 1).unwrap();
        assert_eq!(t.kind, ToolKind::Script);
        assert_eq!(t.launch_spec.shell, ShellKind::Cmd);
        assert_eq!(t.launch_spec.args, vec!["-v".to_string()]);
        assert_eq!(t.version_src, None, "非 PE 不该编出版本来源");
    }

    #[test]
    fn dirs_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let pv = preview(&store, tmp.path().display().to_string().as_str()).unwrap();
        assert!(pv.is_dir);

        let draft = Draft {
            path: tmp.path().display().to_string(),
            ..Default::default()
        };
        assert!(matches!(build_tool(&draft, 1), Err(Error::IsDir(_))));
        assert!(matches!(
            build_tool(&Draft::default(), 1),
            Err(Error::EmptyPath)
        ));
    }

    #[test]
    fn preview_json_keeps_the_frontend_contract() {
        // 前端 ImportPreview 按这些 snake_case 键取值；改了名字 TS 不会报错，
        // 只会在运行期默默变成 undefined，所以用测试钉住
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("contract.exe");
        write_fake_pe(&exe);
        let store = open_store(&tmp.path().join("data"));
        let json = serde_json::to_value(preview(&store, exe.to_str().unwrap()).unwrap()).unwrap();
        for key in [
            "path",
            "exists",
            "is_dir",
            "name",
            "kind",
            "version",
            "arch",
            "subsystem",
            "vendor",
            "desc_short",
            "size_bytes",
            "head_hash",
            "signed",
            "shell",
            "cwd",
            "command_line",
            "existing_id",
            "existing_name",
            "warnings",
        ] {
            assert!(json.get(key).is_some(), "前端依赖的字段 {key} 不见了");
        }
    }

    #[test]
    fn missing_path_is_kept_as_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let draft = Draft {
            path: tmp.path().join("ghost.exe").display().to_string(),
            name: "ghost".into(),
            ..Default::default()
        };
        let t = import(&store, &draft, 1).unwrap();
        assert_eq!(t.status, ToolStatus::Missing);
        assert_eq!(t.review_state, ReviewState::Confirmed);
    }
}
