use async_trait::async_trait;
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde::{Deserialize, Serialize};

use super::{entry_seconds, entry_start, Clock, TimeEntry};
use crate::error::{KlockError, Result};

const DEFAULT_API: &str = "https://api.clockify.me/api/v1";

pub struct ClockifyClock {
    base_url: String,
    api_key: String,
    client: Client,
}

#[derive(Serialize)]
struct ClockifyTimeEntry {
    start: String,
    end: String,
    description: String,
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
}

#[derive(Deserialize)]
struct CreatedEntry {
    id: String,
}

#[derive(Deserialize)]
struct ClockifyEntry {
    #[serde(default)]
    id: String,
    #[serde(rename = "timeInterval")]
    time_interval: TimeInterval,
}

#[derive(Deserialize)]
struct TimeInterval {
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    end: Option<String>,
    duration: Option<String>,
}

impl ClockifyClock {
    pub fn new(api_key: String) -> Self {
        Self::with_base_url(DEFAULT_API.to_string(), api_key)
    }

    /// `base_url` has no trailing slash, e.g. `https://api.clockify.me/api/v1`.
    pub fn with_base_url(base_url: String, api_key: String) -> Self {
        Self {
            base_url,
            api_key,
            client: Client::new(),
        }
    }

    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client
            .request(method, url)
            .header("X-Api-Key", &self.api_key)
    }

    async fn send(&self, req: RequestBuilder, what: &str) -> Result<Response> {
        let resp = req
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Clockify {what} failed {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }
        Ok(resp)
    }

    async fn json<T: serde::de::DeserializeOwned>(resp: Response) -> Result<T> {
        resp.json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))
    }

    async fn get_workspace_id(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Workspace {
            id: String,
        }
        let resp = self
            .send(
                self.request(Method::GET, &format!("{}/workspaces", self.base_url)),
                "workspaces",
            )
            .await?;
        let workspaces: Vec<Workspace> = Self::json(resp).await?;
        workspaces
            .into_iter()
            .next()
            .map(|w| w.id)
            .ok_or_else(|| KlockError::PlatformError("No Clockify workspaces found".to_string()))
    }

    async fn get_user_id(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct User {
            id: String,
        }
        let resp = self
            .send(
                self.request(Method::GET, &format!("{}/user", self.base_url)),
                "user",
            )
            .await?;
        let user: User = Self::json(resp).await?;
        Ok(user.id)
    }

    async fn find_project_id_by_name(
        &self,
        workspace_id: &str,
        name: &str,
    ) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct ClockifyProject {
            id: String,
            name: String,
        }
        let req = self
            .request(
                Method::GET,
                &format!("{}/workspaces/{workspace_id}/projects", self.base_url),
            )
            .query(&[("name", name), ("page-size", "50")]);
        let resp = self.send(req, "project lookup").await?;
        let projects: Vec<ClockifyProject> = Self::json(resp).await?;
        Ok(projects
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.id))
    }

    /// My time entries that start between `from` and `to`.
    async fn my_entries(
        &self,
        workspace_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<ClockifyEntry>> {
        let user_id = self.get_user_id().await?;
        let req = self
            .request(
                Method::GET,
                &format!(
                    "{}/workspaces/{workspace_id}/user/{user_id}/time-entries",
                    self.base_url
                ),
            )
            .query(&[
                ("start", format_utc(from)),
                ("end", format_utc(to)),
                ("page-size", "1000".to_string()),
            ]);
        let resp = self.send(req, "time entries").await?;
        Self::json(resp).await
    }

    async fn body(&self, workspace_id: &str, entry: &TimeEntry) -> Result<ClockifyTimeEntry> {
        let (start, end) = entry_interval(entry)?;
        let project_id = match entry.project_name.as_deref() {
            Some(name) if !name.is_empty() => {
                self.find_project_id_by_name(workspace_id, name).await?
            }
            _ => None,
        };
        Ok(ClockifyTimeEntry {
            start: format_utc(start),
            end: format_utc(end),
            description: description(entry),
            project_id,
        })
    }
}

#[async_trait]
impl Clock for ClockifyClock {
    async fn log_time(&self, entry: &TimeEntry) -> Result<String> {
        let workspace_id = self.get_workspace_id().await?;
        let body = self.body(&workspace_id, entry).await?;
        let req = self
            .request(
                Method::POST,
                &format!("{}/workspaces/{workspace_id}/time-entries", self.base_url),
            )
            .json(&body);
        let resp = self.send(req, "create entry").await?;
        let created: CreatedEntry = Self::json(resp).await.map_err(|e| {
            KlockError::PlatformError(format!(
                "Clockify created the entry but its ID could not be read ({e}). Check Clockify before pushing again."
            ))
        })?;
        Ok(created.id)
    }

    async fn find_existing(&self, entry: &TimeEntry) -> Result<Option<String>> {
        let (start, end) = entry_interval(entry)?;
        let workspace_id = self.get_workspace_id().await?;
        let window = chrono::Duration::hours(1);
        let entries = self
            .my_entries(&workspace_id, start - window, start + window)
            .await?;
        Ok(matching_entry(&entries, start, end))
    }

    async fn update_time(&self, remote_id: &str, entry: &TimeEntry) -> Result<()> {
        let workspace_id = self.get_workspace_id().await?;
        let body = self.body(&workspace_id, entry).await?;
        let req = self
            .request(
                Method::PUT,
                &format!(
                    "{}/workspaces/{workspace_id}/time-entries/{remote_id}",
                    self.base_url
                ),
            )
            .json(&body);
        self.send(req, "update entry").await.map(drop)
    }

    async fn delete_time(&self, remote_id: &str, _entry: &TimeEntry) -> Result<()> {
        let workspace_id = self.get_workspace_id().await?;
        let req = self.request(
            Method::DELETE,
            &format!(
                "{}/workspaces/{workspace_id}/time-entries/{remote_id}",
                self.base_url
            ),
        );
        self.send(req, "delete entry").await.map(drop)
    }

    async fn get_logged_time(&self, date: NaiveDate) -> Result<f32> {
        let workspace_id = self.get_workspace_id().await?;
        let (from, to) = local_day_utc(date)?;
        let entries = self.my_entries(&workspace_id, from, to).await?;
        let seconds: i64 = entries
            .iter()
            .filter_map(|e| e.time_interval.duration.as_deref())
            .filter_map(parse_iso_duration)
            .sum();
        Ok(seconds as f32 / 3600.0)
    }
}

/// Start and end in UTC: the local start time, plus the entry's length in whole minutes.
/// The end can fall on the next day.
fn entry_interval(entry: &TimeEntry) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    let start = entry_start(entry.date, entry.start_time.as_deref())?.with_timezone(&Utc);
    let end = start + chrono::Duration::seconds(entry_seconds(entry.hours)?);
    Ok((start, end))
}

fn format_utc(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `[KEY] description`, as the Clockify Jira app shows linked entries.
fn description(entry: &TimeEntry) -> String {
    match entry.issue_key.as_deref() {
        Some(key) if !entry.description.starts_with(&format!("[{key}]")) => {
            format!("[{key}] {}", entry.description)
        }
        _ => entry.description.clone(),
    }
}

/// ID of the entry with the same start and end instant. The description isn't compared:
/// an entry synced from Jira at the same time is the same work.
fn matching_entry(
    entries: &[ClockifyEntry],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Option<String> {
    let parse = |s: &Option<String>| {
        s.as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    entries
        .iter()
        .find(|e| {
            parse(&e.time_interval.start) == Some(start) && parse(&e.time_interval.end) == Some(end)
        })
        .map(|e| e.id.clone())
}

/// The local calendar day `date`, as a UTC range.
fn local_day_utc(date: NaiveDate) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    let local = |d: NaiveDate| {
        Local
            .from_local_datetime(&d.and_time(chrono::NaiveTime::MIN))
            .earliest()
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| KlockError::PlatformError(format!("Could not localize {d}")))
    };
    Ok((local(date)?, local(date + chrono::Days::new(1))?))
}

/// Seconds in an ISO 8601 duration such as `PT1H30M` or `PT45M10S`.
fn parse_iso_duration(s: &str) -> Option<i64> {
    let mut rest = s.strip_prefix("PT")?;
    if rest.is_empty() {
        return None;
    }
    let mut seconds = 0i64;
    for (unit, factor) in [('H', 3600), ('M', 60), ('S', 1)] {
        if let Some(i) = rest.find(unit) {
            let n: f64 = rest[..i].parse().ok()?;
            seconds += (n * factor as f64).round() as i64;
            rest = &rest[i + 1..];
        }
    }
    rest.is_empty().then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(start: Option<&str>, hours: f32) -> TimeEntry {
        TimeEntry {
            task_id: "10001".into(),
            issue_key: Some("JP-1".into()),
            project_name: Some("Project".into()),
            hours,
            description: "Did things".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
            start_time: start.map(String::from),
            end_time: None,
        }
    }

    #[test]
    fn interval_is_local_start_plus_length_in_utc() {
        let (start, end) = entry_interval(&entry(Some("0900"), 1.5)).unwrap();
        let local_start = entry_start(entry(Some("0900"), 1.5).date, Some("0900")).unwrap();
        assert_eq!(start, local_start.with_timezone(&Utc));
        assert_eq!(end - start, chrono::Duration::minutes(90));
    }

    #[test]
    fn interval_can_end_the_next_day() {
        let (start, end) = entry_interval(&entry(Some("2300"), 2.0)).unwrap();
        assert_eq!(end - start, chrono::Duration::hours(2));
        let local_end = end.with_timezone(&Local);
        assert_eq!(
            local_end.date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 9).unwrap()
        );
    }

    #[test]
    fn interval_rejects_missing_start_instead_of_guessing() {
        assert!(entry_interval(&entry(None, 1.0)).is_err());
        assert!(entry_interval(&entry(Some("now"), 1.0)).is_err());
        assert!(entry_interval(&entry(Some("0900"), 0.0)).is_err());
    }

    #[test]
    fn description_gets_key_prefix_once() {
        assert_eq!(description(&entry(None, 1.0)), "[JP-1] Did things");
        let mut e = entry(None, 1.0);
        e.description = "[JP-1] Did things".into();
        assert_eq!(description(&e), "[JP-1] Did things");
        e.issue_key = None;
        assert_eq!(description(&e), "[JP-1] Did things");
    }

    #[test]
    fn utc_format_is_clockify_style() {
        let t = Utc.with_ymd_and_hms(2026, 12, 8, 3, 30, 0).unwrap();
        assert_eq!(format_utc(t), "2026-12-08T03:30:00Z");
    }

    fn clockify_entry(id: &str, start: &str, end: &str) -> ClockifyEntry {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","description":"x","timeInterval":{{"start":"{start}","end":"{end}","duration":"PT1H"}}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn finds_entry_with_same_start_and_end() {
        let start = Utc.with_ymd_and_hms(2026, 12, 8, 3, 30, 0).unwrap();
        let end = start + chrono::Duration::hours(1);
        let entries = vec![
            clockify_entry("a", "2026-12-08T03:30:00Z", "2026-12-08T04:00:00Z"),
            clockify_entry("b", "2026-12-08T03:30:00Z", "2026-12-08T04:30:00Z"),
        ];
        assert_eq!(matching_entry(&entries, start, end).as_deref(), Some("b"));
        assert!(matching_entry(&entries[..1], start, end).is_none());
    }

    #[test]
    fn running_timer_without_end_never_matches() {
        let e: ClockifyEntry = serde_json::from_str(
            r#"{"id":"a","timeInterval":{"start":"2026-12-08T03:30:00Z","end":null,"duration":null}}"#,
        )
        .unwrap();
        let start = Utc.with_ymd_and_hms(2026, 12, 8, 3, 30, 0).unwrap();
        assert!(matching_entry(&[e], start, start + chrono::Duration::hours(1)).is_none());
    }

    #[test]
    fn created_entry_id_parses() {
        let c: CreatedEntry =
            serde_json::from_str(r#"{"id":"65a1","description":"x","timeInterval":{}}"#).unwrap();
        assert_eq!(c.id, "65a1");
    }

    #[test]
    fn iso_durations_parse_to_seconds() {
        assert_eq!(parse_iso_duration("PT1H30M"), Some(5400));
        assert_eq!(parse_iso_duration("PT45M"), Some(2700));
        assert_eq!(parse_iso_duration("PT2H"), Some(7200));
        assert_eq!(parse_iso_duration("PT1H0M15S"), Some(3615));
        assert_eq!(parse_iso_duration("PT30S"), Some(30));
        assert_eq!(parse_iso_duration("PT"), None);
        assert_eq!(parse_iso_duration("1H"), None);
        assert_eq!(parse_iso_duration("PT1X"), None);
    }

    #[test]
    fn local_day_is_24_hours_outside_dst_changes() {
        let (from, to) = local_day_utc(NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()).unwrap();
        assert_eq!(
            from.with_timezone(&Local).date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()
        );
        assert!(to > from);
    }
}

/// HTTP tests against a local mock server (no real Clockify).
#[cfg(test)]
mod http_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ENTRIES: &str = "/workspaces/ws1/time-entries";

    fn entry(project: Option<&str>) -> TimeEntry {
        TimeEntry {
            task_id: "10001".into(),
            issue_key: Some("JP-1".into()),
            project_name: project.map(String::from),
            hours: 1.5,
            description: "Did things".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
            start_time: Some("0900".into()),
            end_time: Some("1030".into()),
        }
    }

    /// Start and end as klock sends them for `entry()`, in the test machine's time zone.
    fn interval() -> (String, String) {
        let (start, end) = entry_interval(&entry(None)).unwrap();
        (format_utc(start), format_utc(end))
    }

    async fn server_with_workspace() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/workspaces"))
            .and(header("X-Api-Key", "key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "id": "ws1" }])))
            .mount(&server)
            .await;
        server
    }

    fn clock(server: &MockServer) -> ClockifyClock {
        ClockifyClock::with_base_url(server.uri(), "key".into())
    }

    async fn mock_user(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "u1" })))
            .mount(server)
            .await;
    }

    fn time_entry_json(id: &str, start: &str, end: &str, duration: &str) -> serde_json::Value {
        json!({
            "id": id,
            "timeInterval": { "start": start, "end": end, "duration": duration }
        })
    }

    #[tokio::test]
    async fn log_time_posts_utc_interval_and_returns_id() {
        let server = server_with_workspace().await;
        let (start, end) = interval();
        Mock::given(method("POST"))
            .and(path(ENTRIES))
            .and(header("X-Api-Key", "key"))
            .and(body_json(json!({
                "start": start,
                "end": end,
                "description": "[JP-1] Did things"
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "e1" })))
            .expect(1)
            .mount(&server)
            .await;

        let id = clock(&server).log_time(&entry(None)).await.unwrap();
        assert_eq!(id, "e1");
    }

    #[tokio::test]
    async fn log_time_links_project_found_by_name() {
        let server = server_with_workspace().await;
        Mock::given(method("GET"))
            .and(path("/workspaces/ws1/projects"))
            .and(query_param("name", "Project"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": "p-other", "name": "Project Two" },
                { "id": "p1", "name": "project" }
            ])))
            .mount(&server)
            .await;
        let (start, end) = interval();
        Mock::given(method("POST"))
            .and(path(ENTRIES))
            .and(body_json(json!({
                "start": start,
                "end": end,
                "description": "[JP-1] Did things",
                "projectId": "p1"
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "e1" })))
            .expect(1)
            .mount(&server)
            .await;

        clock(&server)
            .log_time(&entry(Some("Project")))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn log_time_fails_without_workspace() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/workspaces"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;

        let err = clock(&server)
            .log_time(&entry(None))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("No Clockify workspaces"), "{err}");
    }

    #[tokio::test]
    async fn log_time_reports_clockify_error() {
        let server = server_with_workspace().await;
        Mock::given(method("POST"))
            .and(path(ENTRIES))
            .respond_with(ResponseTemplate::new(400).set_body_string("bad interval"))
            .mount(&server)
            .await;

        let err = clock(&server)
            .log_time(&entry(None))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("400") && err.contains("bad interval"), "{err}");
    }

    #[tokio::test]
    async fn find_existing_matches_same_start_and_end() {
        let server = server_with_workspace().await;
        mock_user(&server).await;
        let (start, end) = interval();
        Mock::given(method("GET"))
            .and(path("/workspaces/ws1/user/u1/time-entries"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                time_entry_json("other", &start, &start, "PT0S"),
                time_entry_json("e1", &start, &end, "PT1H30M")
            ])))
            .mount(&server)
            .await;

        let found = clock(&server).find_existing(&entry(None)).await.unwrap();
        assert_eq!(found.as_deref(), Some("e1"));
    }

    #[tokio::test]
    async fn find_existing_fails_when_lookup_fails() {
        let server = server_with_workspace().await;
        mock_user(&server).await;
        Mock::given(method("GET"))
            .and(path("/workspaces/ws1/user/u1/time-entries"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        assert!(clock(&server).find_existing(&entry(None)).await.is_err());
    }

    #[tokio::test]
    async fn update_and_delete_use_the_entry_id() {
        let server = server_with_workspace().await;
        Mock::given(method("PUT"))
            .and(path(format!("{ENTRIES}/e1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "e1" })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{ENTRIES}/e1")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let c = clock(&server);
        c.update_time("e1", &entry(None)).await.unwrap();
        c.delete_time("e1", &entry(None)).await.unwrap();
    }

    #[tokio::test]
    async fn logged_time_sums_durations_for_the_local_day() {
        let server = server_with_workspace().await;
        mock_user(&server).await;
        let date = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let (from, to) = local_day_utc(date).unwrap();
        Mock::given(method("GET"))
            .and(path("/workspaces/ws1/user/u1/time-entries"))
            .and(query_param("start", format_utc(from)))
            .and(query_param("end", format_utc(to)))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                time_entry_json("a", "x", "y", "PT1H30M"),
                time_entry_json("b", "x", "y", "PT30M"),
                { "id": "running", "timeInterval": { "start": "x", "duration": null } }
            ])))
            .mount(&server)
            .await;

        let hours = clock(&server).get_logged_time(date).await.unwrap();
        assert_eq!(hours, 2.0);
    }
}
