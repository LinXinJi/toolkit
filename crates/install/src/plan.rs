//! 差异计划：把"库里记了什么"变成"这台机器上要做什么"。
//!
//! 判定原则：
//! * 记录路径存在 → 已装，跳过（除非 `include_present`）
//! * 路径不存在且有可用来源（A/B/C/D）→ 可自动安装
//! * 路径不存在且只有 E 级来源（或完全没来源）→ 进人工清单，**不假装能装**

use std::path::Path;

use serde::{Deserialize, Serialize};
use toolkit_core::model::Tool;
use toolkit_store::SourceRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Install,
    Manual,
    Skip,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Manual => "manual",
            Action::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanItem {
    pub tool_id: i64,
    pub name: String,
    pub recorded_version: Option<String>,
    pub path: Option<String>,
    pub path_exists: bool,
    pub channel: Option<String>,
    pub reference: Option<String>,
    pub tier: String,
    pub confidence: f64,
    pub action: Action,
    /// 为什么是这个动作（给人看的）
    pub reason: String,
    pub resolved_version: Option<String>,
    /// 离线模式下缓存的安装包路径（channel = "artifact" 时有效）
    pub local_file: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestorePlan {
    pub items: Vec<PlanItem>,
}

impl RestorePlan {
    pub fn count(&self, a: Action) -> usize {
        self.items.iter().filter(|i| i.action == a).count()
    }

    pub fn installable(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|i| i.action == Action::Install)
    }

    pub fn manual(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|i| i.action == Action::Manual)
    }

    pub fn summary(&self) -> String {
        format!(
            "共 {} 项：可自动安装 {} · 需人工 {} · 已存在跳过 {}",
            self.items.len(),
            self.count(Action::Install),
            self.count(Action::Manual),
            self.count(Action::Skip)
        )
    }

    /// 按 tier 统计可自动安装项，便于"只装 A 级"这种用法
    pub fn tier_histogram(&self) -> Vec<(String, usize)> {
        let mut m: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for i in self.installable() {
            *m.entry(i.tier.clone()).or_default() += 1;
        }
        m.into_iter().collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PlanFilter {
    /// 只处理名字/id 匹配该串的项
    pub only: Option<String>,
    /// 只处理 tier <= 该等级（'A' 只装包管理器来源）
    pub tier_max: Option<char>,
    /// 是否把"路径存在"的也列出来（默认跳过并计入 skip）
    pub include_present: bool,
    /// 只出人工清单（不做自动安装）
    pub manual_only: bool,
    /// 离线模式：只从本地包仓装，不联网
    pub prefer_local: bool,
}

impl PlanFilter {
    pub fn matches(&self, tool: &Tool) -> bool {
        let Some(pat) = &self.only else {
            return true;
        };
        let pat = pat.to_ascii_lowercase();
        if let Some(id) = tool.id {
            if id.to_string() == pat {
                return true;
            }
        }
        tool.name.to_ascii_lowercase().contains(&pat)
            || tool.uid.to_ascii_lowercase().contains(&pat)
            || tool
                .path
                .as_deref()
                .map(|p| p.to_ascii_lowercase().contains(&pat))
                .unwrap_or(false)
    }

    pub(crate) fn tier_allowed(&self, tier: &str) -> bool {
        match self.tier_max {
            None => true,
            Some(max) => tier.chars().next().map(|c| c <= max).unwrap_or(false),
        }
    }
}

pub(crate) fn pick_source(sources: &[SourceRow]) -> Option<SourceRow> {
    // 等级优先（A > B > C > D），同级看置信度
    let rank = |t: &str| match t.chars().next() {
        Some('A') => 0,
        Some('B') => 1,
        Some('C') => 2,
        Some('D') => 3,
        _ => 9,
    };
    sources
        .iter()
        .filter(|s| rank(&s.tier) < 9)
        .min_by(|a, b| {
            rank(&a.tier).cmp(&rank(&b.tier)).then(
                b.confidence
                    .partial_cmp(&a.confidence)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        })
        .cloned()
}

pub(crate) fn exists(p: Option<&str>) -> bool {
    p.map(|s| !s.is_empty() && Path::new(s).exists())
        .unwrap_or(false)
}
