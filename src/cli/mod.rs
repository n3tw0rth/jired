use clap::{Parser, Subcommand};

use chrono::NaiveDate;

use crate::utils::time::{date_arg, hhmm_arg};

#[derive(Parser)]
#[command(
    name = "klock",
    version,
    about = "Track time from Jira/ClickUp boards to Jira Worklog/Clockify"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Manage authentication for boards and clocks
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Link a project to a board or clock integration
    Add {
        /// Project code (e.g. JP)
        project_code: Option<String>,
        /// Search string for filtering projects
        search_string: Option<String>,
    },
    /// Unlink a board or clock integration from a project
    Remove {
        /// Project code (e.g. JP)
        project_code: Option<String>,
    },
    /// Begin a tracked session on a task
    Start {
        /// Project code (e.g. JP)
        project_code: Option<String>,
        /// Search string for filtering tasks
        search_string: Option<String>,
        /// Override start time (HHMM or 'now')
        #[arg(long, value_parser = hhmm_arg)]
        start: Option<String>,
        /// Override end time (HHMM or 'now')
        #[arg(long, value_parser = hhmm_arg)]
        end: Option<String>,
    },
    /// End the current session and log time
    Stop {
        /// Stop time override (HHMM or 'now')
        #[arg(long, value_parser = hhmm_arg)]
        at: Option<String>,
    },
    /// Set the active date for time logging
    Set {
        /// Date in YYYY-MM-DD format
        date: Option<String>,
    },
    /// Show time log or active session
    Log {
        /// Show summary of all logged time for the active date
        #[arg(long)]
        summary: bool,
    },
    /// Manage pending entries queued by `stop`
    Pending {
        #[command(subcommand)]
        action: Option<PendingAction>,
    },
    /// Worklogs klock has pushed: list them, or fix one on its clock
    History {
        #[command(subcommand)]
        action: Option<HistoryAction>,
    },
}

#[derive(Subcommand)]
pub enum HistoryAction {
    /// List pushed worklogs for the active date (default if no action)
    List {
        /// Only this date (YYYY-MM-DD) instead of the active date
        #[arg(long, value_parser = date_arg, conflicts_with = "all")]
        date: Option<NaiveDate>,
        /// Every date
        #[arg(long)]
        all: bool,
    },
    /// Change a pushed worklog on its clock (same rules as `pending edit`)
    Edit {
        /// History ID (see `klock history`)
        id: u32,
        /// New duration in hours (decimal). Moves the end time; with --end, moves the start
        #[arg(long)]
        hours: Option<f32>,
        /// New start time (HHMM or 'now'). Hours are recalculated
        #[arg(long, value_parser = hhmm_arg)]
        start: Option<String>,
        /// New end time (HHMM or 'now'). Hours are recalculated
        #[arg(long, value_parser = hhmm_arg)]
        end: Option<String>,
        /// New description
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete a pushed worklog from its clock
    Delete {
        /// History ID (see `klock history`)
        id: u32,
        /// Skip confirmation prompt
        #[arg(long, short)]
        yes: bool,
        /// Only forget klock's record; leave the clock alone (e.g. already deleted there)
        #[arg(long)]
        local: bool,
    },
}

#[derive(Subcommand)]
pub enum PendingAction {
    /// Audit pending entries by date: totals, overlaps, gaps, time already on each clock
    /// (default if no action)
    List {
        /// Only this date (YYYY-MM-DD)
        #[arg(long, value_parser = date_arg)]
        date: Option<NaiveDate>,
    },
    /// Edit a pending entry by its index
    Edit {
        /// Pending entry index (see `pending list`)
        idx: u32,
        /// New duration in hours (decimal). Moves the end time; with --end, moves the start
        #[arg(long)]
        hours: Option<f32>,
        /// New start time (HHMM or 'now'). Hours are recalculated
        #[arg(long, value_parser = hhmm_arg)]
        start: Option<String>,
        /// New end time (HHMM or 'now'). Hours are recalculated
        #[arg(long, value_parser = hhmm_arg)]
        end: Option<String>,
        /// Override description (the [KEY] prefix is added on push)
        #[arg(long)]
        description: Option<String>,
        /// Pick a different ticket from the entry's project board. Without QUERY, asks for one
        #[arg(long, value_name = "QUERY", num_args = 0..=1, default_missing_value = "")]
        task: Option<String>,
    },
    /// Remove a pending entry by its index
    Remove { idx: u32 },
    /// Push pending entries to their clocks (all dates unless --date)
    Push {
        /// Skip confirmation prompt
        #[arg(long, short)]
        yes: bool,
        /// Only entries on this date (YYYY-MM-DD); the rest stay pending
        #[arg(long, value_parser = date_arg)]
        date: Option<NaiveDate>,
    },
}

#[derive(Subcommand)]
pub enum AuthAction {
    /// Log in to a board or clock integration
    Login,
    /// Log out from a board or clock integration
    Logout,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("klock").chain(args.iter().copied()))
    }

    fn list_date(args: &[&str]) -> Option<NaiveDate> {
        match parse(args).unwrap().command {
            Some(Commands::Pending {
                action: Some(PendingAction::List { date }),
            }) => date,
            _ => panic!("expected `pending list`"),
        }
    }

    #[test]
    fn pending_list_takes_a_date() {
        assert_eq!(
            list_date(&["pending", "list", "--date", "2026-12-08"]),
            NaiveDate::from_ymd_opt(2026, 12, 8)
        );
        assert_eq!(list_date(&["pending", "list"]), None);
    }

    #[test]
    fn pending_list_rejects_bad_dates() {
        assert!(parse(&["pending", "list", "--date", "2026-13-01"]).is_err());
        assert!(parse(&["pending", "list", "--date", "08-12-2026"]).is_err());
        assert!(parse(&["pending", "list", "--date", ""]).is_err());
    }

    fn edit_task(args: &[&str]) -> Option<String> {
        match parse(args).unwrap().command {
            Some(Commands::Pending {
                action: Some(PendingAction::Edit { task, .. }),
            }) => task,
            _ => panic!("expected `pending edit`"),
        }
    }

    #[test]
    fn pending_edit_task_query_is_optional() {
        assert_eq!(
            edit_task(&["pending", "edit", "3", "--task", "login bug"]).as_deref(),
            Some("login bug")
        );
        assert_eq!(
            edit_task(&["pending", "edit", "3", "--task"]).as_deref(),
            Some("")
        );
        assert_eq!(
            edit_task(&["pending", "edit", "3", "--task", "--hours", "1"]).as_deref(),
            Some("")
        );
        assert_eq!(edit_task(&["pending", "edit", "3", "--hours", "1"]), None);
    }

    #[test]
    fn pending_push_takes_a_date() {
        match parse(&["pending", "push", "--date", "2026-12-08", "-y"])
            .unwrap()
            .command
        {
            Some(Commands::Pending {
                action: Some(PendingAction::Push { yes, date }),
            }) => {
                assert!(yes);
                assert_eq!(date, NaiveDate::from_ymd_opt(2026, 12, 8));
            }
            _ => panic!("expected `pending push`"),
        }
        assert!(parse(&["pending", "push", "--date", "2026-12-32"]).is_err());
    }

    fn history(args: &[&str]) -> Option<HistoryAction> {
        match parse(args).unwrap().command {
            Some(Commands::History { action }) => action,
            _ => panic!("expected `history`"),
        }
    }

    #[test]
    fn bare_history_has_no_action() {
        assert!(history(&["history"]).is_none());
    }

    #[test]
    fn history_list_takes_date_or_all_not_both() {
        match history(&["history", "list", "--date", "2026-12-08"]) {
            Some(HistoryAction::List { date, all }) => {
                assert_eq!(date, NaiveDate::from_ymd_opt(2026, 12, 8));
                assert!(!all);
            }
            _ => panic!("expected list"),
        }
        assert!(matches!(
            history(&["history", "list", "--all"]),
            Some(HistoryAction::List {
                date: None,
                all: true
            })
        ));
        assert!(parse(&["history", "list", "--all", "--date", "2026-12-08"]).is_err());
    }

    #[test]
    fn history_edit_validates_times() {
        match history(&["history", "edit", "3", "--start", "0930", "--hours", "1.5"]) {
            Some(HistoryAction::Edit {
                id, start, hours, ..
            }) => {
                assert_eq!(id, 3);
                assert_eq!(start.as_deref(), Some("0930"));
                assert_eq!(hours, Some(1.5));
            }
            _ => panic!("expected edit"),
        }
        assert!(parse(&["history", "edit", "3", "--end", "2500"]).is_err());
        assert!(parse(&["history", "edit"]).is_err());
    }

    #[test]
    fn history_delete_flags() {
        assert!(matches!(
            history(&["history", "delete", "2", "-y", "--local"]),
            Some(HistoryAction::Delete {
                id: 2,
                yes: true,
                local: true
            })
        ));
        assert!(matches!(
            history(&["history", "delete", "2"]),
            Some(HistoryAction::Delete {
                yes: false,
                local: false,
                ..
            })
        ));
    }

    #[test]
    fn bare_pending_has_no_action() {
        assert!(matches!(
            parse(&["pending"]).unwrap().command,
            Some(Commands::Pending { action: None })
        ));
    }
}
