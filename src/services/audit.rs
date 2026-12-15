//! End-of-day audit of pending entries: group by date, total, overlaps and gaps.
//! Pure functions only; fetching what is already on a clock happens in the command.

use std::collections::BTreeMap;

use chrono::NaiveDate;

use crate::config::models::PendingEntry;
use crate::utils::time::{
    format_minutes, hhmm_to_minutes, minutes_to_hhmm, span_minutes, MINUTES_PER_DAY,
};

/// Pending entries for one date, sorted by start time, with what the audit found.
#[derive(Debug)]
pub struct DayAudit<'a> {
    pub date: NaiveDate,
    pub entries: Vec<&'a PendingEntry>,
    pub total_minutes: u32,
    pub notes: Vec<Note>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Note {
    /// Entry `second` starts before entry `first` ends. `from`-`to` is the shared time,
    /// in minutes since the day's midnight (past 1440 = the next day).
    Overlap {
        first: u32,
        second: u32,
        from: u32,
        to: u32,
    },
    /// No entry covers `from`-`to`, between two entries.
    Gap { from: u32, to: u32 },
    /// The entry has no valid start or end, so it can't be checked for overlaps or gaps.
    MissingTimes { idx: u32 },
}

impl Note {
    /// One-line description for `pending list`.
    pub fn describe(&self) -> String {
        match self {
            Note::Overlap {
                first,
                second,
                from,
                to,
            } => format!(
                "#{second} overlaps #{first} by {} ({}-{})",
                format_minutes(to - from),
                clock_time(*from),
                clock_time(*to)
            ),
            Note::Gap { from, to } => format!(
                "gap {}-{} ({})",
                clock_time(*from),
                clock_time(*to),
                format_minutes(to - from)
            ),
            Note::MissingTimes { idx } => format!(
                "#{idx} has no valid start/end; set them with `klock pending edit {idx} --start HHMM --end HHMM`"
            ),
        }
    }

    /// Overlaps and missing times need fixing before a push; gaps may be breaks.
    pub fn is_warning(&self) -> bool {
        !matches!(self, Note::Gap { .. })
    }
}

/// Groups entries by date (oldest first). With `date`, only that date.
pub fn audit(entries: &[PendingEntry], date: Option<NaiveDate>) -> Vec<DayAudit<'_>> {
    let mut by_date: BTreeMap<NaiveDate, Vec<&PendingEntry>> = BTreeMap::new();
    for e in entries.iter().filter(|e| date.is_none_or(|d| e.date == d)) {
        by_date.entry(e.date).or_default().push(e);
    }
    by_date
        .into_iter()
        .map(|(date, mut entries)| {
            // Entries without a start go last; ties keep queue order.
            entries.sort_by_key(|e| (span(e).map_or(u32::MAX, |(s, _)| s), e.idx));
            DayAudit {
                date,
                total_minutes: entries.iter().map(|e| entry_minutes(e)).sum(),
                notes: day_notes(&entries),
                entries,
            }
        })
        .collect()
}

/// Whole minutes in an entry's hours.
pub fn entry_minutes(entry: &PendingEntry) -> u32 {
    entry_minutes_of(entry.hours)
}

/// Whole minutes in an hours value; 0 for zero, negative or NaN.
pub fn entry_minutes_of(hours: f32) -> u32 {
    let m = (f64::from(hours) * 60.0).round();
    if m.is_finite() && m > 0.0 {
        m as u32
    } else {
        0
    }
}

/// Minutes on `clock_id` that a push would add: entries for that clock not yet pushed to it.
pub fn unpushed_minutes(entries: &[&PendingEntry], clock_id: &str) -> u32 {
    entries
        .iter()
        .filter(|e| e.clock_ids.iter().any(|c| c == clock_id))
        .filter(|e| !e.pushed_clock_ids.iter().any(|c| c == clock_id))
        .map(|e| entry_minutes(e))
        .sum()
}

/// Clocks the entries go to, once each, in first-seen order.
pub fn clocks_of(entries: &[&PendingEntry]) -> Vec<String> {
    let mut clocks: Vec<String> = Vec::new();
    for c in entries.iter().flat_map(|e| &e.clock_ids) {
        if !clocks.contains(c) {
            clocks.push(c.clone());
        }
    }
    clocks
}

/// Start and end in minutes since the day's midnight, if both are valid. An entry past
/// midnight ends after 1440.
fn span(entry: &PendingEntry) -> Option<(u32, u32)> {
    let start = entry.start_time.as_deref()?;
    let s = hhmm_to_minutes(start)?;
    let len = span_minutes(start, entry.end_time.as_deref()?).ok()?;
    Some((s, s + len))
}

/// HHMM for minutes since the day's midnight, with "+1" for the next day.
fn clock_time(minutes: u32) -> String {
    if minutes >= MINUTES_PER_DAY {
        format!("{}+1", minutes_to_hhmm(minutes - MINUTES_PER_DAY))
    } else {
        minutes_to_hhmm(minutes)
    }
}

/// `entries` must be sorted by start, as `audit` does.
fn day_notes(entries: &[&PendingEntry]) -> Vec<Note> {
    let mut notes = Vec::new();
    // The entry that ends latest so far: (idx, end).
    let mut latest: Option<(u32, u32)> = None;
    for e in entries {
        let Some((start, end)) = span(e) else {
            notes.push(Note::MissingTimes { idx: e.idx });
            continue;
        };
        match latest {
            Some((first, prev_end)) if start < prev_end => notes.push(Note::Overlap {
                first,
                second: e.idx,
                from: start,
                to: end.min(prev_end),
            }),
            Some((_, prev_end)) if start > prev_end => notes.push(Note::Gap {
                from: prev_end,
                to: start,
            }),
            _ => {}
        }
        if latest.is_none_or(|(_, prev_end)| end > prev_end) {
            latest = Some((e.idx, end));
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    fn entry(idx: u32, d: u32, start: Option<&str>, end: Option<&str>, hours: f32) -> PendingEntry {
        PendingEntry {
            idx,
            clock_ids: vec!["jira".into()],
            pushed_clock_ids: Vec::new(),
            clock_id: None,
            project_code: "JP".into(),
            platform_project_name: "Project".into(),
            task_id: "10001".into(),
            task_key: Some(format!("JP-{idx}")),
            task_title: "Task".into(),
            description: "Task".into(),
            date: day(d),
            start_time: start.map(String::from),
            end_time: end.map(String::from),
            hours,
        }
    }

    fn timed(idx: u32, start: &str, end: &str) -> PendingEntry {
        let mins = hhmm_to_minutes(end).unwrap() - hhmm_to_minutes(start).unwrap();
        entry(idx, 8, Some(start), Some(end), mins as f32 / 60.0)
    }

    fn idxs(day: &DayAudit) -> Vec<u32> {
        day.entries.iter().map(|e| e.idx).collect()
    }

    #[test]
    fn groups_by_date_oldest_first() {
        let entries = vec![
            entry(1, 9, Some("0900"), Some("1000"), 1.0),
            entry(2, 8, Some("0900"), Some("1000"), 1.0),
            entry(3, 9, Some("1000"), Some("1030"), 0.5),
        ];
        let days = audit(&entries, None);
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, day(8));
        assert_eq!(idxs(&days[0]), vec![2]);
        assert_eq!(days[1].date, day(9));
        assert_eq!(idxs(&days[1]), vec![1, 3]);
        assert_eq!(days[1].total_minutes, 90);
    }

    #[test]
    fn date_filter_keeps_one_day() {
        let entries = vec![
            entry(1, 9, Some("0900"), Some("1000"), 1.0),
            entry(2, 8, Some("0900"), Some("1000"), 1.0),
        ];
        let days = audit(&entries, Some(day(8)));
        assert_eq!(days.len(), 1);
        assert_eq!(idxs(&days[0]), vec![2]);
        assert!(audit(&entries, Some(day(10))).is_empty());
    }

    #[test]
    fn sorts_by_start_and_puts_missing_times_last() {
        let entries = vec![
            entry(1, 8, None, None, 0.5),
            timed(2, "1300", "1400"),
            timed(3, "0900", "1000"),
        ];
        let days = audit(&entries, None);
        assert_eq!(idxs(&days[0]), vec![3, 2, 1]);
    }

    #[test]
    fn back_to_back_entries_have_no_notes() {
        let entries = vec![timed(1, "0900", "1000"), timed(2, "1000", "1130")];
        assert!(audit(&entries, None)[0].notes.is_empty());
    }

    #[test]
    fn finds_gap() {
        let entries = vec![timed(1, "0900", "1000"), timed(2, "1100", "1200")];
        assert_eq!(
            audit(&entries, None)[0].notes,
            vec![Note::Gap { from: 600, to: 660 }]
        );
    }

    #[test]
    fn finds_overlap() {
        let entries = vec![timed(1, "0900", "1030"), timed(2, "1000", "1100")];
        assert_eq!(
            audit(&entries, None)[0].notes,
            vec![Note::Overlap {
                first: 1,
                second: 2,
                from: 600,
                to: 630
            }]
        );
    }

    #[test]
    fn entry_inside_another_overlaps_by_its_length() {
        let entries = vec![timed(1, "0900", "1200"), timed(2, "1000", "1030")];
        assert_eq!(
            audit(&entries, None)[0].notes,
            vec![Note::Overlap {
                first: 1,
                second: 2,
                from: 600,
                to: 630
            }]
        );
    }

    #[test]
    fn long_entry_hides_gap_and_overlaps_later_entries() {
        // #1 covers the morning, so #2 ending early doesn't create a gap before #3.
        let entries = vec![
            timed(1, "0900", "1200"),
            timed(2, "0930", "1000"),
            timed(3, "1130", "1300"),
        ];
        assert_eq!(
            audit(&entries, None)[0].notes,
            vec![
                Note::Overlap {
                    first: 1,
                    second: 2,
                    from: 570,
                    to: 600
                },
                Note::Overlap {
                    first: 1,
                    second: 3,
                    from: 690,
                    to: 720
                },
            ]
        );
    }

    #[test]
    fn missing_or_bad_times_are_noted() {
        let entries = vec![
            timed(1, "0900", "1000"),
            entry(2, 8, Some("0900"), None, 1.0),
            entry(3, 8, Some("now"), Some("1000"), 1.0),
            entry(4, 8, Some("1000"), Some("0900"), 1.0),
        ];
        let notes = &audit(&entries, None)[0].notes;
        assert_eq!(
            notes,
            &vec![
                Note::MissingTimes { idx: 2 },
                Note::MissingTimes { idx: 3 },
                Note::MissingTimes { idx: 4 },
            ]
        );
    }

    #[test]
    fn overnight_entry_is_checked_into_the_next_day() {
        // #2 runs 2300 to 0100 the next day; #3 starts at 2330 and overlaps it.
        let entries = vec![
            timed(1, "2100", "2300"),
            entry(2, 8, Some("2300"), Some("0100"), 2.0),
            entry(3, 8, Some("2330"), Some("2345"), 0.25),
        ];
        let notes = &audit(&entries, None)[0].notes;
        assert_eq!(
            notes,
            &vec![Note::Overlap {
                first: 2,
                second: 3,
                from: 23 * 60 + 30,
                to: 23 * 60 + 45
            }]
        );
    }

    #[test]
    fn overnight_overlap_describes_next_day_times() {
        let note = Note::Overlap {
            first: 1,
            second: 2,
            from: 23 * 60 + 30,
            to: 24 * 60 + 30,
        };
        assert_eq!(note.describe(), "#2 overlaps #1 by 1h 00m (2330-0030+1)");
    }

    #[test]
    fn end_far_before_start_is_still_missing_times() {
        // 1000 -> 0900 would be 23h overnight: over the cap, so not a valid span.
        let entries = vec![entry(1, 8, Some("1000"), Some("0900"), 1.0)];
        assert_eq!(
            audit(&entries, None)[0].notes,
            vec![Note::MissingTimes { idx: 1 }]
        );
    }

    #[test]
    fn total_uses_whole_minutes() {
        // 63 min stored as f32 hours still totals 63, and 0 or NaN hours add nothing.
        let entries = vec![
            entry(1, 8, None, None, 63.0 / 60.0),
            entry(2, 8, None, None, 0.0),
            entry(3, 8, None, None, f32::NAN),
        ];
        assert_eq!(audit(&entries, None)[0].total_minutes, 63);
    }

    #[test]
    fn unpushed_minutes_skip_other_clocks_and_pushed_entries() {
        let mut both = timed(1, "0900", "1000");
        both.clock_ids = vec!["jira".into(), "clockify".into()];
        both.pushed_clock_ids = vec!["jira".into()];
        let jira_only = timed(2, "1000", "1030");
        let entries = [&both, &jira_only];
        assert_eq!(unpushed_minutes(&entries, "jira"), 30);
        assert_eq!(unpushed_minutes(&entries, "clockify"), 60);
        assert_eq!(unpushed_minutes(&entries, "other"), 0);
    }

    #[test]
    fn notes_describe_themselves() {
        let overlap = Note::Overlap {
            first: 1,
            second: 2,
            from: 600,
            to: 630,
        };
        assert_eq!(overlap.describe(), "#2 overlaps #1 by 0h 30m (1000-1030)");
        assert!(overlap.is_warning());

        let gap = Note::Gap { from: 720, to: 780 };
        assert_eq!(gap.describe(), "gap 1200-1300 (1h 00m)");
        assert!(!gap.is_warning());

        let missing = Note::MissingTimes { idx: 4 };
        assert!(missing.describe().contains("pending edit 4"));
        assert!(missing.is_warning());
    }

    #[test]
    fn clocks_listed_once_in_order() {
        let mut a = timed(1, "0900", "1000");
        a.clock_ids = vec!["jira".into(), "clockify".into()];
        let b = timed(2, "1000", "1030");
        assert_eq!(clocks_of(&[&a, &b]), vec!["jira", "clockify"]);
    }
}
