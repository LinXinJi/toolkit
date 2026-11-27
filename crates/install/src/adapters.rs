//! 适配器：把计划项变成一条具体命令并执行它。
//!
//! 关键约束（docs/02 §7）：
//! * **参数数组传递，绝不拼 shell 字符串** —— 避免注入，也避免引号地狱
//! * 执行前必须先看得到命令行（`CommandSpec::line()`）
//! * 适配器不自己判断"该不该装"，只负责"怎么装"

use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::plan::PlanItem;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    /// 给人看的命令行（含空格的参数加引号，仅用于展示）
    pub fn line(&self) -> String {
        let mut s = quote(&self.program);
        for a in &self.args {
            s.push(' ');
            s.push_str(&quote(a));
        }
        s
    }
}

fn quote(s: &str) -> String {
    if s.contains(' ') || s.contains('\t') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

#[derive(Debug, Clone, Default)]
pub struct AdapterOutcome {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub command_line: String,
    pub log: String,
}

pub trait InstallerAdapter: Send + Sync {
    fn channel(&self) -> &'static str;
    /// 本机是否有这个包管理器（探测一次并缓存由调用方负责）
    fn available(&self) -> bool;
    /// 为计划项生成命令；返回 None 表示该适配器处理不了
    fn command(&self, item: &PlanItem) -> Option<CommandSpec>;
    /// 默认实现：跑命令并收输出
    fn install(&self, item: &PlanItem) -> AdapterOutcome {
        let Some(spec) = self.command(item) else {
            return AdapterOutcome {
                ok: false,
                exit_code: None,
                command_line: String::new(),
                log: format!("适配器 {} 无法为该项目生成命令", self.channel()),
            };
        };
        run(&spec)
    }
}

/// 真正执行一条命令并合并输出
pub fn run(spec: &CommandSpec) -> AdapterOutcome {
    let line = spec.line();
    let out = Command::new(&spec.program).args(&spec.args).output();
    match out {
        Ok(o) => {
            let mut log = String::new();
            if !o.stdout.is_empty() {
                log.push_str(&String::from_utf8_lossy(&o.stdout));
            }
            if !o.stderr.is_empty() {
                if !log.is_empty() {
                    log.push('\n');
                }
                log.push_str(&String::from_utf8_lossy(&o.stderr));
            }
            let code = o.status.code();
            AdapterOutcome {
                ok: o.status.success(),
                exit_code: code,
                command_line: line,
                log,
            }
        }
        Err(e) => AdapterOutcome {
            ok: false,
            exit_code: None,
            command_line: line,
            log: format!("无法执行命令: {e}"),
        },
    }
}

/// 探测某个程序是否存在（跑一次 `<prog> --version`）
pub fn probe(program: &str, version_arg: &str) -> bool {
    Command::new(program)
        .arg(version_arg)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub struct Winget {
    pub available: bool,
}

impl Default for Winget {
    fn default() -> Self {
        Winget {
            available: probe("winget", "--version"),
        }
    }
}

impl InstallerAdapter for Winget {
    fn channel(&self) -> &'static str {
        "winget"
    }
    fn available(&self) -> bool {
        self.available
    }
    fn command(&self, item: &PlanItem) -> Option<CommandSpec> {
        let id = item.reference.clone()?;
        let mut args = vec![
            "install".to_string(),
            "--id".to_string(),
            id,
            "-e".to_string(),
            "--silent".to_string(),
            "--accept-package-agreements".to_string(),
            "--accept-source-agreements".to_string(),
        ];
        if let Some(v) = &item.resolved_version {
            args.push("--version".to_string());
            args.push(v.clone());
        }
        Some(CommandSpec {
            program: "winget".to_string(),
            args,
        })
    }
}

pub struct Scoop {
    pub available: bool,
}

impl Default for Scoop {
    fn default() -> Self {
        // scoop 是 PowerShell 脚本，用 `scoop --version` 探测
        Scoop {
            available: probe("scoop", "--version"),
        }
    }
}

impl InstallerAdapter for Scoop {
    fn channel(&self) -> &'static str {
        "scoop"
    }
    fn available(&self) -> bool {
        self.available
    }
    fn command(&self, item: &PlanItem) -> Option<CommandSpec> {
        let pkg = item.reference.clone()?;
        let spec = match &item.resolved_version {
            Some(v) => format!("{pkg}@{v}"),
            None => pkg,
        };
        Some(CommandSpec {
            program: "scoop".to_string(),
            args: vec!["install".to_string(), spec],
        })
    }
}

pub struct Choco {
    pub available: bool,
}

impl Default for Choco {
    fn default() -> Self {
        Choco {
            available: probe("choco", "--version"),
        }
    }
}

impl InstallerAdapter for Choco {
    fn channel(&self) -> &'static str {
        "choco"
    }
    fn available(&self) -> bool {
        self.available
    }
    fn command(&self, item: &PlanItem) -> Option<CommandSpec> {
        let pkg = item.reference.clone()?;
        let mut args = vec![
            "install".to_string(),
            pkg,
            "-y".to_string(),
            "--no-progress".to_string(),
        ];
        if let Some(v) = &item.resolved_version {
            args.push(format!("--version={v}"));
        }
        Some(CommandSpec {
            program: "choco".to_string(),
            args,
        })
    }
}

/// 从本地缓存的安装包装（离线还原用）。
///
/// `.msi` 用 `msiexec /qb` 半静默；`.exe` 安装器的静默参数各家不同，
/// 猜错了反而危险，所以**交互式**跑（你点下一步），并在日志里说明。
pub struct FileInstaller;

impl InstallerAdapter for FileInstaller {
    fn channel(&self) -> &'static str {
        "artifact"
    }
    fn available(&self) -> bool {
        true
    }
    fn command(&self, item: &PlanItem) -> Option<CommandSpec> {
        let path = item.local_file.clone()?;
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".msi") {
            Some(CommandSpec {
                program: "msiexec".to_string(),
                args: vec![
                    "/i".to_string(),
                    path,
                    "/qb".to_string(),
                    "/norestart".to_string(),
                ],
            })
        } else if lower.ends_with(".exe") {
            // 交互式：等用户点完
            Some(CommandSpec {
                program: path,
                args: Vec::new(),
            })
        } else {
            None
        }
    }
}

/// 收集本机可用的适配器（探测一次，之后复用）
pub fn detect_adapters() -> Vec<Box<dyn InstallerAdapter>> {
    let all: Vec<Box<dyn InstallerAdapter>> = vec![
        Box::new(FileInstaller),
        Box::new(Winget::default()),
        Box::new(Scoop::default()),
        Box::new(Choco::default()),
    ];
    all.into_iter().filter(|a| a.available()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Action;

    fn item(channel: &str, reference: &str, version: Option<&str>) -> PlanItem {
        PlanItem {
            tool_id: 1,
            name: "x".into(),
            recorded_version: version.map(|v| v.to_string()),
            path: None,
            path_exists: false,
            channel: Some(channel.to_string()),
            reference: Some(reference.to_string()),
            tier: "A".into(),
            confidence: 0.9,
            action: Action::Install,
            reason: "test".into(),
            resolved_version: version.map(|v| v.to_string()),
            local_file: None,
        }
    }

    #[test]
    fn winget_command_is_arg_array_not_shell_string() {
        let a = Winget { available: true };
        let spec = a
            .command(&item("winget", "7zip.7zip", Some("24.08")))
            .unwrap();
        assert_eq!(spec.program, "winget");
        assert_eq!(spec.args[0], "install");
        assert!(spec.args.contains(&"--id".to_string()));
        assert!(spec.args.contains(&"7zip.7zip".to_string()));
        assert!(spec.args.contains(&"--silent".to_string()));
        // 版本锁定
        let idx = spec.args.iter().position(|a| a == "--version").unwrap();
        assert_eq!(spec.args[idx + 1], "24.08");
        // 整个命令行里不该出现 shell 元字符
        let line = spec.line();
        assert!(!line.contains("&&") && !line.contains('|') && !line.contains(';'));
    }

    #[test]
    fn scoop_pins_version_with_at_syntax() {
        let a = Scoop { available: true };
        let spec = a.command(&item("scoop", "git", Some("2.45.0"))).unwrap();
        assert_eq!(
            spec.args,
            vec!["install".to_string(), "git@2.45.0".to_string()]
        );
    }

    #[test]
    fn choco_uses_version_flag() {
        let a = Choco { available: true };
        let spec = a
            .command(&item("choco", "nodejs", Some("20.11.0")))
            .unwrap();
        assert!(spec.args.contains(&"--version=20.11.0".to_string()));
        assert!(spec.args.contains(&"-y".to_string()));
    }

    #[test]
    fn missing_reference_yields_no_command() {
        let a = Winget { available: true };
        let mut it = item("winget", "x", None);
        it.reference = None;
        assert!(a.command(&it).is_none());
    }

    #[test]
    fn file_installer_handles_msi_and_exe() {
        let a = FileInstaller;
        let mut msi = item("artifact", "", None);
        msi.channel = Some("artifact".into());
        msi.local_file = Some(r"F:\pkgs\abc.msi".into());
        let spec = a.command(&msi).expect("msi 应能生成命令");
        assert_eq!(spec.program, "msiexec");
        assert!(spec.args.contains(&"/qb".to_string()));

        let mut exe = msi.clone();
        exe.local_file = Some(r"F:\pkgs\abc.exe".into());
        let spec = a.command(&exe).expect("exe 应能生成命令");
        assert!(spec.program.ends_with("abc.exe"));
        assert!(spec.args.is_empty(), "交互式安装不带参数");

        let mut zip = msi.clone();
        zip.local_file = Some("/tmp/a.zip".into());
        assert!(a.command(&zip).is_none(), "压缩包不能自动装");

        let mut none = msi.clone();
        none.local_file = None;
        assert!(a.command(&none).is_none());
    }

    #[test]
    fn line_quotes_spaces() {
        let spec = CommandSpec {
            program: "C:\\Program Files\\a.exe".into(),
            args: vec!["--x".into(), "a b".into()],
        };
        let line = spec.line();
        assert!(line.starts_with('"'));
        assert!(line.contains("\"a b\""));
    }
}
