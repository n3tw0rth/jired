use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;

use super::{Board, RemoteProject, RemoteTask};
use crate::error::{KlockError, Result};

pub struct ClickUpBoard {
    api_token: String,
    team_id: String,
    client: Client,
}

impl ClickUpBoard {
    pub fn new(api_token: String, team_id: String) -> Self {
        Self {
            api_token,
            team_id,
            client: Client::new(),
        }
    }
}

#[derive(Deserialize)]
struct SpacesResponse {
    spaces: Vec<ClickUpSpace>,
}

#[derive(Deserialize)]
struct ClickUpSpace {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct TasksResponse {
    tasks: Vec<ClickUpTask>,
}

#[derive(Deserialize)]
struct ClickUpTask {
    id: String,
    name: String,
    status: ClickUpStatus,
    assignees: Vec<ClickUpAssignee>,
}

#[derive(Deserialize)]
struct ClickUpStatus {
    status: String,
    /// "open", "custom", "done" or "closed".
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct ClickUpAssignee {
    id: u64,
    username: String,
}

#[derive(Deserialize)]
struct UserResponse {
    user: ClickUpUser,
}

#[derive(Deserialize)]
struct ClickUpUser {
    id: u64,
}

impl ClickUpBoard {
    async fn current_user_id(&self) -> Result<u64> {
        let resp = self
            .client
            .get("https://api.clickup.com/api/v2/user")
            .header("Authorization", &self.api_token)
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "ClickUp returned {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }

        let result: UserResponse = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;
        Ok(result.user.id)
    }
}

/// A task belongs in the picker if it is assigned to me and its status is not done or closed.
fn is_my_open_task(task: &ClickUpTask, my_id: u64) -> bool {
    let done = matches!(task.status.kind.as_deref(), Some("done") | Some("closed"));
    !done && task.assignees.iter().any(|a| a.id == my_id)
}

#[async_trait]
impl Board for ClickUpBoard {
    async fn search_projects(&self, query: &str) -> Result<Vec<RemoteProject>> {
        let url = format!("https://api.clickup.com/api/v2/team/{}/space", self.team_id);
        let resp = self
            .client
            .get(&url)
            .header("Authorization", &self.api_token)
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "ClickUp returned {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }

        let result: SpacesResponse = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        let q = query.to_lowercase();
        Ok(result
            .spaces
            .into_iter()
            .filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q))
            .map(|s| RemoteProject {
                id: s.id.clone(),
                key: s.id,
                name: s.name,
            })
            .collect())
    }

    async fn search_tasks(&self, _project_id: &str, query: &str) -> Result<Vec<RemoteTask>> {
        let my_id = self.current_user_id().await?;
        let url = format!("https://api.clickup.com/api/v2/team/{}/task", self.team_id);
        let my_id_str = my_id.to_string();
        let resp = self
            .client
            .get(&url)
            .query(&[
                ("query", query.trim()),
                ("assignees[]", my_id_str.as_str()),
                ("include_closed", "false"),
            ])
            .header("Authorization", &self.api_token)
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "ClickUp returned {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }

        let result: TasksResponse = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        Ok(result
            .tasks
            .into_iter()
            .filter(|t| is_my_open_task(t, my_id))
            .map(|t| RemoteTask {
                id: t.id.clone(),
                key: t.id,
                title: t.name,
                status: t.status.status,
                assignee: t.assignees.into_iter().next().map(|a| a.username),
            })
            .collect())
    }

    fn platform_name(&self) -> &str {
        "ClickUp"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(json: &str) -> ClickUpTask {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn keeps_my_task_in_an_open_or_custom_status() {
        let open = task(
            r#"{"id":"a","name":"A","status":{"status":"to do","type":"open"},
                "assignees":[{"id":7,"username":"me"}]}"#,
        );
        let custom = task(
            r#"{"id":"b","name":"B","status":{"status":"in review","type":"custom"},
                "assignees":[{"id":3,"username":"x"},{"id":7,"username":"me"}]}"#,
        );
        assert!(is_my_open_task(&open, 7));
        assert!(is_my_open_task(&custom, 7));
    }

    #[test]
    fn drops_done_and_closed_tasks() {
        let done = task(
            r#"{"id":"a","name":"A","status":{"status":"complete","type":"done"},
                "assignees":[{"id":7,"username":"me"}]}"#,
        );
        let closed = task(
            r#"{"id":"b","name":"B","status":{"status":"closed","type":"closed"},
                "assignees":[{"id":7,"username":"me"}]}"#,
        );
        assert!(!is_my_open_task(&done, 7));
        assert!(!is_my_open_task(&closed, 7));
    }

    #[test]
    fn drops_tasks_not_assigned_to_me() {
        let other = task(
            r#"{"id":"a","name":"A","status":{"status":"to do","type":"open"},
                "assignees":[{"id":3,"username":"x"}]}"#,
        );
        let unassigned = task(
            r#"{"id":"b","name":"B","status":{"status":"to do","type":"open"},"assignees":[]}"#,
        );
        assert!(!is_my_open_task(&other, 7));
        assert!(!is_my_open_task(&unassigned, 7));
    }

    #[test]
    fn status_without_a_type_counts_as_open() {
        let t = task(
            r#"{"id":"a","name":"A","status":{"status":"to do"},
                "assignees":[{"id":7,"username":"me"}]}"#,
        );
        assert!(is_my_open_task(&t, 7));
    }
}
