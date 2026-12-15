use chrono::{Local, Timelike};

use crate::error::{KlockError, Result};

pub fn hhmm_from_now() -> String {
    let now = Local::now();
    format!("{:02}{:02}", now.hour(), now.minute())
}

pub fn parse_hhmm(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.eq_ignore_ascii_case("now") || trimmed.is_empty() {
        return Ok(hhmm_from_now());
    }
    if trimmed.len() == 4 && trimmed.chars().all(|c| c.is_ascii_digit()) {
        let h: u32 = trimmed[0..2].parse().unwrap_or(99);
        let m: u32 = trimmed[2..4].parse().unwrap_or(99);
        if h < 24 && m < 60 {
            return Ok(trimmed.to_string());
        }
    }
    Err(KlockError::ConfigError(
        "Invalid time. Use HHMM (e.g. 0930) or 'now'.".to_string(),
    ))
}

/// Like `parse_hhmm`, but an empty input means "no time" instead of "now".
pub fn parse_optional_hhmm(input: &str) -> Result<Option<String>> {
    if input.trim().is_empty() {
        return Ok(None);
    }
    parse_hhmm(input).map(Some)
}

/// clap value parser for HHMM flags: expands "now" and rejects bad input.
pub fn hhmm_arg(input: &str) -> std::result::Result<String, String> {
    if input.trim().is_empty() {
        return Err("expected HHMM (e.g. 0930) or 'now'".to_string());
    }
    parse_hhmm(input).map_err(|_| "expected HHMM (e.g. 0930) or 'now'".to_string())
}

/// clap value parser for YYYY-MM-DD flags.
pub fn date_arg(input: &str) -> std::result::Result<chrono::NaiveDate, String> {
    chrono::NaiveDate::parse_from_str(input.trim(), "%Y-%m-%d")
        .map_err(|_| "expected a date as YYYY-MM-DD (e.g. 2026-12-08)".to_string())
}

/// Minutes since midnight for a valid HHMM string.
pub fn hhmm_to_minutes(s: &str) -> Option<u32> {
    if s.len() != 4 || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h: u32 = s[0..2].parse().ok()?;
    let m: u32 = s[2..4].parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// HHMM string for minutes since midnight. `minutes` must be under 24 * 60.
pub fn minutes_to_hhmm(minutes: u32) -> String {
    format!("{:02}{:02}", minutes / 60, minutes % 60)
}

/// "1h 05m" style duration, for messages.
pub fn format_minutes(minutes: u32) -> String {
    format!("{}h {:02}m", minutes / 60, minutes % 60)
}

pub const MINUTES_PER_DAY: u32 = 24 * 60;

/// Longest entry that may end the next day. Anything longer with an end before the
/// start is far more likely a typo than an overnight session.
pub const MAX_OVERNIGHT_MINUTES: u32 = 12 * 60;

/// Whether an entry from `start` to `end` ends the next day (end is before start).
pub fn crosses_midnight(start: &str, end: &str) -> bool {
    matches!((hhmm_to_minutes(start), hhmm_to_minutes(end)), (Some(s), Some(e)) if e < s)
}

/// Minutes from `start` to `end`. An end before the start means the next day, if that
/// is at most `MAX_OVERNIGHT_MINUTES`. The error is a plain message for the caller to wrap.
pub fn span_minutes(start: &str, end: &str) -> std::result::Result<u32, String> {
    let s = hhmm_to_minutes(start).ok_or_else(|| format!("Invalid start time '{start}'."))?;
    let e = hhmm_to_minutes(end).ok_or_else(|| format!("Invalid end time '{end}'."))?;
    if e == s {
        return Err(format!(
            "Start and end are both {start}: under 1 minute, which Jira rejects."
        ));
    }
    if e > s {
        return Ok(e - s);
    }
    let overnight = MINUTES_PER_DAY - s + e;
    if overnight > MAX_OVERNIGHT_MINUTES {
        return Err(format!(
            "End {end} is before start {start}. Past midnight that would be {}; entries past midnight must be {} or less.",
            format_minutes(overnight),
            format_minutes(MAX_OVERNIGHT_MINUTES)
        ));
    }
    Ok(overnight)
}

pub fn hhmm_diff_hours(start: &str, stop: &str) -> Result<f32> {
    span_minutes(start, stop)
        .map(|m| m as f32 / 60.0)
        .map_err(KlockError::SessionError)
}

/// "HHMM-HHMM" for display, with "+1" when the end is the next day.
pub fn format_span(start: Option<&str>, end: Option<&str>) -> String {
    let next_day = matches!((start, end), (Some(s), Some(e)) if crosses_midnight(s, e));
    format!(
        "{}-{}{}",
        start.unwrap_or("????"),
        end.unwrap_or("????"),
        if next_day { "+1" } else { "" }
    )
}

#[cfg(feature = "tui")]
pub fn format_elapsed(d: chrono::Duration) -> String {
    let total_minutes = d.num_minutes().max(0);
    let h = total_minutes / 60;
    let m = total_minutes % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_basic() {
        assert!((hhmm_diff_hours("0900", "1100").unwrap() - 2.0).abs() < 1e-3);
    }

    #[test]
    fn diff_minutes() {
        assert!((hhmm_diff_hours("0915", "1045").unwrap() - 1.5).abs() < 1e-3);
    }

    #[test]
    fn diff_wraps_past_midnight() {
        assert!((hhmm_diff_hours("2300", "0130").unwrap() - 2.5).abs() < 1e-3);
        assert!((hhmm_diff_hours("2359", "0000").unwrap() - 1.0 / 60.0).abs() < 1e-6);
    }

    #[test]
    fn diff_rejects_long_overnight() {
        // 11:00 -> 09:00 next day is 22h: a typo, not a session.
        assert!(hhmm_diff_hours("1100", "0900").is_err());
        // 12h exactly is allowed, a minute more is not.
        assert!(hhmm_diff_hours("2000", "0800").is_ok());
        assert!(hhmm_diff_hours("2000", "0801").is_err());
    }

    #[test]
    fn crosses_midnight_only_when_end_is_before_start() {
        assert!(crosses_midnight("2300", "0100"));
        assert!(!crosses_midnight("0900", "1000"));
        assert!(!crosses_midnight("0900", "0900"));
        assert!(!crosses_midnight("now", "0100"));
    }

    #[test]
    fn span_marks_next_day() {
        assert_eq!(format_span(Some("2300"), Some("0100")), "2300-0100+1");
        assert_eq!(format_span(Some("0900"), Some("1000")), "0900-1000");
        assert_eq!(format_span(None, Some("1000")), "????-1000");
    }

    #[test]
    fn diff_rejects_same_minute() {
        let err = hhmm_diff_hours("0915", "0915").unwrap_err().to_string();
        assert!(err.contains("under 1 minute"), "{err}");
    }

    #[test]
    fn diff_accepts_one_minute() {
        assert!((hhmm_diff_hours("0915", "0916").unwrap() - 1.0 / 60.0).abs() < 1e-6);
    }

    #[test]
    fn diff_rejects_garbage() {
        assert!(hhmm_diff_hours("ab", "1100").is_err());
    }

    #[test]
    fn parse_now_expands() {
        let s = parse_hhmm("now").unwrap();
        assert_eq!(s.len(), 4);
    }

    #[test]
    fn parse_valid_hhmm() {
        assert_eq!(parse_hhmm("0930").unwrap(), "0930");
        assert_eq!(parse_hhmm("2359").unwrap(), "2359");
    }

    #[test]
    fn parse_rejects_invalid() {
        assert!(parse_hhmm("2460").is_err());
        assert!(parse_hhmm("9999").is_err());
        assert!(parse_hhmm("abc").is_err());
        assert!(parse_hhmm("123").is_err());
    }

    #[test]
    fn optional_empty_is_none() {
        assert_eq!(parse_optional_hhmm("").unwrap(), None);
        assert_eq!(parse_optional_hhmm("  ").unwrap(), None);
    }

    #[test]
    fn optional_expands_and_validates() {
        assert_eq!(
            parse_optional_hhmm("0930").unwrap().as_deref(),
            Some("0930")
        );
        assert_eq!(parse_optional_hhmm("now").unwrap().unwrap().len(), 4);
        assert!(parse_optional_hhmm("2460").is_err());
    }

    #[test]
    fn minutes_round_trip() {
        assert_eq!(hhmm_to_minutes("0000"), Some(0));
        assert_eq!(hhmm_to_minutes("0930"), Some(570));
        assert_eq!(hhmm_to_minutes("2359"), Some(1439));
        assert_eq!(minutes_to_hhmm(570), "0930");
        assert_eq!(minutes_to_hhmm(1439), "2359");
    }

    #[test]
    fn minutes_rejects_invalid() {
        assert_eq!(hhmm_to_minutes("2400"), None);
        assert_eq!(hhmm_to_minutes("0960"), None);
        assert_eq!(hhmm_to_minutes("930"), None);
        assert_eq!(hhmm_to_minutes("+930"), None);
        assert_eq!(hhmm_to_minutes("now"), None);
    }

    #[test]
    fn date_arg_parses_iso_dates() {
        assert_eq!(
            date_arg("2026-12-08").unwrap(),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
        );
        assert!(date_arg("2026-02-30").is_err());
        assert!(date_arg("12/08/2026").is_err());
        assert!(date_arg("").is_err());
    }

    #[test]
    fn arg_expands_now() {
        let s = hhmm_arg("now").unwrap();
        assert_eq!(s.len(), 4);
        assert!(s.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn arg_rejects_empty_and_invalid() {
        assert!(hhmm_arg("").is_err());
        assert!(hhmm_arg("930").is_err());
        assert!(hhmm_arg("2500").is_err());
    }
}
