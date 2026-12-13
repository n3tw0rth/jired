use chrono::NaiveDate;

use crate::clocks::build_clock;
use crate::config::models::AppConfig;

/// Time logged on one clock for a date. One row per clock, not per project: a clock
/// reports the user's whole day on it, whichever projects that time belongs to.
#[derive(Debug, Clone)]
pub struct SummaryRow {
    pub clock_id: String,
    /// Codes of the projects linked to this clock.
    pub project_codes: Vec<String>,
    pub hours: Result<f32, String>,
}

pub async fn fetch_summary(cfg: &AppConfig, date: NaiveDate) -> Vec<SummaryRow> {
    let mut rows = Vec::new();
    for (clock_id, project_codes) in clocks_in_use(cfg) {
        let hours = match cfg.clocks.iter().find(|c| c.id == clock_id) {
            None => Err(format!("clock '{clock_id}' missing from config")),
            Some(clock_cfg) => match build_clock(clock_cfg) {
                Err(e) => Err(format!("init failed: {e}")),
                Ok(clock) => clock.get_logged_time(date).await.map_err(|e| e.to_string()),
            },
        };
        rows.push(SummaryRow {
            clock_id,
            project_codes,
            hours,
        });
    }
    rows
}

/// Each clock linked to a project, once, in config order, with the projects that use it.
fn clocks_in_use(cfg: &AppConfig) -> Vec<(String, Vec<String>)> {
    let mut clocks: Vec<(String, Vec<String>)> = Vec::new();
    for project in &cfg.projects {
        for clock_id in &project.clock_ids {
            match clocks.iter_mut().find(|(id, _)| id == clock_id) {
                Some((_, codes)) => codes.push(project.code.clone()),
                None => clocks.push((clock_id.clone(), vec![project.code.clone()])),
            }
        }
    }
    clocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::ProjectConfig;

    fn project(code: &str, clock_ids: &[&str]) -> ProjectConfig {
        ProjectConfig {
            code: code.into(),
            board_ids: vec!["board".into()],
            clock_ids: clock_ids.iter().map(|c| c.to_string()).collect(),
            platform_project_id: "10000".into(),
            platform_project_name: code.into(),
        }
    }

    #[test]
    fn each_clock_listed_once_with_its_projects() {
        let cfg = AppConfig {
            projects: vec![
                project("JP", &["jira"]),
                project("AB", &["jira", "clockify"]),
                project("CD", &[]),
            ],
            ..Default::default()
        };
        assert_eq!(
            clocks_in_use(&cfg),
            vec![
                ("jira".to_string(), vec!["JP".to_string(), "AB".to_string()]),
                ("clockify".to_string(), vec!["AB".to_string()]),
            ]
        );
    }
}
