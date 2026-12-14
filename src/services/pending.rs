use chrono::NaiveDate;

use crate::boards::RemoteTask;
use crate::clocks::{build_clock, TimeEntry};
use crate::config::models::{AppConfig, PendingEntry, PendingStore};
use crate::error::{KlockError, Result};
use crate::utils::time::{format_minutes, hhmm_to_minutes, minutes_to_hhmm, parse_optional_hhmm};

const MINUTES_PER_DAY: u32 = 24 * 60;

#[derive(Debug, Clone, Default)]
pub struct PendingPatch {
    pub hours: Option<f32>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub description: Option<String>,
    /// New ticket, picked from a board search.
    pub task: Option<RemoteTask>,
}

#[derive(Debug, Default)]
pub struct PushReport {
    pub fully: usize,
    pub partial: usize,
    pub errors: Vec<(u32, String)>,
}

pub fn apply_patch(store: &mut PendingStore, idx: u32, patch: PendingPatch) -> Result<()> {
    let entry = store
        .entries
        .iter_mut()
        .find(|e| e.idx == idx)
        .ok_or_else(|| KlockError::NotFound(format!("Pending entry #{idx} not found")))?;

    if !entry.pushed_clock_ids.is_empty() {
        return Err(KlockError::ConfigError(format!(
            "Pending #{idx} has already been partially pushed to {}. Remove it or finish the push instead of editing.",
            entry.pushed_clock_ids.join(", ")
        )));
    }

    // Validate everything before changing the entry, so a bad field leaves it untouched.
    let start = patch
        .start
        .as_deref()
        .map(parse_optional_hhmm)
        .transpose()?;
    let end = patch.end.as_deref().map(parse_optional_hhmm).transpose()?;
    let times = resolve_times(entry, start, end, patch.hours)?;

    entry.start_time = times.start;
    entry.end_time = times.end;
    entry.hours = times.hours;
    if let Some(task) = patch.task {
        // `stop` sets the description to the ticket title. If it is still that, it follows
        // the new ticket; a description the user wrote stays.
        if entry.description == entry.task_title {
            entry.description = task.title.clone();
        }
        entry.task_id = task.id;
        entry.task_key = Some(task.key);
        entry.task_title = task.title;
    }
    if let Some(d) = patch.description {
        entry.description = d;
    }
    Ok(())
}

/// Start, end and hours of an entry after an edit.
#[derive(Debug)]
struct Times {
    start: Option<String>,
    end: Option<String>,
    hours: f32,
}

/// Works out start, end and hours after an edit so the three agree.
///
/// `start`/`end`: `None` = not in the edit, `Some(None)` = cleared, `Some(Some(t))` = set.
/// - Start or end changed, hours not: hours follow the new times.
/// - Hours changed: the end moves (start + hours). If the edit sets the end but not the
///   start, or the entry has no start, the start moves instead (end - hours).
/// - All three set: they must agree, or the edit is rejected.
fn resolve_times(
    entry: &PendingEntry,
    start: Option<Option<String>>,
    end: Option<Option<String>>,
    hours: Option<f32>,
) -> Result<Times> {
    let start_set = matches!(start, Some(Some(_)));
    let end_set = matches!(end, Some(Some(_)));
    let start_in_edit = start.is_some();
    let end_in_edit = end.is_some();
    let mut start = start.unwrap_or_else(|| entry.start_time.clone());
    let mut end = end.unwrap_or_else(|| entry.end_time.clone());

    let Some(hours) = hours else {
        let hours = match (&start, &end) {
            (Some(s), Some(e)) if start_set || end_set => minutes_between(s, e)? as f32 / 60.0,
            _ => entry.hours,
        };
        return Ok(Times { start, end, hours });
    };

    let minutes = hours_to_minutes(hours)?;
    match (&start, &end) {
        (Some(s), Some(e)) if start_set && end_set => {
            let between = minutes_between(s, e)?;
            if between != minutes {
                return Err(KlockError::ConfigError(format!(
                    "Start, end and hours disagree: {s}-{e} is {}, not {}. Give two of them and klock works out the third.",
                    format_minutes(between),
                    format_minutes(minutes)
                )));
            }
        }
        (_, Some(e)) if end_set && !start_in_edit => start = Some(shift(e, -(minutes as i64))?),
        (Some(s), _) if !end_in_edit => end = Some(shift(s, minutes as i64)?),
        (None, Some(e)) if !start_in_edit => start = Some(shift(e, -(minutes as i64))?),
        _ => {}
    }

    Ok(Times {
        start,
        end,
        hours: minutes as f32 / 60.0,
    })
}

/// Whole minutes for an hours value. Rejects anything under 1 minute or 24 hours and over.
fn hours_to_minutes(hours: f32) -> Result<u32> {
    let minutes = (hours * 60.0).round();
    if !minutes.is_finite() || minutes < 1.0 {
        return Err(KlockError::ConfigError(
            "Hours must be at least 1 minute (0.02).".to_string(),
        ));
    }
    if minutes >= MINUTES_PER_DAY as f32 {
        return Err(KlockError::ConfigError(
            "Hours must be less than 24.".to_string(),
        ));
    }
    Ok(minutes as u32)
}

fn minutes_between(start: &str, end: &str) -> Result<u32> {
    let invalid = |t: &str| KlockError::ConfigError(format!("Invalid time '{t}'."));
    let s = hhmm_to_minutes(start).ok_or_else(|| invalid(start))?;
    let e = hhmm_to_minutes(end).ok_or_else(|| invalid(end))?;
    if e <= s {
        return Err(KlockError::ConfigError(format!(
            "End {end} must be after start {start}."
        )));
    }
    Ok(e - s)
}

/// Moves an HHMM time by `minutes`. Errors if the result leaves the same day.
fn shift(time: &str, minutes: i64) -> Result<String> {
    let base = hhmm_to_minutes(time)
        .ok_or_else(|| KlockError::ConfigError(format!("Invalid time '{time}'.")))?;
    let moved = base as i64 + minutes;
    if !(0..MINUTES_PER_DAY as i64).contains(&moved) {
        return Err(KlockError::ConfigError(format!(
            "Moving {time} by {} leaves the day. Entries can't cross midnight.",
            format_minutes(minutes.unsigned_abs() as u32)
        )));
    }
    Ok(minutes_to_hhmm(moved as u32))
}

pub fn remove(store: &mut PendingStore, idx: u32) -> Result<()> {
    let before = store.entries.len();
    store.entries.retain(|e| e.idx != idx);
    if store.entries.len() == before {
        return Err(KlockError::NotFound(format!(
            "Pending entry #{idx} not found"
        )));
    }
    Ok(())
}

/// Pushes pending entries to their clocks. With `date`, only entries on that date; the
/// rest stay in the store unchanged.
pub async fn push_all(
    cfg: &AppConfig,
    store: &mut PendingStore,
    date: Option<NaiveDate>,
) -> PushReport {
    let next_idx = store.next_idx;
    let entries = std::mem::take(&mut store.entries);
    let mut remaining = Vec::new();
    let mut report = PushReport::default();

    for mut entry in entries.into_iter() {
        if date.is_some_and(|d| entry.date != d) {
            remaining.push(entry);
            continue;
        }
        let to_push: Vec<String> = entry
            .clock_ids
            .iter()
            .filter(|cid| !entry.pushed_clock_ids.contains(cid))
            .cloned()
            .collect();

        if to_push.is_empty() {
            report.fully += 1;
            continue;
        }

        for clock_id in &to_push {
            let Some(clock_cfg) = cfg.clocks.iter().find(|c| &c.id == clock_id) else {
                report
                    .errors
                    .push((entry.idx, format!("clock '{clock_id}' missing from config")));
                continue;
            };
            let clock = match build_clock(clock_cfg) {
                Ok(c) => c,
                Err(e) => {
                    report
                        .errors
                        .push((entry.idx, format!("clock '{clock_id}' init failed: {e}")));
                    continue;
                }
            };
            let time_entry = TimeEntry {
                task_id: entry.task_id.clone(),
                issue_key: entry.task_key.clone(),
                project_name: Some(entry.platform_project_name.clone()),
                hours: entry.hours,
                description: entry.description.clone(),
                date: entry.date,
                start_time: entry.start_time.clone(),
                end_time: entry.end_time.clone(),
            };
            match clock.log_time(&time_entry).await {
                Ok(()) => entry.pushed_clock_ids.push(clock_id.clone()),
                Err(e) => report
                    .errors
                    .push((entry.idx, format!("'{clock_id}' failed: {e}"))),
            }
        }

        if entry.pushed_clock_ids.len() == entry.clock_ids.len() {
            report.fully += 1;
        } else {
            report.partial += 1;
            remaining.push(entry);
        }
    }

    store.next_idx = next_idx;
    store.entries = remaining;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_entry() -> PendingStore {
        PendingStore {
            next_idx: 2,
            entries: vec![PendingEntry {
                idx: 1,
                clock_ids: vec!["jira".into()],
                pushed_clock_ids: Vec::new(),
                clock_id: None,
                project_code: "JP".into(),
                platform_project_name: "Project".into(),
                task_id: "10001".into(),
                task_key: Some("JP-1".into()),
                task_title: "Task".into(),
                description: "Task".into(),
                date: NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
                start_time: Some("0900".into()),
                end_time: Some("1000".into()),
                hours: 1.0,
            }],
        }
    }

    fn patch(start: Option<&str>, end: Option<&str>) -> PendingPatch {
        PendingPatch {
            start: start.map(String::from),
            end: end.map(String::from),
            ..Default::default()
        }
    }

    fn patch_hours(start: Option<&str>, end: Option<&str>, hours: f32) -> PendingPatch {
        PendingPatch {
            hours: Some(hours),
            ..patch(start, end)
        }
    }

    /// Applies the patch to the 0900-1000 (1h) entry and returns (start, end, hours).
    fn edit(p: PendingPatch) -> Result<(Option<String>, Option<String>, f32)> {
        let mut store = store_with_entry();
        apply_patch(&mut store, 1, p)?;
        let e = &store.entries[0];
        Ok((e.start_time.clone(), e.end_time.clone(), e.hours))
    }

    fn assert_times(
        got: (Option<String>, Option<String>, f32),
        start: &str,
        end: &str,
        hours: f32,
    ) {
        assert_eq!(got.0.as_deref(), Some(start));
        assert_eq!(got.1.as_deref(), Some(end));
        assert!((got.2 - hours).abs() < 1e-4, "hours {} != {hours}", got.2);
    }

    #[test]
    fn patch_expands_now() {
        let mut store = store_with_entry();
        // Clear the start so the result doesn't depend on the time of day.
        apply_patch(&mut store, 1, patch(Some(""), Some("now"))).unwrap();
        let end = store.entries[0].end_time.clone().unwrap();
        assert_eq!(end.len(), 4);
        assert!(end.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn patch_empty_clears() {
        let mut store = store_with_entry();
        apply_patch(&mut store, 1, patch(Some(""), None)).unwrap();
        assert_eq!(store.entries[0].start_time, None);
        assert_eq!(store.entries[0].hours, 1.0);
    }

    #[test]
    fn patch_invalid_leaves_entry_untouched() {
        let mut store = store_with_entry();
        let mut p = patch(Some("0930"), Some("2500"));
        p.hours = Some(5.0);
        assert!(apply_patch(&mut store, 1, p).is_err());
        let e = &store.entries[0];
        assert_eq!(e.start_time.as_deref(), Some("0900"));
        assert_eq!(e.end_time.as_deref(), Some("1000"));
        assert_eq!(e.hours, 1.0);
    }

    #[test]
    fn start_edit_recalculates_hours() {
        assert_times(
            edit(patch(Some("0830"), None)).unwrap(),
            "0830",
            "1000",
            1.5,
        );
    }

    #[test]
    fn end_edit_recalculates_hours() {
        assert_times(
            edit(patch(None, Some("1045"))).unwrap(),
            "0900",
            "1045",
            1.75,
        );
    }

    #[test]
    fn start_and_end_edit_recalculates_hours() {
        assert_times(
            edit(patch(Some("1300"), Some("1420"))).unwrap(),
            "1300",
            "1420",
            80.0 / 60.0,
        );
    }

    #[test]
    fn hours_edit_moves_end() {
        assert_times(
            edit(patch_hours(None, None, 2.5)).unwrap(),
            "0900",
            "1130",
            2.5,
        );
    }

    #[test]
    fn hours_and_start_edit_moves_end() {
        assert_times(
            edit(patch_hours(Some("1000"), None, 2.0)).unwrap(),
            "1000",
            "1200",
            2.0,
        );
    }

    #[test]
    fn hours_and_end_edit_moves_start() {
        assert_times(
            edit(patch_hours(None, Some("1200"), 2.0)).unwrap(),
            "1000",
            "1200",
            2.0,
        );
    }

    #[test]
    fn hours_without_start_moves_start_back_from_end() {
        let mut store = store_with_entry();
        store.entries[0].start_time = None;
        apply_patch(&mut store, 1, patch_hours(None, None, 2.0)).unwrap();
        let e = &store.entries[0];
        assert_eq!(e.start_time.as_deref(), Some("0800"));
        assert_eq!(e.end_time.as_deref(), Some("1000"));
    }

    #[test]
    fn hours_round_to_whole_minutes() {
        // 1.33 h = 79.8 min -> 80 min, and the stored hours match the times.
        assert_times(
            edit(patch_hours(None, None, 1.33)).unwrap(),
            "0900",
            "1020",
            80.0 / 60.0,
        );
    }

    #[test]
    fn all_three_agreeing_is_accepted() {
        assert_times(
            edit(patch_hours(Some("0900"), Some("1130"), 2.5)).unwrap(),
            "0900",
            "1130",
            2.5,
        );
    }

    #[test]
    fn all_three_disagreeing_is_rejected() {
        assert!(edit(patch_hours(Some("0900"), Some("1100"), 3.0)).is_err());
    }

    #[test]
    fn end_before_start_is_rejected() {
        assert!(edit(patch(None, Some("0800"))).is_err());
        assert!(edit(patch(Some("1000"), None)).is_err());
    }

    #[test]
    fn hours_past_midnight_is_rejected() {
        assert!(edit(patch_hours(Some("2300"), None, 2.0)).is_err());
        assert!(edit(patch_hours(None, Some("0100"), 2.0)).is_err());
    }

    #[test]
    fn bad_hours_are_rejected() {
        assert!(edit(patch_hours(None, None, 0.0)).is_err());
        assert!(edit(patch_hours(None, None, -1.0)).is_err());
        assert!(edit(patch_hours(None, None, 0.005)).is_err());
        assert!(edit(patch_hours(None, None, 24.0)).is_err());
        assert!(edit(patch_hours(None, None, f32::NAN)).is_err());
    }

    #[test]
    fn rejected_edit_leaves_entry_untouched() {
        let mut store = store_with_entry();
        let mut p = patch_hours(Some("0900"), Some("1100"), 3.0);
        p.description = Some("changed".into());
        assert!(apply_patch(&mut store, 1, p).is_err());
        let e = &store.entries[0];
        assert_eq!(e.start_time.as_deref(), Some("0900"));
        assert_eq!(e.end_time.as_deref(), Some("1000"));
        assert_eq!(e.hours, 1.0);
        assert_eq!(e.description, "Task");
    }

    fn new_task() -> RemoteTask {
        RemoteTask {
            id: "10002".into(),
            key: "JP-2".into(),
            title: "Other task".into(),
            status: "In Progress".into(),
            assignee: None,
        }
    }

    fn task_patch() -> PendingPatch {
        PendingPatch {
            task: Some(new_task()),
            ..Default::default()
        }
    }

    #[test]
    fn task_edit_changes_ticket_and_keeps_times() {
        let mut store = store_with_entry();
        apply_patch(&mut store, 1, task_patch()).unwrap();
        let e = &store.entries[0];
        assert_eq!(e.task_id, "10002");
        assert_eq!(e.task_key.as_deref(), Some("JP-2"));
        assert_eq!(e.task_title, "Other task");
        assert_eq!(e.start_time.as_deref(), Some("0900"));
        assert_eq!(e.end_time.as_deref(), Some("1000"));
        assert_eq!(e.hours, 1.0);
    }

    #[test]
    fn task_edit_updates_description_left_as_old_title() {
        let mut store = store_with_entry();
        apply_patch(&mut store, 1, task_patch()).unwrap();
        assert_eq!(store.entries[0].description, "Other task");
    }

    #[test]
    fn task_edit_keeps_custom_description() {
        let mut store = store_with_entry();
        store.entries[0].description = "Code review".into();
        apply_patch(&mut store, 1, task_patch()).unwrap();
        assert_eq!(store.entries[0].description, "Code review");
    }

    #[test]
    fn task_edit_with_description_uses_given_description() {
        let mut store = store_with_entry();
        let p = PendingPatch {
            description: Some("Pairing".into()),
            ..task_patch()
        };
        apply_patch(&mut store, 1, p).unwrap();
        assert_eq!(store.entries[0].description, "Pairing");
        assert_eq!(store.entries[0].task_key.as_deref(), Some("JP-2"));
    }

    #[test]
    fn task_edit_rejected_after_partial_push() {
        let mut store = store_with_entry();
        store.entries[0].pushed_clock_ids = vec!["jira".into()];
        assert!(apply_patch(&mut store, 1, task_patch()).is_err());
        assert_eq!(store.entries[0].task_key.as_deref(), Some("JP-1"));
    }

    #[test]
    fn rejected_task_edit_leaves_ticket_untouched() {
        let mut store = store_with_entry();
        let p = PendingPatch {
            end: Some("0800".into()),
            ..task_patch()
        };
        assert!(apply_patch(&mut store, 1, p).is_err());
        let e = &store.entries[0];
        assert_eq!(e.task_key.as_deref(), Some("JP-1"));
        assert_eq!(e.description, "Task");
    }

    #[test]
    fn description_only_edit_keeps_times() {
        let mut store = store_with_entry();
        let p = PendingPatch {
            description: Some("new".into()),
            ..Default::default()
        };
        apply_patch(&mut store, 1, p).unwrap();
        let e = &store.entries[0];
        assert_eq!(e.description, "new");
        assert_eq!(e.hours, 1.0);
        assert_eq!(e.end_time.as_deref(), Some("1000"));
    }

    fn on(idx: u32, day: u32, pushed: &[&str]) -> PendingEntry {
        PendingEntry {
            idx,
            date: NaiveDate::from_ymd_opt(2026, 12, day).unwrap(),
            pushed_clock_ids: pushed.iter().map(|c| c.to_string()).collect(),
            ..store_with_entry().entries.remove(0)
        }
    }

    // No network: entries are either already pushed to every clock or point at a clock
    // missing from the config, so push_all never builds a real clock.
    #[tokio::test]
    async fn push_with_date_leaves_other_dates_alone() {
        let mut store = PendingStore {
            next_idx: 4,
            entries: vec![on(1, 8, &[]), on(2, 9, &["jira"]), on(3, 8, &["jira"])],
        };
        let report = push_all(
            &AppConfig::default(),
            &mut store,
            Some(NaiveDate::from_ymd_opt(2026, 12, 9).unwrap()),
        )
        .await;
        assert_eq!(report.fully, 1);
        assert_eq!(report.partial, 0);
        assert!(report.errors.is_empty());
        let left: Vec<u32> = store.entries.iter().map(|e| e.idx).collect();
        assert_eq!(left, vec![1, 3]);
        assert!(store.entries[0].pushed_clock_ids.is_empty());
        assert_eq!(store.next_idx, 4);
    }

    #[tokio::test]
    async fn push_with_date_reports_errors_only_for_that_date() {
        let mut store = PendingStore {
            next_idx: 3,
            entries: vec![on(1, 8, &[]), on(2, 9, &[])],
        };
        let report = push_all(
            &AppConfig::default(),
            &mut store,
            Some(NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()),
        )
        .await;
        assert_eq!(report.fully, 0);
        assert_eq!(report.partial, 1);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].0, 1);
        let left: Vec<u32> = store.entries.iter().map(|e| e.idx).collect();
        assert_eq!(left, vec![1, 2]);
    }

    #[tokio::test]
    async fn push_without_date_takes_every_date() {
        let mut store = PendingStore {
            next_idx: 3,
            entries: vec![on(1, 8, &["jira"]), on(2, 9, &["jira"])],
        };
        let report = push_all(&AppConfig::default(), &mut store, None).await;
        assert_eq!(report.fully, 2);
        assert!(store.entries.is_empty());
    }
}
