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
struct Myself {
    #[serde(rename = "accountId")]
    account_id: String,
}

#[derive(Deserialize)]
struct SearchPage {
    issues: Vec<SearchIssue>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct SearchIssue {
    id: String,
}

#[derive(Deserialize)]
struct WorklogPage {
    #[serde(rename = "startAt")]
    start_at: u32,
    total: u32,
    worklogs: Vec<WorklogEntry>,
}

#[derive(Deserialize)]
struct WorklogEntry {
    author: Option<WorklogAuthor>,
    #[serde(rename = "timeSpentSeconds")]
    time_spent_seconds: i64,
    started: String,
}

#[derive(Deserialize)]
struct WorklogAuthor {
    #[serde(rename = "accountId")]
    account_id: Option<String>,
}

impl JiraClock {
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .client
            .get(&url)
            .query(query)
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira GET {path} failed {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }
        resp.json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))
    }

    /// IDs of issues that have a worklog by the current user on `date`.
    async fn issues_i_logged_on(&self, date: NaiveDate) -> Result<Vec<String>> {
        let jql = worklog_jql(date);
        let mut ids = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![
                ("jql", jql.clone()),
                ("fields", "id".to_string()),
                ("maxResults", "100".to_string()),
            ];
            if let Some(t) = &token {
                query.push(("nextPageToken", t.clone()));
            }
            let page: SearchPage = self.get_json("/rest/api/3/search/jql", &query).await?;
            ids.extend(page.issues.into_iter().map(|i| i.id));
            match page.next_page_token {
                Some(t) if Some(&t) != token.as_ref() => token = Some(t),
                _ => return Ok(ids),
            }
        }
    }

    /// All worklogs on an issue started near `date` (a day either side, so the
    /// user's Jira time zone can't push one out of the window).
    async fn worklogs_near(&self, issue_id: &str, date: NaiveDate) -> Result<Vec<WorklogEntry>> {
        let (after, before) = started_window_ms(date);
        let path = format!("/rest/api/3/issue/{issue_id}/worklog");
        let mut worklogs = Vec::new();
        loop {
            let query = [
                ("startAt", worklogs.len().to_string()),
                ("maxResults", "5000".to_string()),
                ("startedAfter", after.to_string()),
                ("startedBefore", before.to_string()),
            ];
            let page: WorklogPage = self.get_json(&path, &query).await?;
            let got = page.worklogs.len() as u32;
            worklogs.extend(page.worklogs);
            if got == 0 || page.start_at + got >= page.total {
                return Ok(worklogs);
            }
        }
    }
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

    async fn get_logged_time(&self, date: NaiveDate) -> Result<f32> {
        let me: Myself = self.get_json("/rest/api/3/myself", &[]).await?;
        let mut total_seconds = 0;
        for issue_id in self.issues_i_logged_on(date).await? {
            let worklogs = self.worklogs_near(&issue_id, date).await?;
            total_seconds += my_seconds_on(&worklogs, &me.account_id, date);
        }
        Ok(total_seconds as f32 / 3600.0)
    }

    fn platform_name(&self) -> &str {
        "Jira"
    }
}

fn worklog_jql(date: NaiveDate) -> String {
    format!(
        "worklogAuthor = currentUser() AND worklogDate = \"{}\"",
        date.format("%Y-%m-%d")
    )
}

/// `startedAfter`/`startedBefore` (epoch ms) from the day before `date` to the day after.
fn started_window_ms(date: NaiveDate) -> (i64, i64) {
    let ms = |d: NaiveDate| {
        d.and_time(chrono::NaiveTime::MIN)
            .and_utc()
            .timestamp_millis()
    };
    (
        ms(date - chrono::Days::new(1)),
        ms(date + chrono::Days::new(2)),
    )
}

/// Seconds `account_id` logged on `date`. `started` carries the user's Jira time zone,
/// so its date part is the same day `worklogDate` matches on.
fn my_seconds_on(worklogs: &[WorklogEntry], account_id: &str, date: NaiveDate) -> i64 {
    let day = date.format("%Y-%m-%d").to_string();
    worklogs
        .iter()
        .filter(|w| w.author.as_ref().and_then(|a| a.account_id.as_deref()) == Some(account_id))
        .filter(|w| w.started.starts_with(&day))
        .map(|w| w.time_spent_seconds)
        .sum()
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

    fn worklog(account: Option<&str>, started: &str, seconds: i64) -> WorklogEntry {
        WorklogEntry {
            author: Some(WorklogAuthor {
                account_id: account.map(String::from),
            }),
            time_spent_seconds: seconds,
            started: started.to_string(),
        }
    }

    #[test]
    fn jql_finds_my_worklogs_on_the_date() {
        assert_eq!(
            worklog_jql(date()),
            "worklogAuthor = currentUser() AND worklogDate = \"2026-12-08\""
        );
    }

    #[test]
    fn window_covers_a_day_either_side() {
        let (after, before) = started_window_ms(date());
        // 2026-12-07T00:00Z and 2026-12-10T00:00Z.
        assert_eq!(after, 1_796_601_600_000);
        assert_eq!(before, 1_796_860_800_000);
    }

    #[test]
    fn sums_only_my_worklogs_on_the_date() {
        let logs = vec![
            worklog(Some("me"), "2026-12-08T09:00:00.000+0530", 3600),
            worklog(Some("me"), "2026-12-08T14:00:00.000+0530", 1800),
            worklog(Some("someone"), "2026-12-08T10:00:00.000+0530", 7200),
            worklog(Some("me"), "2026-12-07T23:30:00.000+0530", 600),
            worklog(Some("me"), "2026-12-09T00:10:00.000+0530", 600),
            worklog(None, "2026-12-08T11:00:00.000+0530", 900),
        ];
        assert_eq!(my_seconds_on(&logs, "me", date()), 5400);
    }

    #[test]
    fn worklog_page_parses_jira_response() {
        let json = r#"{"startAt":0,"maxResults":5000,"total":1,"worklogs":[
            {"author":{"accountId":"me","displayName":"Me"},"started":"2026-12-08T09:00:00.000+0530",
             "timeSpentSeconds":3600,"id":"1"}]}"#;
        let page: WorklogPage = serde_json::from_str(json).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(my_seconds_on(&page.worklogs, "me", date()), 3600);
    }

    #[test]
    fn search_page_parses_last_page() {
        let page: SearchPage =
            serde_json::from_str(r#"{"issues":[{"id":"10001"}],"isLast":true}"#).unwrap();
        assert_eq!(page.issues[0].id, "10001");
        assert!(page.next_page_token.is_none());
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
