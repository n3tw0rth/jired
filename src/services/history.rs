//! Worklogs klock has pushed (`~/.klock/history.toml`): list, edit and delete them on
//! their clock by the IDs saved at push time.

use chrono::NaiveDate;

use crate::clocks::{Clock, TimeEntry};
use crate::config::models::{HistoryRecord, HistoryStore};
use crate::error::{KlockError, Result};
use crate::services::pending::{resolve_edit, Times};

#[derive(Debug, Clone, Default)]
pub struct HistoryPatch {
    pub hours: Option<f32>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub description: Option<String>,
}

impl HistoryPatch {
    fn is_empty(&self) -> bool {
        self.hours.is_none()
            && self.start.is_none()
            && self.end.is_none()
            && self.description.is_none()
    }
}

/// Records on `date` (all dates if `None`), oldest first, then by start time.
pub fn records_on(store: &HistoryStore, date: Option<NaiveDate>) -> Vec<&HistoryRecord> {
    let mut out: Vec<&HistoryRecord> = store
        .records
        .iter()
        .filter(|r| date.is_none_or(|d| r.date == d))
        .collect();
    out.sort_by(|a, b| {
        (a.date, a.start_time.as_deref(), a.id).cmp(&(b.date, b.start_time.as_deref(), b.id))
    });
    out
}

pub fn find(store: &HistoryStore, id: u32) -> Result<&HistoryRecord> {
    store
        .get(id)
        .ok_or_else(|| KlockError::NotFound(format!("History #{id} not found")))
}

/// The record after the edit, with start, end and hours kept in step (the same rules as
/// `pending edit`). Nothing is changed yet.
pub fn patched(record: &HistoryRecord, patch: &HistoryPatch) -> Result<HistoryRecord> {
    if patch.is_empty() {
        return Err(KlockError::ConfigError(
            "Nothing to change. Give --hours, --start, --end or --description.".to_string(),
        ));
    }
    let current = Times {
        start: record.start_time.clone(),
        end: record.end_time.clone(),
        hours: record.hours,
    };
    let times = resolve_edit(
        &current,
        patch.start.as_deref(),
        patch.end.as_deref(),
        patch.hours,
    )?;
    if times.start.is_none() {
        return Err(KlockError::ConfigError(
            "A pushed worklog needs a start time.".to_string(),
        ));
    }
    let mut out = record.clone();
    out.start_time = times.start;
    out.end_time = times.end;
    out.hours = times.hours;
    if let Some(d) = &patch.description {
        out.description = d.clone();
    }
    Ok(out)
}

/// Changes the worklog on its clock, then the record. If the clock refuses, the record
/// stays as it was.
pub async fn edit(
    clock: &dyn Clock,
    store: &mut HistoryStore,
    id: u32,
    patch: &HistoryPatch,
) -> Result<HistoryRecord> {
    let updated = patched(find(store, id)?, patch)?;
    clock
        .update_time(&updated.remote_id, &TimeEntry::from(&updated))
        .await?;
    let slot = store
        .records
        .iter_mut()
        .find(|r| r.id == id)
        .expect("found above");
    *slot = updated.clone();
    Ok(updated)
}

/// Deletes the worklog on its clock (unless `clock` is `None`), then the record.
pub async fn delete(
    clock: Option<&dyn Clock>,
    store: &mut HistoryStore,
    id: u32,
) -> Result<HistoryRecord> {
    let record = find(store, id)?.clone();
    if let Some(clock) = clock {
        clock
            .delete_time(&record.remote_id, &TimeEntry::from(&record))
            .await?;
    }
    store.records.retain(|r| r.id != id);
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::PendingEntry;
    use std::sync::Mutex;

    fn store() -> HistoryStore {
        let entry = |idx: u32, day: u32, start: &str, end: &str, hours: f32| PendingEntry {
            idx,
            clock_ids: vec!["jira".into()],
            pushed_clock_ids: Vec::new(),
            clock_id: None,
            project_code: "JP".into(),
            platform_project_name: "Project".into(),
            task_id: "10001".into(),
            task_key: Some("JP-1".into()),
            task_title: "Task".into(),
            description: "Task".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, day).unwrap(),
            start_time: Some(start.into()),
            end_time: Some(end.into()),
            hours,
        };
        let mut s = HistoryStore::default();
        s.record(&entry(1, 9, "1300", "1400", 1.0), "jira", "501".into());
        s.record(&entry(2, 8, "0900", "1000", 1.0), "jira", "500".into());
        s.record(&entry(3, 9, "0900", "0930", 0.5), "clockify", "abc".into());
        s
    }

    #[derive(Default)]
    struct FakeClock {
        fail: bool,
        calls: Mutex<Vec<(String, String, String, f32)>>,
    }

    #[async_trait::async_trait]
    impl Clock for FakeClock {
        async fn log_time(&self, _: &TimeEntry) -> Result<String> {
            unreachable!()
        }
        async fn find_existing(&self, _: &TimeEntry) -> Result<Option<String>> {
            unreachable!()
        }
        async fn update_time(&self, remote_id: &str, e: &TimeEntry) -> Result<()> {
            self.call("update", remote_id, e)
        }
        async fn delete_time(&self, remote_id: &str, e: &TimeEntry) -> Result<()> {
            self.call("delete", remote_id, e)
        }
        async fn get_logged_time(&self, _: NaiveDate) -> Result<f32> {
            unreachable!()
        }
    }

    impl FakeClock {
        fn call(&self, op: &str, remote_id: &str, e: &TimeEntry) -> Result<()> {
            if self.fail {
                return Err(KlockError::PlatformError("Jira said no".into()));
            }
            self.calls.lock().unwrap().push((
                op.into(),
                remote_id.into(),
                e.start_time.clone().unwrap_or_default(),
                e.hours,
            ));
            Ok(())
        }
    }

    fn hours(h: f32) -> HistoryPatch {
        HistoryPatch {
            hours: Some(h),
            ..Default::default()
        }
    }

    #[test]
    fn records_sorted_by_date_then_start() {
        let s = store();
        let ids: Vec<u32> = records_on(&s, None).iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![2, 3, 1]);
        let day9 = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let ids: Vec<u32> = records_on(&s, Some(day9)).iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![3, 1]);
        let day10 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        assert!(records_on(&s, Some(day10)).is_empty());
    }

    #[test]
    fn patch_moves_end_with_hours() {
        let r = patched(find(&store(), 1).unwrap(), &hours(1.5)).unwrap();
        assert_eq!(r.start_time.as_deref(), Some("1300"));
        assert_eq!(r.end_time.as_deref(), Some("1430"));
        assert!((r.hours - 1.5).abs() < 1e-4);
        assert_eq!(r.remote_id, "501");
    }

    #[test]
    fn patch_rejects_empty_disagreeing_and_cleared_start() {
        let s = store();
        let r = find(&s, 1).unwrap();
        assert!(patched(r, &HistoryPatch::default()).is_err());
        let bad = HistoryPatch {
            start: Some("0900".into()),
            end: Some("1000".into()),
            hours: Some(3.0),
            ..Default::default()
        };
        assert!(patched(r, &bad).is_err());
        let cleared = HistoryPatch {
            start: Some(String::new()),
            ..Default::default()
        };
        assert!(patched(r, &cleared).is_err());
    }

    #[test]
    fn patch_changes_description_only() {
        let p = HistoryPatch {
            description: Some("Review".into()),
            ..Default::default()
        };
        let r = patched(find(&store(), 2).unwrap(), &p).unwrap();
        assert_eq!(r.description, "Review");
        assert_eq!(r.hours, 1.0);
    }

    #[test]
    fn missing_id_is_not_found() {
        assert!(find(&store(), 99).is_err());
    }

    #[tokio::test]
    async fn edit_updates_clock_then_record() {
        let clock = FakeClock::default();
        let mut s = store();
        edit(&clock, &mut s, 2, &hours(2.0)).await.unwrap();
        assert_eq!(
            clock.calls.lock().unwrap()[0],
            ("update".into(), "500".into(), "0900".into(), 2.0)
        );
        let r = s.get(2).unwrap();
        assert_eq!(r.end_time.as_deref(), Some("1100"));
        assert_eq!(r.hours, 2.0);
    }

    #[tokio::test]
    async fn failed_edit_leaves_record_alone() {
        let clock = FakeClock {
            fail: true,
            ..Default::default()
        };
        let mut s = store();
        assert!(edit(&clock, &mut s, 2, &hours(2.0)).await.is_err());
        assert_eq!(s.get(2).unwrap().hours, 1.0);
    }

    #[tokio::test]
    async fn delete_removes_on_clock_then_record() {
        let clock = FakeClock::default();
        let mut s = store();
        let gone = delete(Some(&clock), &mut s, 3).await.unwrap();
        assert_eq!(gone.remote_id, "abc");
        assert_eq!(clock.calls.lock().unwrap()[0].0, "delete");
        assert_eq!(clock.calls.lock().unwrap()[0].1, "abc");
        assert!(s.get(3).is_none());
        assert_eq!(s.records.len(), 2);
    }

    #[tokio::test]
    async fn failed_delete_keeps_record() {
        let clock = FakeClock {
            fail: true,
            ..Default::default()
        };
        let mut s = store();
        assert!(delete(Some(&clock), &mut s, 3).await.is_err());
        assert!(s.get(3).is_some());
    }

    #[tokio::test]
    async fn local_delete_skips_the_clock() {
        let mut s = store();
        delete(None, &mut s, 1).await.unwrap();
        assert!(s.get(1).is_none());
    }
}
