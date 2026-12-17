use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Client;
use serde::Deserialize;

use super::{Board, RemoteProject, RemoteTask};
use crate::error::{KlockError, Result};

pub struct JiraBoard {
    base_url: String,
    auth_header: String,
    client: Client,
}

impl JiraBoard {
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

#[derive(Deserialize)]
struct JiraProjectPage {
    values: Vec<JiraProject>,
}

#[derive(Deserialize)]
struct JiraProject {
    id: String,
    name: String,
    key: String,
}

#[derive(Deserialize)]
struct JiraSearchResult {
    issues: Vec<JiraIssue>,
}

#[derive(Deserialize)]
struct JiraIssue {
    id: String,
    key: String,
    fields: JiraIssueFields,
}

#[derive(Deserialize)]
struct JiraIssueFields {
    summary: String,
    status: JiraStatus,
}

#[derive(Deserialize)]
struct JiraStatus {
    name: String,
}

#[async_trait]
impl Board for JiraBoard {
    async fn search_projects(&self, query: &str) -> Result<Vec<RemoteProject>> {
        let url = format!(
            "{}/rest/api/3/project/search?query={}",
            self.base_url, query
        );
        let resp = self
            .client
            .get(&url)
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira returned {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }

        let page: JiraProjectPage = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        Ok(page
            .values
            .into_iter()
            .map(|p| RemoteProject {
                id: p.id,
                name: p.name,
                key: p.key,
            })
            .collect())
    }

    async fn search_tasks(&self, project_id: &str, query: &str) -> Result<Vec<RemoteTask>> {
        let jql = task_search_jql(project_id, query);
        self.run_jql(&jql, 100).await
    }
}

impl JiraBoard {
    async fn run_jql(&self, jql: &str, max_results: u32) -> Result<Vec<RemoteTask>> {
        let url = format!("{}/rest/api/3/search/jql", self.base_url);
        let max_str = max_results.to_string();
        let resp = self
            .client
            .get(&url)
            .query(&[
                ("jql", jql),
                ("fields", "summary,status"),
                ("maxResults", max_str.as_str()),
            ])
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(KlockError::PlatformError(format!(
                "Jira returned {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }

        let result: JiraSearchResult = resp
            .json()
            .await
            .map_err(|e| KlockError::NetworkError(e.to_string()))?;

        Ok(result
            .issues
            .into_iter()
            .map(|i| RemoteTask {
                id: i.id,
                key: i.key,
                title: i.fields.summary,
                status: i.fields.status.name,
            })
            .collect())
    }
}

/// JQL for the task picker (`start`, `pending edit --task`): issues in the
/// project that are assigned to me and not done. A blank query lists all of them.
fn task_search_jql(project_id: &str, query: &str) -> String {
    let mut jql =
        format!("project = {project_id} AND assignee = currentUser() AND statusCategory != Done");
    let words = search_words(query);
    if !words.is_empty() {
        jql.push_str(&format!(" AND text ~ \"{words}\""));
    }
    jql
}

/// Turns the picker query into plain words for `text ~`.
///
/// Jira parses that string as a Lucene query, so `+ - & | ! ( ) { } [ ] ^ ~ * ? : /`,
/// quotes and backslashes can make it fail or change what it matches. Only letters,
/// digits, `.`, `_` and `'` are kept; everything else becomes a space. Jira's
/// tokenizer splits words on those characters anyway. The words are lowercased so
/// `AND`, `OR` and `NOT` are not read as operators (text search ignores case).
/// No `"` or `\` survives, so the result is safe inside a double-quoted JQL string.
fn search_words(query: &str) -> String {
    let kept: String = query
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '\'') {
                c
            } else {
                ' '
            }
        })
        .collect();
    kept.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jql_finds_my_open_issues_matching_the_query() {
        assert_eq!(
            task_search_jql("10001", "login bug"),
            "project = 10001 AND assignee = currentUser() AND statusCategory != Done \
             AND text ~ \"login bug\""
        );
    }

    #[test]
    fn blank_query_lists_all_my_open_issues() {
        let expected = "project = 10001 AND assignee = currentUser() AND statusCategory != Done";
        assert_eq!(task_search_jql("10001", ""), expected);
        assert_eq!(task_search_jql("10001", "   "), expected);
    }

    #[test]
    fn query_is_trimmed() {
        assert!(task_search_jql("10001", "  login ").ends_with("AND text ~ \"login\""));
    }

    #[test]
    fn plain_words_are_kept() {
        assert_eq!(search_words("login bug"), "login bug");
        assert_eq!(search_words("v1.2.3 user_id don't"), "v1.2.3 user_id don't");
        assert_eq!(search_words("Größe änderung"), "größe änderung");
    }

    #[test]
    fn lucene_special_characters_become_spaces() {
        assert_eq!(
            search_words("fix (login) [api]: crash! {x}"),
            "fix login api crash x"
        );
        assert_eq!(
            search_words("-urgent +auth a&&b c||d"),
            "urgent auth a b c d"
        );
        assert_eq!(
            search_words("log* te?t ~fuzzy^2 a/b"),
            "log te t fuzzy 2 a b"
        );
    }

    #[test]
    fn quotes_and_backslashes_are_removed() {
        assert_eq!(search_words(r#"say "hi"#), "say hi");
        assert_eq!(search_words(r"C:\temp"), "c temp");
        assert_eq!(search_words(r#"\""#), "");
    }

    #[test]
    fn operator_words_are_lowercased() {
        assert_eq!(search_words("fix AND"), "fix and");
        assert_eq!(search_words("NOT login OR signup"), "not login or signup");
    }

    #[test]
    fn query_of_only_special_characters_lists_all_my_open_issues() {
        let expected = "project = 10001 AND assignee = currentUser() AND statusCategory != Done";
        assert_eq!(task_search_jql("10001", "!!! () *"), expected);
    }

    #[test]
    fn quote_in_query_cannot_end_the_string_early() {
        assert!(task_search_jql("10001", r#"x" OR project = OTHER"#)
            .ends_with(r#"AND text ~ "x or project other""#));
    }
}
