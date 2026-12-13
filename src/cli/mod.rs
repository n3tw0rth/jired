use clap::{Parser, Subcommand};

use crate::utils::time::hhmm_arg;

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
    /// Manage pending Clockify entries queued by `stop`
    Pending {
        #[command(subcommand)]
        action: Option<PendingAction>,
    },
}

#[derive(Subcommand)]
pub enum PendingAction {
    /// List pending entries (default if no action)
    List,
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
    },
    /// Remove a pending entry by its index
    Remove { idx: u32 },
    /// Push all pending entries to Clockify
    Push {
        /// Skip confirmation prompt
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum AuthAction {
    /// Log in to a board or clock integration
    Login,
    /// Log out from a board or clock integration
    Logout,
}
