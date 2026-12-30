use std::{
    sync::atomic::AtomicBool,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Crate version from `Cargo.toml`.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git revision the binary was built from (`unknown` outside a git checkout).
pub(crate) const fn git_sha() -> &'static str {
    env!("MEMROUTE_GIT_SHA")
}

/// Whether the working tree had uncommitted changes at build time.
pub(crate) fn git_dirty() -> bool {
    env!("MEMROUTE_GIT_DIRTY") == "1"
}

/// Build timestamp rendered as UTC `YYYY-MM-DD HH:MM`.
pub(crate) fn build_time() -> String {
    let epoch = env!("MEMROUTE_BUILD_EPOCH").parse::<u64>().unwrap_or(0);
    datetime_from_epoch(epoch)
}

/// One-line `version+sha` identifier used by `--version`.
pub(crate) fn version_line() -> String {
    let dirty = if git_dirty() { "-dirty" } else { "" };
    format!("{VERSION}+{}{dirty}", git_sha())
}

/// Global JSON output switch; set once in `main` and read by `print_output`.
pub(crate) static JSON_OUTPUT: AtomicBool = AtomicBool::new(false);

/// Global switch: when set, write commands skip the per-write index rebuild and
/// report `index_status: "skipped"`; run `memroute index` once afterwards.
pub(crate) static NO_INDEX: AtomicBool = AtomicBool::new(false);

pub(crate) fn value_fingerprint(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

pub(crate) fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(crate) fn print_output<T: Serialize>(value: &T) -> Result<()> {
    let rendered = serde_json::to_string_pretty(value)?;
    println!("{rendered}");
    Ok(())
}

/// Content fingerprint of a knowledge section body (sha256, prefixed).
pub(crate) fn content_hash(body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

pub(crate) fn epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Local calendar date `YYYY-MM-DD` for an epoch timestamp in seconds.
pub(crate) fn date_from_epoch(epoch_secs: u64) -> String {
    let days = i64::try_from(epoch_secs / 86_400).unwrap_or(i64::MAX);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Compact UTC stamp `yyMMddHHmmss` for an epoch timestamp in seconds.
///
/// Used inside request ids (`route_261231161012_a1b2c3`) so the id is sortable
/// and tells the reader when the route happened without any lookup.
pub(crate) fn compact_timestamp(epoch_secs: u64) -> String {
    let (year, month, day) =
        civil_from_days(i64::try_from(epoch_secs / 86_400).unwrap_or(i64::MAX));
    let seconds = epoch_secs % 86_400;
    format!(
        "{:02}{month:02}{day:02}{:02}{:02}{:02}",
        year % 100,
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// Local `YYYY-MM-DD HH:MM` for an epoch timestamp in seconds (UTC).
pub(crate) fn datetime_from_epoch(epoch_secs: u64) -> String {
    let seconds = epoch_secs % 86_400;
    format!(
        "{} {:02}:{:02}",
        date_from_epoch(epoch_secs),
        seconds / 3600,
        (seconds % 3600) / 60
    )
}

pub(crate) fn today() -> String {
    date_from_epoch(epoch_seconds())
}

pub(crate) fn now_stamp() -> String {
    datetime_from_epoch(epoch_seconds())
}

/// Validate a `YYYY-MM-DD` or `YYYY-MM-DD HH:MM` timestamp.
pub(crate) fn is_valid_stamp(value: &str) -> bool {
    let value = value.trim();
    let (date, time) = match value.split_once(' ') {
        Some((date, time)) => (date, Some(time)),
        None => (value, None),
    };
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        year.parse::<u32>(),
        month.parse::<u32>(),
        day.parse::<u32>(),
    ) else {
        return false;
    };
    let _ = year;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if let Some(time) = time {
        let mut parts = time.split(':');
        let (Some(hour), Some(minute), None) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        if hour.len() != 2 || minute.len() != 2 {
            return false;
        }
        let (Ok(hour), Ok(minute)) = (hour.parse::<u32>(), minute.parse::<u32>()) else {
            return false;
        };
        if hour > 23 || minute > 59 {
            return false;
        }
    }
    true
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to `(y, m, d)`.
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_formatting_matches_known_dates() {
        assert_eq!(date_from_epoch(0), "1970-01-01");
        assert_eq!(datetime_from_epoch(0), "1970-01-01 00:00");
        assert_eq!(date_from_epoch(1_700_000_000), "2023-11-14");
        assert_eq!(datetime_from_epoch(1_700_000_000), "2023-11-14 22:13");
        assert_eq!(compact_timestamp(1_700_000_000), "231114221320");
        assert_eq!(compact_timestamp(0), "700101000000");
    }

    #[test]
    fn version_line_carries_sha_and_dirty_flag() {
        let line = version_line();
        assert!(line.starts_with(VERSION));
        assert!(line.contains(git_sha()));
        assert_eq!(line.ends_with("-dirty"), git_dirty());
    }

    #[test]
    fn stamps_validate_dates_and_times() {
        assert!(is_valid_stamp("2026-01-31"));
        assert!(is_valid_stamp("2026-01-31 09:05"));
        assert!(!is_valid_stamp("2026-1-31"));
        assert!(!is_valid_stamp("2026-01-31 24:00"));
        assert!(!is_valid_stamp("2026-01-31 10:60"));
        assert!(!is_valid_stamp("2026-13-01"));
        assert!(!is_valid_stamp("2026-01-31 10"));
    }
}
