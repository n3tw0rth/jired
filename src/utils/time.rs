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

pub fn hhmm_diff_hours(start: &str, stop: &str) -> Result<f32> {
    let start_mins = hhmm_to_minutes(start)
        .ok_or_else(|| KlockError::SessionError(format!("Invalid start time '{start}'.")))?;
    let stop_mins = hhmm_to_minutes(stop)
        .ok_or_else(|| KlockError::SessionError(format!("Invalid stop time '{stop}'.")))?;

    if stop_mins == start_mins {
        return Err(KlockError::SessionError(format!(
            "Start and stop are both {start}: under 1 minute, which Jira rejects. Stop at a later time."
        )));
    }
    if stop_mins < start_mins {
        return Err(KlockError::SessionError(
            "Stop time must be after start time.".to_string(),
        ));
    }

    Ok((stop_mins - start_mins) as f32 / 60.0)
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
    fn diff_rejects_backwards() {
        assert!(hhmm_diff_hours("1100", "0900").is_err());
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
