use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{NaiveDate, TimeZone};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::{Clock, TimeEntry};
use crate::error::{KlockError, Result};

pub struct JiraClock {
    base_url: String,
    auth_header: String,
    client: Client,
}

impl JiraClock {
    pub fn new(base_url: String, email: String, api_token: String) -> Self {
        let creds = format!("{email}:{api_token}");
        let auth_header = format!("Basic {}", STANDARD.encode(creds.as_bytes()));
        Self {
            base_url,
            auth_header,
            client: Client::new(),
        }
    }
}

#[derive(Serialize)]
struct WorklogBody {
    #[serde(rename = "timeSpentSeconds")]
    time_spent_seconds: i64,
    started: String,
    comment: serde_json::Value,
}

#[derive(Deserialize)]
struct WorklogPage {
    worklogs: Vec<WorklogEntry>,
}

#[derive(Deserialize)]
struct WorklogEntry {
    #[serde(rename = "timeSpentSeconds")]
    time_spent_seconds: i64,
    started: String,
}

#[async_trait]
impl Clock for JiraClock {
    async fn log_time(&self, entry: &TimeEntry) -> Result<()> {
        let seconds = worklog_seconds(entry.hours)?;

        let started = worklog_started(entry.date, entry.start_time.as_deref())?;

        let body = WorklogBody {
            time_spent_seconds: seconds,
            started,
            comment: serde_json::json!({
                "type": "doc",
                "version": 1,
                "content": [{"type": "paragraph", "content": [{"type": "text", "text": entry.description}]}]
            }),
        };

        let url = format!(
            "{}/rest/api/3/issue/{}/worklog",
            self.base_url, entry.task_id
        );
        let resp = self
            .client
            .post(&url)
            .header("Authorization", &self.auth_header)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira worklog failed {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }
        Ok(())
    }

    async fn get_logged_time(&self, task_id: &str, date: NaiveDate) -> Result<f32> {
        let url = format!("{}/rest/api/3/issue/{}/worklog", self.base_url, task_id);
        let resp = self
            .client
            .get(&url)
            .header("Authorization", &self.auth_header)
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira worklog GET failed {}",
                resp.status()
            )));
        }

        let page: WorklogPage = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        let total_seconds: i64 = page
            .worklogs
            .iter()
            .filter(|w| w.started.starts_with(&date.format("%Y-%m-%d").to_string()))
            .map(|w| w.time_spent_seconds)
            .sum();

        Ok(total_seconds as f32 / 3600.0)
    }

    fn platform_name(&self) -> &str {
        "Jira"
    }
}

/// Worklog length in seconds, rounded to whole minutes.
///
/// `hours` is an f32, so `hours * 3600` can land just under the real value
/// (63 min -> 3779 s). Casting that truncates; rounding to the minute doesn't.
/// Jira rejects worklogs under 1 minute, so those error here instead.
fn worklog_seconds(hours: f32) -> Result<i64> {
    let minutes = (f64::from(hours) * 60.0).round();
    if !minutes.is_finite() || minutes < 1.0 {
        return Err(KlockError::PlatformError(format!(
            "Entry is under 1 minute ({hours}h); Jira needs at least 1 minute. Fix it with `klock pending edit <idx> --hours H` or remove it."
        )));
    }
    Ok(minutes as i64 * 60)
}

/// Builds the worklog `started` timestamp. Errors instead of guessing when the
/// start time is missing or invalid, so a bad entry never becomes a 09:00 worklog.
fn worklog_started(date: NaiveDate, start_time: Option<&str>) -> Result<String> {
    let raw = start_time.ok_or_else(|| {
        KlockError::PlatformError(
            "Entry has no start time. Set one with `klock pending edit <idx> --start HHMM`."
                .to_string(),
        )
    })?;
    let (hour, minute) = parse_hhmm(raw).ok_or_else(|| {
        KlockError::PlatformError(format!(
            "Invalid start time '{raw}'. Fix it with `klock pending edit <idx> --start HHMM`."
        ))
    })?;

    let naive = date
        .and_hms_opt(hour, minute, 0)
        .ok_or_else(|| KlockError::PlatformError(format!("Invalid time {hour:02}{minute:02}")))?;

    chrono::Local
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S.000%z").to_string())
        .ok_or_else(|| KlockError::PlatformError("Could not localize start datetime".to_string()))
}

fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    if s.len() != 4 || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h = s.get(0..2)?.parse::<u32>().ok()?;
    let m = s.get(2..4)?.parse::<u32>().ok()?;
    if h < 24 && m < 60 {
        Some((h, m))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
    }

    #[test]
    fn seconds_are_exact_for_every_whole_minute() {
        for m in 1..24 * 60 {
            let hours = m as f32 / 60.0;
            assert_eq!(
                worklog_seconds(hours).unwrap(),
                i64::from(m) * 60,
                "{m} min"
            );
        }
    }

    #[test]
    fn seconds_round_to_nearest_minute() {
        // 1.33 h = 79.8 min -> 80 min.
        assert_eq!(worklog_seconds(1.33).unwrap(), 80 * 60);
        // 0.0125 h = 0.75 min -> 1 min.
        assert_eq!(worklog_seconds(0.0125).unwrap(), 60);
    }

    #[test]
    fn seconds_reject_under_one_minute() {
        assert!(worklog_seconds(0.0).is_err());
        assert!(worklog_seconds(0.005).is_err());
        assert!(worklog_seconds(-1.0).is_err());
        assert!(worklog_seconds(f32::NAN).is_err());
        assert!(worklog_seconds(f32::INFINITY).is_err());
    }

    #[test]
    fn started_uses_start_time() {
        let s = worklog_started(date(), Some("0930")).unwrap();
        assert!(s.starts_with("2026-12-08T09:30:00.000"), "{s}");
    }

    #[test]
    fn started_rejects_missing() {
        assert!(worklog_started(date(), None).is_err());
    }

    #[test]
    fn started_rejects_now_and_garbage() {
        assert!(worklog_started(date(), Some("now")).is_err());
        assert!(worklog_started(date(), Some("")).is_err());
        assert!(worklog_started(date(), Some("2500")).is_err());
        assert!(worklog_started(date(), Some("+930")).is_err());
    }
}
