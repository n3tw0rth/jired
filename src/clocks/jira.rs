use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, FixedOffset, NaiveDate};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};

use super::{entry_seconds, entry_start, Clock, TimeEntry};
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
struct CreatedWorklog {
    id: String,
}

#[derive(Deserialize)]
struct WorklogEntry {
    #[serde(default)]
    id: String,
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

impl JiraClock {
    /// Sends a worklog write (POST/PUT/DELETE) and returns the response body.
    async fn write(
        &self,
        method: Method,
        path: &str,
        body: Option<&WorklogBody>,
    ) -> Result<String> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self
            .client
            .request(method.clone(), &url)
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json");
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira {method} {path} failed {status}: {text}"
            )));
        }
        Ok(text)
    }
}

#[async_trait]
impl Clock for JiraClock {
    async fn log_time(&self, entry: &TimeEntry) -> Result<String> {
        let body = worklog_body(entry)?;
        let path = format!("/rest/api/3/issue/{}/worklog", entry.task_id);
        let text = self.write(Method::POST, &path, Some(&body)).await?;
        let created: CreatedWorklog = serde_json::from_str(&text).map_err(|e| {
            KlockError::PlatformError(format!(
                "Jira created the worklog but its ID could not be read ({e}). Check the issue before pushing again."
            ))
        })?;
        Ok(created.id)
    }

    async fn find_existing(&self, entry: &TimeEntry) -> Result<Option<String>> {
        let started = entry_start(entry.date, entry.start_time.as_deref())?.fixed_offset();
        let seconds = entry_seconds(entry.hours)?;
        let me: Myself = self.get_json("/rest/api/3/myself", &[]).await?;
        let worklogs = self.worklogs_near(&entry.task_id, entry.date).await?;
        Ok(matching_worklog(
            &worklogs,
            &me.account_id,
            started,
            seconds,
        ))
    }

    async fn update_time(&self, remote_id: &str, entry: &TimeEntry) -> Result<()> {
        let body = worklog_body(entry)?;
        let path = format!("/rest/api/3/issue/{}/worklog/{remote_id}", entry.task_id);
        self.write(Method::PUT, &path, Some(&body)).await.map(drop)
    }

    async fn delete_time(&self, remote_id: &str, entry: &TimeEntry) -> Result<()> {
        let path = format!("/rest/api/3/issue/{}/worklog/{remote_id}", entry.task_id);
        self.write(Method::DELETE, &path, None).await.map(drop)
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
}

fn worklog_body(entry: &TimeEntry) -> Result<WorklogBody> {
    let seconds = entry_seconds(entry.hours)?;
    let started = entry_start(entry.date, entry.start_time.as_deref())?;
    Ok(WorklogBody {
        time_spent_seconds: seconds,
        started: format_started(started.fixed_offset()),
        comment: serde_json::json!({
            "type": "doc",
            "version": 1,
            "content": [{"type": "paragraph", "content": [{"type": "text", "text": entry.description}]}]
        }),
    })
}

/// Jira's `started` format, e.g. `2026-12-08T09:00:00.000+0530`.
fn format_started(t: DateTime<FixedOffset>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3f%z").to_string()
}

fn parse_started(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.3f%z").ok()
}

/// ID of my worklog that starts at the same instant (in any time zone) and has the
/// same length. Jira shows `started` in the user's profile time zone, so compare instants.
fn matching_worklog(
    worklogs: &[WorklogEntry],
    account_id: &str,
    started: DateTime<FixedOffset>,
    seconds: i64,
) -> Option<String> {
    worklogs
        .iter()
        .filter(|w| w.author.as_ref().and_then(|a| a.account_id.as_deref()) == Some(account_id))
        .filter(|w| w.time_spent_seconds == seconds)
        .find(|w| parse_started(&w.started) == Some(started))
        .map(|w| w.id.clone())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
    }

    fn worklog(account: Option<&str>, started: &str, seconds: i64) -> WorklogEntry {
        WorklogEntry {
            id: format!("{account:?}-{started}"),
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

    fn at(s: &str) -> DateTime<FixedOffset> {
        parse_started(s).unwrap()
    }

    #[test]
    fn started_round_trips_jira_format() {
        let s = "2026-12-08T09:00:00.000+0530";
        assert_eq!(format_started(at(s)), s);
        assert!(parse_started("2026-12-08 09:00").is_none());
    }

    #[test]
    fn finds_my_worklog_with_same_start_and_length() {
        let mut mine = worklog(Some("me"), "2026-12-08T09:00:00.000+0530", 3600);
        mine.id = "500".into();
        let logs = vec![
            worklog(Some("someone"), "2026-12-08T09:00:00.000+0530", 3600),
            worklog(Some("me"), "2026-12-08T09:00:00.000+0530", 1800),
            worklog(Some("me"), "2026-12-08T09:30:00.000+0530", 3600),
            mine,
        ];
        assert_eq!(
            matching_worklog(&logs, "me", at("2026-12-08T09:00:00.000+0530"), 3600).as_deref(),
            Some("500")
        );
    }

    #[test]
    fn match_compares_instants_across_time_zones() {
        // Jira shows the worklog in the profile's zone (UTC here); klock posted +0530.
        let mut w = worklog(Some("me"), "2026-12-08T03:30:00.000+0000", 3600);
        w.id = "501".into();
        assert_eq!(
            matching_worklog(&[w], "me", at("2026-12-08T09:00:00.000+0530"), 3600).as_deref(),
            Some("501")
        );
    }

    #[test]
    fn no_match_returns_none() {
        let logs = vec![worklog(Some("me"), "2026-12-08T10:00:00.000+0530", 3600)];
        assert!(matching_worklog(&logs, "me", at("2026-12-08T09:00:00.000+0530"), 3600).is_none());
        assert!(matching_worklog(&[], "me", at("2026-12-08T09:00:00.000+0530"), 3600).is_none());
    }

    #[test]
    fn created_worklog_id_parses() {
        let w: CreatedWorklog =
            serde_json::from_str(r#"{"id":"10500","issueId":"10001","timeSpentSeconds":3600}"#)
                .unwrap();
        assert_eq!(w.id, "10500");
    }

    #[test]
    fn body_uses_rounded_seconds_and_local_start() {
        let entry = TimeEntry {
            task_id: "10001".into(),
            issue_key: Some("JP-1".into()),
            project_name: None,
            hours: 63.0 / 60.0,
            description: "Did things".into(),
            date: date(),
            start_time: Some("2330".into()),
            end_time: Some("0033".into()),
        };
        let body = worklog_body(&entry).unwrap();
        assert_eq!(body.time_spent_seconds, 63 * 60);
        assert!(
            body.started.starts_with("2026-12-08T23:30:00.000"),
            "{}",
            body.started
        );
        assert_eq!(
            body.comment["content"][0]["content"][0]["text"],
            "Did things"
        );
    }

    #[test]
    fn body_rejects_missing_start() {
        let entry = TimeEntry {
            task_id: "10001".into(),
            issue_key: None,
            project_name: None,
            hours: 1.0,
            description: String::new(),
            date: date(),
            start_time: None,
            end_time: None,
        };
        assert!(worklog_body(&entry).is_err());
    }
}

/// HTTP tests against a local mock server (no real Jira).
#[cfg(test)]
mod http_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ISSUE: &str = "/rest/api/3/issue/10001/worklog";

    fn date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
    }

    fn entry() -> TimeEntry {
        TimeEntry {
            task_id: "10001".into(),
            issue_key: Some("JP-1".into()),
            project_name: Some("Project".into()),
            hours: 1.5,
            description: "Did things".into(),
            date: date(),
            start_time: Some("0900".into()),
            end_time: Some("1030".into()),
        }
    }

    /// `started` as klock sends it for `entry()`, in the test machine's time zone.
    fn started() -> String {
        format_started(entry_start(date(), Some("0900")).unwrap().fixed_offset())
    }

    async fn clock(server: &MockServer) -> JiraClock {
        JiraClock::new(server.uri(), "me@example.invalid".into(), "token".into())
    }

    fn basic_auth() -> String {
        format!("Basic {}", STANDARD.encode("me@example.invalid:token"))
    }

    async fn mock_myself(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "accountId": "me" })))
            .mount(server)
            .await;
    }

    fn worklog_json(id: &str, account: &str, started: &str, seconds: i64) -> serde_json::Value {
        json!({
            "id": id,
            "author": { "accountId": account },
            "started": started,
            "timeSpentSeconds": seconds
        })
    }

    #[tokio::test]
    async fn log_time_posts_worklog_and_returns_its_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(ISSUE))
            .and(header("Authorization", basic_auth().as_str()))
            .and(body_partial_json(json!({
                "timeSpentSeconds": 5400,
                "started": started(),
                "comment": { "type": "doc", "version": 1 }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "777" })))
            .expect(1)
            .mount(&server)
            .await;

        let id = clock(&server).await.log_time(&entry()).await.unwrap();
        assert_eq!(id, "777");
    }

    #[tokio::test]
    async fn log_time_reports_jira_error_status_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(ISSUE))
            .respond_with(ResponseTemplate::new(400).set_body_string("Worklog must not be null"))
            .mount(&server)
            .await;

        let err = clock(&server)
            .await
            .log_time(&entry())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("400"), "{err}");
        assert!(err.contains("Worklog must not be null"), "{err}");
    }

    #[tokio::test]
    async fn log_time_without_id_in_response_says_to_check_jira() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(ISSUE))
            .respond_with(ResponseTemplate::new(201).set_body_string("{}"))
            .mount(&server)
            .await;

        let err = clock(&server)
            .await
            .log_time(&entry())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Check the issue"), "{err}");
    }

    #[tokio::test]
    async fn find_existing_returns_my_matching_worklog() {
        let server = MockServer::start().await;
        mock_myself(&server).await;
        let (after, before) = started_window_ms(date());
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .and(query_param("startedAfter", after.to_string()))
            .and(query_param("startedBefore", before.to_string()))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 3,
                "worklogs": [
                    worklog_json("1", "someone-else", &started(), 5400),
                    worklog_json("2", "me", &started(), 3600),
                    worklog_json("3", "me", &started(), 5400)
                ]
            })))
            .mount(&server)
            .await;

        let found = clock(&server).await.find_existing(&entry()).await.unwrap();
        assert_eq!(found.as_deref(), Some("3"));
    }

    #[tokio::test]
    async fn find_existing_reads_every_worklog_page() {
        let server = MockServer::start().await;
        mock_myself(&server).await;
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .and(query_param("startAt", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 2,
                "worklogs": [worklog_json("1", "me", &started(), 60)]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .and(query_param("startAt", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 1,
                "total": 2,
                "worklogs": [worklog_json("2", "me", &started(), 5400)]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let found = clock(&server).await.find_existing(&entry()).await.unwrap();
        assert_eq!(found.as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn find_existing_returns_none_when_nothing_matches() {
        let server = MockServer::start().await;
        mock_myself(&server).await;
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 0,
                "worklogs": []
            })))
            .mount(&server)
            .await;

        let found = clock(&server).await.find_existing(&entry()).await.unwrap();
        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn find_existing_fails_when_lookup_fails() {
        let server = MockServer::start().await;
        mock_myself(&server).await;
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        assert!(clock(&server).await.find_existing(&entry()).await.is_err());
    }

    #[tokio::test]
    async fn update_time_puts_new_times() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path(format!("{ISSUE}/777")))
            .and(body_partial_json(json!({
                "timeSpentSeconds": 5400,
                "started": started()
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "777" })))
            .expect(1)
            .mount(&server)
            .await;

        clock(&server)
            .await
            .update_time("777", &entry())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_time_deletes_the_worklog() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path(format!("{ISSUE}/777")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        clock(&server)
            .await
            .delete_time("777", &entry())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_time_reports_missing_worklog() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path(format!("{ISSUE}/777")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let err = clock(&server)
            .await
            .delete_time("777", &entry())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("404"), "{err}");
    }

    #[tokio::test]
    async fn logged_time_sums_my_worklogs_across_search_pages() {
        let server = MockServer::start().await;
        mock_myself(&server).await;
        let jql = worklog_jql(date());
        // Page 1 has no token in the request; page 2 is asked for with the token.
        Mock::given(method("GET"))
            .and(path("/rest/api/3/search/jql"))
            .and(query_param("jql", jql.as_str()))
            .and(query_param("nextPageToken", "p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [{ "id": "10002" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/search/jql"))
            .and(query_param("jql", jql.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [{ "id": "10001" }],
                "nextPageToken": "p2"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(ISSUE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 3,
                "worklogs": [
                    worklog_json("1", "me", "2026-12-08T09:00:00.000+0530", 3600),
                    worklog_json("2", "someone-else", "2026-12-08T09:00:00.000+0530", 3600),
                    worklog_json("3", "me", "2026-12-07T09:00:00.000+0530", 3600)
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/10002/worklog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0,
                "total": 1,
                "worklogs": [worklog_json("4", "me", "2026-12-08T14:00:00.000+0530", 1800)]
            })))
            .mount(&server)
            .await;

        let hours = clock(&server).await.get_logged_time(date()).await.unwrap();
        assert_eq!(hours, 1.5);
    }
}
