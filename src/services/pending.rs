use chrono::NaiveDate;

use crate::boards::RemoteTask;
use crate::clocks::{build_clock, Clock, TimeEntry};
use crate::config::models::{AppConfig, HistoryStore, PendingStore};
use crate::error::{KlockError, Result};
use crate::utils::time::{
    format_minutes, hhmm_to_minutes, minutes_to_hhmm, parse_optional_hhmm, span_minutes,
    MINUTES_PER_DAY,
};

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
    /// (pending idx, clock id): a matching worklog was already on the clock, so
    /// nothing was posted (a retry after a lost response, for example).
    pub already_there: Vec<(u32, String)>,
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
    let current = Times {
        start: entry.start_time.clone(),
        end: entry.end_time.clone(),
        hours: entry.hours,
    };
    let times = resolve_edit(
        &current,
        patch.start.as_deref(),
        patch.end.as_deref(),
        patch.hours,
    )?;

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

/// Start, end and hours of an entry.
#[derive(Debug, Clone)]
pub struct Times {
    pub start: Option<String>,
    pub end: Option<String>,
    pub hours: f32,
}

/// Parses the raw `--start`/`--end` edit values ("" clears, "now" expands) and works out
/// the new times. Used by `pending edit` and `history edit`.
pub fn resolve_edit(
    current: &Times,
    start: Option<&str>,
    end: Option<&str>,
    hours: Option<f32>,
) -> Result<Times> {
    let start = start.map(parse_optional_hhmm).transpose()?;
    let end = end.map(parse_optional_hhmm).transpose()?;
    resolve_times(current, start, end, hours)
}

/// Works out start, end and hours after an edit so the three agree.
///
/// `start`/`end`: `None` = not in the edit, `Some(None)` = cleared, `Some(Some(t))` = set.
/// - Start or end changed, hours not: hours follow the new times.
/// - Hours changed: the end moves (start + hours). If the edit sets the end but not the
///   start, or the entry has no start, the start moves instead (end - hours).
/// - All three set: they must agree, or the edit is rejected.
///
/// An end before the start means the next day (up to `MAX_OVERNIGHT_MINUTES`).
fn resolve_times(
    current: &Times,
    start: Option<Option<String>>,
    end: Option<Option<String>>,
    hours: Option<f32>,
) -> Result<Times> {
    let start_set = matches!(start, Some(Some(_)));
    let end_set = matches!(end, Some(Some(_)));
    let start_in_edit = start.is_some();
    let end_in_edit = end.is_some();
    let mut start = start.unwrap_or_else(|| current.start.clone());
    let mut end = end.unwrap_or_else(|| current.end.clone());

    let Some(hours) = hours else {
        let hours = match (&start, &end) {
            (Some(s), Some(e)) if start_set || end_set => minutes_between(s, e)? as f32 / 60.0,
            _ => current.hours,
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
    // A move that wraps past midnight must still be a valid overnight entry.
    if let (Some(s), Some(e)) = (&start, &end) {
        minutes_between(s, e)?;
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
    span_minutes(start, end).map_err(KlockError::ConfigError)
}

/// Moves an HHMM time by `minutes`, wrapping past midnight. The caller checks that the
/// resulting start/end is a valid span.
fn shift(time: &str, minutes: i64) -> Result<String> {
    let base = hhmm_to_minutes(time)
        .ok_or_else(|| KlockError::ConfigError(format!("Invalid time '{time}'.")))?;
    let moved = (base as i64 + minutes).rem_euclid(MINUTES_PER_DAY as i64);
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

/// Pushes pending entries to their clocks and records each worklog in `history`.
/// With `date`, only entries on that date; the rest stay in the store unchanged.
pub async fn push_all(
    cfg: &AppConfig,
    store: &mut PendingStore,
    history: &mut HistoryStore,
    date: Option<NaiveDate>,
) -> PushReport {
    push_with(store, history, date, |clock_id| {
        let clock_cfg = cfg
            .clocks
            .iter()
            .find(|c| c.id == clock_id)
            .ok_or_else(|| format!("clock '{clock_id}' missing from config"))?;
        build_clock(clock_cfg).map_err(|e| format!("clock '{clock_id}' init failed: {e}"))
    })
    .await
}

/// `push_all` with the clocks supplied by `make_clock`, so tests can use a fake clock.
async fn push_with<F>(
    store: &mut PendingStore,
    history: &mut HistoryStore,
    date: Option<NaiveDate>,
    make_clock: F,
) -> PushReport
where
    F: Fn(&str) -> std::result::Result<Box<dyn Clock>, String>,
{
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

        let time_entry = TimeEntry::from(&entry);
        for clock_id in &to_push {
            let clock = match make_clock(clock_id) {
                Ok(c) => c,
                Err(e) => {
                    report.errors.push((entry.idx, e));
                    continue;
                }
            };
            match push_one(clock.as_ref(), &time_entry).await {
                Ok((remote_id, existed)) => {
                    entry.pushed_clock_ids.push(clock_id.clone());
                    history.record(&entry, clock_id, remote_id);
                    if existed {
                        report.already_there.push((entry.idx, clock_id.clone()));
                    }
                }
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

/// Posts one entry to one clock, unless a matching worklog is already there.
/// Returns the worklog's ID and whether it already existed. If the check itself
/// fails, nothing is posted: a retry is safer than a duplicate.
async fn push_one(clock: &dyn Clock, entry: &TimeEntry) -> Result<(String, bool)> {
    if let Some(id) = clock.find_existing(entry).await? {
        return Ok((id, true));
    }
    Ok((clock.log_time(entry).await?, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::PendingEntry;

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
    fn hours_past_midnight_make_an_overnight_entry() {
        assert_times(
            edit(patch_hours(Some("2300"), None, 2.0)).unwrap(),
            "2300",
            "0100",
            2.0,
        );
        assert_times(
            edit(patch_hours(None, Some("0100"), 2.0)).unwrap(),
            "2300",
            "0100",
            2.0,
        );
    }

    #[test]
    fn end_after_midnight_recalculates_hours() {
        let mut store = store_with_entry();
        apply_patch(&mut store, 1, patch(Some("2230"), Some("0015"))).unwrap();
        assert!((store.entries[0].hours - 1.75).abs() < 1e-4);
    }

    #[test]
    fn overnight_longer_than_the_cap_is_rejected() {
        // 09:00 + 20h ends at 05:00 the next day: over the 12h overnight cap.
        assert!(edit(patch_hours(None, None, 20.0)).is_err());
        // Start moved to 11:00 with the end at 10:00 would be 23h overnight.
        assert!(edit(patch(Some("1100"), None)).is_err());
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
            &mut HistoryStore::default(),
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
            &mut HistoryStore::default(),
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
        let report = push_all(
            &AppConfig::default(),
            &mut store,
            &mut HistoryStore::default(),
            None,
        )
        .await;
        assert_eq!(report.fully, 2);
        assert!(store.entries.is_empty());
    }

    /// What a fake clock does, and what it saw. Shared by every clock `make_clock` builds.
    #[derive(Default)]
    struct FakeState {
        /// clock id -> ID `find_existing` returns.
        existing: std::collections::HashMap<String, String>,
        /// Clocks whose `find_existing` fails.
        find_fails: Vec<String>,
        /// Clocks whose `log_time` fails.
        log_fails: Vec<String>,
        /// (clock id, task id) for each post.
        posted: Vec<(String, String)>,
    }

    struct FakeClock {
        id: String,
        state: std::sync::Arc<std::sync::Mutex<FakeState>>,
    }

    #[async_trait::async_trait]
    impl Clock for FakeClock {
        async fn log_time(&self, entry: &TimeEntry) -> Result<String> {
            let mut st = self.state.lock().unwrap();
            if st.log_fails.contains(&self.id) {
                return Err(KlockError::PlatformError("post failed".into()));
            }
            st.posted.push((self.id.clone(), entry.task_id.clone()));
            Ok(format!("{}-new-{}", self.id, st.posted.len()))
        }
        async fn find_existing(&self, _entry: &TimeEntry) -> Result<Option<String>> {
            let st = self.state.lock().unwrap();
            if st.find_fails.contains(&self.id) {
                return Err(KlockError::NetworkError("lookup failed".into()));
            }
            Ok(st.existing.get(&self.id).cloned())
        }
        async fn update_time(&self, _: &str, _: &TimeEntry) -> Result<()> {
            unreachable!("push never updates")
        }
        async fn delete_time(&self, _: &str, _: &TimeEntry) -> Result<()> {
            unreachable!("push never deletes")
        }
        async fn get_logged_time(&self, _: NaiveDate) -> Result<f32> {
            unreachable!("push never reads totals")
        }
    }

    type Shared = std::sync::Arc<std::sync::Mutex<FakeState>>;

    async fn fake_push(
        store: &mut PendingStore,
        history: &mut HistoryStore,
        state: &Shared,
    ) -> PushReport {
        push_with(store, history, None, |id| {
            if id == "missing" {
                return Err(format!("clock '{id}' missing from config"));
            }
            Ok(Box::new(FakeClock {
                id: id.to_string(),
                state: state.clone(),
            }) as Box<dyn Clock>)
        })
        .await
    }

    fn two_clock_store() -> PendingStore {
        let mut store = store_with_entry();
        store.entries[0].clock_ids = vec!["jira".into(), "clockify".into()];
        store
    }

    #[tokio::test]
    async fn push_posts_and_records_each_worklog() {
        let state = Shared::default();
        let mut store = two_clock_store();
        let mut history = HistoryStore::default();
        let report = fake_push(&mut store, &mut history, &state).await;

        assert_eq!((report.fully, report.partial), (1, 0));
        assert!(report.errors.is_empty() && report.already_there.is_empty());
        assert!(store.entries.is_empty());
        assert_eq!(state.lock().unwrap().posted.len(), 2);

        let recs: Vec<(&str, &str)> = history
            .records
            .iter()
            .map(|r| (r.clock_id.as_str(), r.remote_id.as_str()))
            .collect();
        assert_eq!(
            recs,
            vec![("jira", "jira-new-1"), ("clockify", "clockify-new-2")]
        );
        assert_eq!(history.records[0].pending_idx, 1);
        assert_eq!(history.records[0].task_key.as_deref(), Some("JP-1"));
        assert_eq!(history.records[0].start_time.as_deref(), Some("0900"));
    }

    #[tokio::test]
    async fn push_skips_a_worklog_that_is_already_there() {
        let state = Shared::default();
        state
            .lock()
            .unwrap()
            .existing
            .insert("jira".into(), "10500".into());
        let mut store = two_clock_store();
        let mut history = HistoryStore::default();
        let report = fake_push(&mut store, &mut history, &state).await;

        assert_eq!(report.fully, 1);
        assert_eq!(report.already_there, vec![(1, "jira".to_string())]);
        // Only Clockify got a post; the Jira worklog was found and recorded instead.
        assert_eq!(
            state.lock().unwrap().posted,
            vec![("clockify".to_string(), "10001".to_string())]
        );
        assert_eq!(history.records[0].remote_id, "10500");
        assert_eq!(history.records.len(), 2);
    }

    #[tokio::test]
    async fn failed_lookup_posts_nothing_and_keeps_the_entry() {
        let state = Shared::default();
        state.lock().unwrap().find_fails.push("jira".into());
        let mut store = store_with_entry();
        let mut history = HistoryStore::default();
        let report = fake_push(&mut store, &mut history, &state).await;

        assert_eq!((report.fully, report.partial), (0, 1));
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].1.contains("lookup failed"));
        assert!(state.lock().unwrap().posted.is_empty());
        assert!(history.records.is_empty());
        assert_eq!(store.entries.len(), 1);
        assert!(store.entries[0].pushed_clock_ids.is_empty());
    }

    #[tokio::test]
    async fn partial_push_records_only_what_succeeded_and_retry_finishes() {
        let state = Shared::default();
        state.lock().unwrap().log_fails.push("clockify".into());
        let mut store = two_clock_store();
        let mut history = HistoryStore::default();
        let report = fake_push(&mut store, &mut history, &state).await;

        assert_eq!((report.fully, report.partial), (0, 1));
        assert_eq!(store.entries[0].pushed_clock_ids, vec!["jira".to_string()]);
        assert_eq!(history.records.len(), 1);

        // Retry: Clockify works now, and Jira is not posted again.
        state.lock().unwrap().log_fails.clear();
        let report = fake_push(&mut store, &mut history, &state).await;
        assert_eq!((report.fully, report.partial), (1, 0));
        assert!(store.entries.is_empty());
        let posted: Vec<String> = state
            .lock()
            .unwrap()
            .posted
            .iter()
            .map(|(c, _)| c.clone())
            .collect();
        assert_eq!(posted, vec!["jira", "clockify"]);
        assert_eq!(history.records.len(), 2);
        assert_eq!(history.records[1].id, 2);
    }

    #[tokio::test]
    async fn missing_clock_is_an_error_not_a_record() {
        let state = Shared::default();
        let mut store = store_with_entry();
        store.entries[0].clock_ids = vec!["missing".into()];
        let mut history = HistoryStore::default();
        let report = fake_push(&mut store, &mut history, &state).await;
        assert_eq!(report.errors.len(), 1);
        assert!(history.records.is_empty());
    }
}
