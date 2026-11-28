//! 便携性底座：数据目录解析 + 存储介质自适应。
//!
//! 设计约束（见 docs/01-plan.md §5）：
//! - 便携模式判定必须可解释（记下 reason，UI 能显示"为什么是这个目录"）
//! - 介质决定 journal_mode，且只在打开库时决定一次，不运行中反复切

pub mod icon;
pub mod media;
pub mod paths;
pub mod portable;
pub mod registry;

use std::time::{SystemTime, UNIX_EPOCH};

/// 统一时间戳：epoch 毫秒。全库只认这一种时间表示。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// epoch 毫秒 → "2026-06-18 10:22:00"（本地时区近似：按 UTC 显示，仅用于日志/CLI）
pub fn fmt_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}Z")
}

/// Howard Hinnant 的 days→(y,m,d) 算法，避免为了格式化时间引入 chrono。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_known_epoch() {
        // 2026-06-18T02:22:00Z
        assert_eq!(fmt_ms(1_781_749_320_000), "2026-06-18 02:22:00Z");
    }

    #[test]
    fn now_is_reasonable() {
        let t = now_ms();
        assert!(t > 1_700_000_000_000, "时间戳应以毫秒计: {t}");
    }
}
