use colored::Colorize;

use chrono::NaiveDate;

use crate::cli::HistoryAction;
use crate::clocks::{build_clock, Clock};
use crate::config;
use crate::config::models::HistoryRecord;
use crate::error::{KlockError, Result};
use crate::services::audit::entry_minutes_of;
use crate::services::history::{self as svc, HistoryPatch};
use crate::session::prompt_confirm;
use crate::utils::time::{format_minutes, format_span};

pub async fn handle(action: Option<HistoryAction>) -> Result<()> {
    match action.unwrap_or(HistoryAction::List {
        date: None,
        all: false,
    }) {
        HistoryAction::List { date, all } => list(date, all),
        HistoryAction::Edit {
            id,
            hours,
            start,
            end,
            description,
        } => {
            edit(
                id,
                HistoryPatch {
                    hours,
                    start,
                    end,
                    description,
                },
            )
            .await
        }
        HistoryAction::Delete { id, yes, local } => delete(id, yes, local).await,
    }
}

fn line(r: &HistoryRecord) -> String {
    format!(
        "#{:<3} {:<12} {}  [{}] {}",
        r.id,
        format_span(r.start_time.as_deref(), r.end_time.as_deref()),
        format_minutes(entry_minutes_of(r.hours)).yellow(),
        r.task_key.as_deref().unwrap_or(&r.task_id).bold(),
        r.description
    )
}

fn list(date: Option<NaiveDate>, all: bool) -> Result<()> {
    let store = config::load_history()?;
    let date = if all {
        None
    } else {
        Some(match date {
            Some(d) => d,
            None => config::load_active_date()?,
        })
    };
    let records = svc::records_on(&store, date);
    if records.is_empty() {
        match date {
            Some(d) => println!("{} No pushed worklogs on {d}.", "–".dimmed()),
            None => println!("{} No pushed worklogs.", "–".dimmed()),
        }
        return Ok(());
    }

    let mut day: Option<NaiveDate> = None;
    for r in records {
        if day != Some(r.date) {
            println!("{}", "─".repeat(72));
            println!("{}", r.date.to_string().bold());
            day = Some(r.date);
        }
        println!("  {}", line(r));
        println!(
            "        {} → {} (worklog {}, from pending #{})",
            r.platform_project_name.dimmed(),
            r.clock_id,
            r.remote_id,
            r.pending_idx
        );
    }
    println!("{}", "─".repeat(72));
    Ok(())
}

fn clock_for(record: &HistoryRecord) -> Result<Box<dyn Clock>> {
    let cfg = config::load_config()?;
    let clock_cfg = cfg
        .clocks
        .iter()
        .find(|c| c.id == record.clock_id)
        .ok_or_else(|| {
            KlockError::ConfigError(format!(
                "Clock '{}' is no longer in the config. Use `history delete {} --local` to forget the record.",
                record.clock_id, record.id
            ))
        })?;
    build_clock(clock_cfg)
}

async fn edit(id: u32, patch: HistoryPatch) -> Result<()> {
    let mut store = config::load_history()?;
    let record = svc::find(&store, id)?;
    // Check the edit before building the clock, so a bad edit fails without a credential read.
    svc::patched(record, &patch)?;
    let clock = clock_for(record)?;
    let updated = svc::edit(clock.as_ref(), &mut store, id, &patch).await?;
    config::save_history(&store)?;
    println!(
        "{} Updated on '{}': {}",
        "✓".green(),
        updated.clock_id,
        line(&updated)
    );
    Ok(())
}

async fn delete(id: u32, yes: bool, local: bool) -> Result<()> {
    let mut store = config::load_history()?;
    let record = svc::find(&store, id)?.clone();
    println!("  {}", line(&record));
    let question = if local {
        "Forget this record? The worklog stays on the clock.".to_string()
    } else {
        format!(
            "Delete this worklog from '{}'? This can't be undone.",
            record.clock_id
        )
    };
    if !yes && !prompt_confirm(&question)? {
        println!("{} Cancelled.", "–".dimmed());
        return Ok(());
    }
    let clock = if local {
        None
    } else {
        Some(clock_for(&record)?)
    };
    svc::delete(clock.as_deref(), &mut store, id).await?;
    config::save_history(&store)?;
    if local {
        println!("{} Forgot history #{id}", "✓".green());
    } else {
        println!(
            "{} Deleted worklog {} from '{}'",
            "✓".green(),
            record.remote_id,
            record.clock_id
        );
    }
    Ok(())
}
