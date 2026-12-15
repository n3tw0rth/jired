pub mod clockify;
pub mod jira;

use async_trait::async_trait;
use chrono::{DateTime, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};

use crate::config::models::{ClockConfig, ClockPlatform, HistoryRecord, PendingEntry};
use crate::error::{KlockError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeEntry {
    pub task_id: String,
    #[serde(default)]
    pub issue_key: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    pub hours: f32,
    pub description: String,
    pub date: NaiveDate,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
}

impl From<&PendingEntry> for TimeEntry {
    fn from(e: &PendingEntry) -> Self {
        Self {
            task_id: e.task_id.clone(),
            issue_key: e.task_key.clone(),
            project_name: Some(e.platform_project_name.clone()),
            hours: e.hours,
            description: e.description.clone(),
            date: e.date,
            start_time: e.start_time.clone(),
            end_time: e.end_time.clone(),
        }
    }
}

impl From<&HistoryRecord> for TimeEntry {
    fn from(r: &HistoryRecord) -> Self {
        Self {
            task_id: r.task_id.clone(),
            issue_key: r.task_key.clone(),
            project_name: Some(r.platform_project_name.clone()),
            hours: r.hours,
            description: r.description.clone(),
            date: r.date,
            start_time: r.start_time.clone(),
            end_time: r.end_time.clone(),
        }
    }
}

#[async_trait]
pub trait Clock: Send + Sync {
    /// Writes the entry and returns the clock's ID for the new worklog.
    async fn log_time(&self, entry: &TimeEntry) -> Result<String>;
    /// ID of a worklog by me that matches the entry (same task, start and length), if any.
    async fn find_existing(&self, entry: &TimeEntry) -> Result<Option<String>>;
    /// Replaces worklog `remote_id` with `entry`'s times and description.
    async fn update_time(&self, remote_id: &str, entry: &TimeEntry) -> Result<()>;
    /// Deletes worklog `remote_id`. `entry` is the worklog as klock recorded it.
    async fn delete_time(&self, remote_id: &str, entry: &TimeEntry) -> Result<()>;
    /// Hours the authenticated user logged on `date`, across all their work on this clock.
    async fn get_logged_time(&self, date: NaiveDate) -> Result<f32>;
}

pub fn build_clock(config: &ClockConfig) -> Result<Box<dyn Clock>> {
    use crate::config::get_credential;
    let service = format!("klock-{}", config.id);
    let token = get_credential(&service, &config.email)?;
    match config.platform {
        ClockPlatform::Jira => Ok(Box::new(jira::JiraClock::new(
            config.base_url.clone(),
            config.email.clone(),
            token,
        ))),
        ClockPlatform::Clockify => Ok(Box::new(clockify::ClockifyClock::new(token))),
    }
}

/// Entry length in seconds, rounded to whole minutes.
///
/// `hours` is an f32, so `hours * 3600` can land just under the real value
/// (63 min -> 3779 s). Casting that truncates; rounding to the minute doesn't.
/// Clocks reject entries under 1 minute, so those error here instead.
pub fn entry_seconds(hours: f32) -> Result<i64> {
    let minutes = (f64::from(hours) * 60.0).round();
    if !minutes.is_finite() || minutes < 1.0 {
        return Err(KlockError::PlatformError(format!(
            "Entry is under 1 minute ({hours}h); clocks need at least 1 minute. Fix it with `klock pending edit <idx> --hours H` or remove it."
        )));
    }
    Ok(minutes as i64 * 60)
}

/// When the entry starts, in the local time zone. Errors instead of guessing when the
/// start time is missing or invalid, so a bad entry never becomes a 09:00 worklog.
pub fn entry_start(date: NaiveDate, start_time: Option<&str>) -> Result<DateTime<Local>> {
    let raw = start_time.ok_or_else(|| {
        KlockError::PlatformError(
            "Entry has no start time. Set one with `klock pending edit <idx> --start HHMM`."
                .to_string(),
        )
    })?;
    let minutes = crate::utils::time::hhmm_to_minutes(raw).ok_or_else(|| {
        KlockError::PlatformError(format!(
            "Invalid start time '{raw}'. Fix it with `klock pending edit <idx> --start HHMM`."
        ))
    })?;
    let naive = date
        .and_hms_opt(minutes / 60, minutes % 60, 0)
        .ok_or_else(|| KlockError::PlatformError(format!("Invalid time {raw}")))?;
    Local
        .from_local_datetime(&naive)
        .single()
        .ok_or_else(|| KlockError::PlatformError("Could not localize start datetime".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
    }

    #[test]
    fn seconds_are_exact_for_every_whole_minute() {
        for m in 1..24 * 60 {
            let hours = m as f32 / 60.0;
            assert_eq!(entry_seconds(hours).unwrap(), i64::from(m) * 60, "{m} min");
        }
    }

    #[test]
    fn seconds_round_to_nearest_minute() {
        // 1.33 h = 79.8 min -> 80 min.
        assert_eq!(entry_seconds(1.33).unwrap(), 80 * 60);
        // 0.0125 h = 0.75 min -> 1 min.
        assert_eq!(entry_seconds(0.0125).unwrap(), 60);
    }

    #[test]
    fn seconds_reject_under_one_minute() {
        assert!(entry_seconds(0.0).is_err());
        assert!(entry_seconds(0.005).is_err());
        assert!(entry_seconds(-1.0).is_err());
        assert!(entry_seconds(f32::NAN).is_err());
        assert!(entry_seconds(f32::INFINITY).is_err());
    }

    #[test]
    fn start_uses_date_and_time() {
        let s = entry_start(date(), Some("0930")).unwrap();
        assert_eq!(s.date_naive(), date());
        assert_eq!((s.hour(), s.minute(), s.second()), (9, 30, 0));
    }

    #[test]
    fn start_rejects_missing_now_and_garbage() {
        assert!(entry_start(date(), None).is_err());
        assert!(entry_start(date(), Some("now")).is_err());
        assert!(entry_start(date(), Some("")).is_err());
        assert!(entry_start(date(), Some("2500")).is_err());
        assert!(entry_start(date(), Some("+930")).is_err());
    }

    #[test]
    fn time_entry_from_pending_and_history_match() {
        let pending = PendingEntry {
            idx: 1,
            clock_ids: vec!["jira".into()],
            pushed_clock_ids: Vec::new(),
            clock_id: None,
            project_code: "JP".into(),
            platform_project_name: "Project".into(),
            task_id: "10001".into(),
            task_key: Some("JP-1".into()),
            task_title: "Task".into(),
            description: "Did things".into(),
            date: date(),
            start_time: Some("0900".into()),
            end_time: Some("1000".into()),
            hours: 1.0,
        };
        let mut history = crate::config::models::HistoryStore::default();
        history.record(&pending, "jira", "500".into());
        let a = TimeEntry::from(&pending);
        let b = TimeEntry::from(&history.records[0]);
        assert_eq!(a.task_id, b.task_id);
        assert_eq!(a.issue_key, b.issue_key);
        assert_eq!(a.project_name.as_deref(), Some("Project"));
        assert_eq!(a.description, b.description);
        assert_eq!((a.date, a.hours), (b.date, b.hours));
        assert_eq!(a.start_time, b.start_time);
    }
}
