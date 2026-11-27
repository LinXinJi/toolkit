//! 启动器：把 `LaunchSpec` 变成真的进程。
//!
//! 与"AI 永不直接执行"的铁律配套：本模块只负责执行**已经被用户确认过的** LaunchSpec，
//! 并且命令行永远可以被 `--dry-run` 打印出来先看一遍。

use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use toolkit_core::model::{LaunchSpec, ShellKind, Tool};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("启动失败: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("工具缺少可执行路径")]
    NoPath,
    #[error("记录启动历史失败: {0}")]
    Store(#[from] toolkit_store::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Default)]
pub struct LaunchOutcome {
    /// 真正会执行的命令行（供展示/审计）
    pub command_line: String,
    pub cwd: Option<String>,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub captured: bool,
}

/// 把 LaunchSpec 解析成 (程序, 参数)。
/// shell 包装规则：
/// * `None`        → 直接执行
/// * `Cmd`         → `cmd /c <exe> <args>`
/// * `PowerShell`  → `.ps1` 用 `-File`；其他用 `-Command`
pub fn command_of(spec: &LaunchSpec, extra: &[String]) -> (String, Vec<String>) {
    let mut args: Vec<String> = spec.args.clone();
    args.extend(extra.iter().cloned());

    match spec.shell {
        ShellKind::None => (spec.exe.clone(), args),
        ShellKind::Cmd => {
            let mut v = vec!["/c".to_string(), spec.exe.clone()];
            v.extend(args);
            ("cmd".to_string(), v)
        }
        ShellKind::PowerShell => {
            let mut v = vec![
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
            ];
            let is_ps1 = spec.exe.to_ascii_lowercase().ends_with(".ps1");
            v.push(if is_ps1 {
                "-File".to_string()
            } else {
                "-Command".to_string()
            });
            v.push(spec.exe.clone());
            v.extend(args);
            ("powershell".to_string(), v)
        }
    }
}

/// 供展示的命令行：含空格的参数加引号（只是给人看的，不代表系统真实拼装方式）
pub fn preview(spec: &LaunchSpec, extra: &[String]) -> String {
    let (prog, args) = command_of(spec, extra);
    let mut out = quote(&prog);
    for a in args {
        out.push(' ');
        out.push_str(&quote(&a));
    }
    out
}

fn quote(s: &str) -> String {
    if s.is_empty() {
        return "\"\"".to_string();
    }
    if s.contains(' ') || s.contains('\t') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

fn env_of(spec: &LaunchSpec) -> &BTreeMap<String, String> {
    &spec.env
}

/// 真正启动。`capture=true` 会等它结束并收走输出（适合 CLI 工具）。
pub fn run(
    store: Option<&toolkit_store::Store>,
    tool: &Tool,
    extra: &[String],
    capture: bool,
) -> Result<LaunchOutcome> {
    if tool.launch_spec.exe.trim().is_empty() {
        return Err(Error::NoPath);
    }
    let (prog, args) = command_of(&tool.launch_spec, extra);
    let command_line = preview(&tool.launch_spec, extra);

    let mut cmd = Command::new(&prog);
    cmd.args(&args);
    if let Some(cwd) = &tool.launch_spec.cwd {
        if !cwd.trim().is_empty() {
            cmd.current_dir(cwd);
        }
    }
    for (k, v) in env_of(&tool.launch_spec) {
        cmd.env(k, v);
    }

    let started = std::time::Instant::now();
    let mut outcome = LaunchOutcome {
        command_line: command_line.clone(),
        cwd: tool.launch_spec.cwd.clone(),
        captured: capture,
        ..Default::default()
    };

    if capture {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let out = cmd.output()?;
        outcome.exit_code = out.status.code();
        outcome.stdout = String::from_utf8_lossy(&out.stdout).to_string();
        outcome.stderr = String::from_utf8_lossy(&out.stderr).to_string();
        outcome.duration_ms = Some(started.elapsed().as_millis() as i64);
    } else {
        let child = cmd.spawn()?;
        outcome.pid = Some(child.id());
        outcome.duration_ms = Some(started.elapsed().as_millis() as i64);
    }

    if let (Some(store), Some(id)) = (store, tool.id) {
        let result = match outcome.exit_code {
            Some(0) | None => "ok",
            Some(_) => "failed",
        };
        // 启动历史写失败不该影响"已经启动成功"这个事实，只记日志
        if let Err(e) = store.record_launch_full(
            id,
            toolkit_platform::now_ms(),
            if args.is_empty() {
                None
            } else {
                Some(args.join(" "))
            },
            outcome.cwd.clone(),
            outcome.pid,
            outcome.exit_code,
            outcome.duration_ms,
            result,
        ) {
            tracing::warn!(error = %e, "记录启动历史失败");
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(exe: &str, shell: ShellKind) -> LaunchSpec {
        LaunchSpec {
            exe: exe.to_string(),
            shell,
            ..Default::default()
        }
    }

    #[test]
    fn direct_command() {
        let s = spec(r"C:\Apps\a.exe", ShellKind::None);
        let (p, a) = command_of(&s, &["--x".into()]);
        assert_eq!(p, r"C:\Apps\a.exe");
        assert_eq!(a, vec!["--x".to_string()]);
    }

    #[test]
    fn cmd_wrapping() {
        let s = spec("build.bat", ShellKind::Cmd);
        let (p, a) = command_of(&s, &[]);
        assert_eq!(p, "cmd");
        assert_eq!(a, vec!["/c".to_string(), "build.bat".to_string()]);
    }

    #[test]
    fn powershell_file_vs_command() {
        let (p, a) = command_of(&spec("x.ps1", ShellKind::PowerShell), &[]);
        assert_eq!(p, "powershell");
        assert!(a.contains(&"-File".to_string()));
        assert!(a.contains(&"x.ps1".to_string()));

        let (_, a2) = command_of(&spec("x.exe", ShellKind::PowerShell), &[]);
        assert!(a2.contains(&"-Command".to_string()));
    }

    #[test]
    fn preview_quotes_spaces() {
        let mut s = spec(r"C:\Program Files\a b\app.exe", ShellKind::None);
        s.args = vec!["--out".into(), r"C:\My Docs\o.txt".into()];
        let p = preview(&s, &[]);
        assert!(p.starts_with("\"C:\\Program Files\\a b\\app.exe\""));
        assert!(p.contains("\"C:\\My Docs\\o.txt\""));
        assert!(p.contains(" --out "));
    }
}
