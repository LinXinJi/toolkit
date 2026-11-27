//! 便携模式判定与数据目录解析。
//!
//! 判定顺序（先命中先赢，reason 记录原因）：
//! 1. `TOOLKIT_DATA_DIR` 环境变量（测试/CI/高级用户）      → Overridden
//! 2. `--data-dir <path>` 或 `--data-dir=<path>`          → Overridden
//! 3. `--portable` 参数                                   → Portable
//! 4. exe 同级存在 `toolbox.portable` 标记文件            → Portable
//! 5. exe 目录可写（探测创建+删除）                       → Portable
//! 6. 兜底：%LOCALAPPDATA%\Toolkit（或 XDG_DATA_HOME）    → Installed

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const MARKER: &str = "toolbox.portable";
pub const ENV_DATA_DIR: &str = "TOOLKIT_DATA_DIR";
pub const APP_DIR_NAME: &str = "Toolkit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 数据跟着 exe 走：exe 同级 `data/`，可整目录拷到 U 盘
    Portable,
    /// 数据在用户目录（安装版）
    Installed,
    /// 显式指定了数据目录（env / --data-dir）
    Overridden,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Portable => "portable",
            Mode::Installed => "installed",
            Mode::Overridden => "overridden",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DataDir {
    pub root: PathBuf,
    pub mode: Mode,
    /// 为什么用这个目录（可展示给用户，便于排查"我的数据去哪了"）
    pub reason: String,
}

impl DataDir {
    pub fn resolve(exe_dir: &Path, args: &[String]) -> DataDir {
        // 1. env 覆盖
        if let Some(v) = env::var_os(ENV_DATA_DIR) {
            let v = v.to_string_lossy().to_string();
            if !v.trim().is_empty() {
                return DataDir {
                    root: PathBuf::from(v),
                    mode: Mode::Overridden,
                    reason: format!("环境变量 {ENV_DATA_DIR}"),
                };
            }
        }

        // 2. --data-dir[=]
        if let Some(dir) = arg_value(args, "--data-dir") {
            return DataDir {
                root: PathBuf::from(dir),
                mode: Mode::Overridden,
                reason: "--data-dir 参数".to_string(),
            };
        }

        // 3. --portable
        if args.iter().any(|a| a == "--portable") {
            return DataDir {
                root: exe_dir.join("data"),
                mode: Mode::Portable,
                reason: "--portable 参数".to_string(),
            };
        }

        // 4. 标记文件
        if exe_dir.join(MARKER).is_file() {
            return DataDir {
                root: exe_dir.join("data"),
                mode: Mode::Portable,
                reason: format!("存在标记文件 {MARKER}"),
            };
        }

        // 5. exe 目录可写（U 盘解压即用的默认情形）
        if dir_writable(exe_dir) {
            return DataDir {
                root: exe_dir.join("data"),
                mode: Mode::Portable,
                reason: "exe 目录可写".to_string(),
            };
        }

        // 6. 兜底
        DataDir {
            root: default_installed_root(),
            mode: Mode::Installed,
            reason: "exe 目录不可写，回落到用户目录".to_string(),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("toolkit.db")
    }

    pub fn icons_dir(&self) -> PathBuf {
        self.root.join("icons")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.root.join("backup")
    }

    pub fn pkgs_dir(&self) -> PathBuf {
        self.root.join("pkgs")
    }

    /// 配置文件快照根目录（docs/04 §5.3）
    pub fn configs_dir(&self) -> PathBuf {
        self.root.join("configs")
    }

    /// 建好所有子目录（幂等）。
    /// 一次性建齐，让"数据目录长什么样"和文档/教程一致，也省掉后续各处 create_dir_all。
    pub fn ensure(&self) -> io::Result<()> {
        for d in [
            self.root.clone(),
            self.icons_dir(),
            self.logs_dir(),
            self.backup_dir(),
            self.configs_dir(),
            self.pkgs_dir(),
        ] {
            fs::create_dir_all(&d)?;
        }
        Ok(())
    }
}

/// exe 所在目录。便携模式的一切路径都相对它。
pub fn exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    let with_eq = format!("{name}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix(&with_eq) {
            return Some(v.to_string());
        }
        if a == name {
            if let Some(v) = it.next() {
                return Some(v.clone());
            }
        }
    }
    None
}

/// 真的尝试写文件再删掉，而不是只看只读位——U 盘写保护、只读挂载都会骗过权限检查。
fn dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".tk_probe_{}", std::process::id()));
    match fs::write(&probe, b"probe") {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn default_installed_root() -> PathBuf {
    if let Some(v) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(v).join(APP_DIR_NAME);
    }
    if let Some(v) = env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(v).join(APP_DIR_NAME);
    }
    if let Some(v) = env::var_os("HOME") {
        return PathBuf::from(v).join(".local/share").join(APP_DIR_NAME);
    }
    PathBuf::from(".").join(APP_DIR_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_flag_wins_over_marker() {
        let d = DataDir::resolve(Path::new("X:/app"), &["--portable".to_string()]);
        assert_eq!(d.mode, Mode::Portable);
        assert!(d.root.ends_with("data"));
    }

    #[test]
    fn data_dir_arg_with_equals() {
        let d = DataDir::resolve(Path::new("X:/app"), &["--data-dir=/tmp/abc".to_string()]);
        assert_eq!(d.mode, Mode::Overridden);
        assert_eq!(d.root, PathBuf::from("/tmp/abc"));
    }

    #[test]
    fn data_dir_arg_separate() {
        let d = DataDir::resolve(
            Path::new("X:/app"),
            &["--data-dir".to_string(), "D:/tk".to_string()],
        );
        assert_eq!(d.root, PathBuf::from("D:/tk"));
    }

    #[test]
    fn writable_dir_treated_as_portable() {
        let tmp = tempfile::tempdir().unwrap();
        let d = DataDir::resolve(tmp.path(), &[]);
        // 若环境里设了 TOOLKIT_DATA_DIR 则跳过（避免测试互相干扰）
        if std::env::var_os(ENV_DATA_DIR).is_some() {
            return;
        }
        assert_eq!(d.mode, Mode::Portable);
        assert_eq!(d.reason, "exe 目录可写");
    }

    #[test]
    fn missing_dir_falls_back_to_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("not-here");
        if std::env::var_os(ENV_DATA_DIR).is_some() {
            return;
        }
        let d = DataDir::resolve(&gone, &[]);
        assert_eq!(d.mode, Mode::Installed);
    }
}
