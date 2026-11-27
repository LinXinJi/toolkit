//! 换机还原（Restore / Provisioning）—— 见 docs/02。
//!
//! 整体是五段：`resolver`（现有什么、缺什么）→ `plan`（差异计划）→
//! `executor`（逐项执行、可续跑）→ 适配器（winget/scoop/choco）→ `manifest`（可带走的人读清单）。
//!
//! 安全立场（与 docs/02 §7 一致）：
//! * 默认只出计划，**执行必须显式确认**
//! * 命令一律以参数数组传递，不拼 shell 字符串
//! * 逐项落库，中断可续；每项保留命令行与尾部 8KB 日志

pub mod adapters;
pub mod artifact;
pub mod executor;
pub mod manifest;
pub mod plan;
pub mod resolver;

pub use adapters::{AdapterOutcome, CommandSpec, InstallerAdapter};
pub use artifact::{
    fetch, find_for_tool, pkg_dir, prune, sha256_file, store_file, verify_all, PruneMode,
    PruneReport,
};
pub use executor::{execute, resume, ExecOptions, RunSummary};
pub use manifest::Manifest;
pub use plan::{Action, PlanFilter, PlanItem, RestorePlan};
pub use resolver::build_plan;

pub const OS_NAME: &str = if cfg!(windows) {
    "windows"
} else if cfg!(target_os = "macos") {
    "macos"
} else {
    "linux"
};
