use colored::Colorize;

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::cli::PendingAction;
use crate::clocks::{build_clock, Clock};
use crate::config;
use crate::config::models::AppConfig;
use crate::error::{KlockError, Result};
use crate::services::audit::{audit, clocks_of, entry_minutes, unpushed_minutes};
use crate::services::pending::{apply_patch, push_all, remove as remove_entry, PendingPatch};
use crate::services::sessions::{perform_search_tasks, resolve_project};
use crate::session::{fuzzy_select, prompt_confirm, prompt_text};
use crate::utils::time::{format_minutes, format_span};

pub async fn handle(action: Option<PendingAction>) -> Result<()> {
    match action.unwrap_or(PendingAction::List { date: None }) {
        PendingAction::List { date } => list(date).await,
        PendingAction::Edit {
            idx,
            hours,
            start,
            end,
            description,
            task,
        } => edit(idx, hours, start, end, description, task).await,
        PendingAction::Remove { idx } => remove(idx),
        PendingAction::Push { yes, date } => push(yes, date).await,
    }
}

fn format_clocks(entry: &config::models::PendingEntry) -> String {
    entry
        .clock_ids
        .iter()
        .map(|cid| {
            if entry.pushed_clock_ids.contains(cid) {
                format!("{cid} ✓")
            } else {
                cid.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

async fn list(date: Option<NaiveDate>) -> Result<()> {
    let store = config::load_pending()?;
    let days = audit(&store.entries, date);
    if days.is_empty() {
        match date {
            Some(d) => println!("{} No pending entries on {d}.", "–".dimmed()),
            None => println!("{} No pending entries.", "–".dimmed()),
        }
        return Ok(());
    }

    let cfg = config::load_config()?;
    let mut clocks = ClockCache::default();
    for day in &days {
        println!("{}", "─".repeat(72));
        println!(
            "{}  {} pending in {} entr{}",
            day.date.to_string().bold(),
            format_minutes(day.total_minutes).yellow(),
            day.entries.len(),
            if day.entries.len() == 1 { "y" } else { "ies" }
        );
        for e in &day.entries {
            let key = e.task_key.as_deref().unwrap_or(&e.task_id);
            println!(
                "  #{:<3} {:<12} {}  [{}] {}",
                e.idx,
                format_span(e.start_time.as_deref(), e.end_time.as_deref()),
                format_minutes(entry_minutes(e)).yellow(),
                key.bold(),
                e.description
            );
            println!(
                "        {} → {}",
                e.platform_project_name.dimmed(),
                format_clocks(e)
            );
        }
        for note in &day.notes {
            if note.is_warning() {
                println!("  {} {}", "!".yellow(), note.describe());
            } else {
                println!("  {} {}", "·".dimmed(), note.describe().dimmed());
            }
        }
        for clock_id in clocks_of(&day.entries) {
            let pending = unpushed_minutes(&day.entries, &clock_id);
            match clocks.logged_minutes(&cfg, &clock_id, day.date).await {
                Ok(logged) => println!(
                    "  {} {} already logged, {} after push",
                    format!("{clock_id}:").bold(),
                    format_minutes(logged),
                    format_minutes(logged + pending)
                ),
                Err(e) => println!(
                    "  {} {}: couldn't read logged time: {e}",
                    "!".yellow(),
                    clock_id
                ),
            }
        }
    }
    println!("{}", "─".repeat(72));
    Ok(())
}

/// Builds each clock once per `list`, so a clock's credential is read once.
#[derive(Default)]
struct ClockCache {
    clocks: HashMap<String, std::result::Result<Box<dyn Clock>, String>>,
}

impl ClockCache {
    async fn logged_minutes(
        &mut self,
        cfg: &AppConfig,
        clock_id: &str,
        date: NaiveDate,
    ) -> std::result::Result<u32, String> {
        let clock = self
            .clocks
            .entry(clock_id.to_string())
            .or_insert_with(|| match cfg.clocks.iter().find(|c| c.id == clock_id) {
                None => Err(format!("clock '{clock_id}' missing from config")),
                Some(c) => build_clock(c).map_err(|e| e.to_string()),
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let hours = clock
            .get_logged_time(date)
            .await
            .map_err(|e| e.to_string())?;
        Ok((f64::from(hours) * 60.0).round().max(0.0) as u32)
    }
}

async fn edit(
    idx: u32,
    hours: Option<f32>,
    start: Option<String>,
    end: Option<String>,
    description: Option<String>,
    task_query: Option<String>,
) -> Result<()> {
    let mut store = config::load_pending()?;
    let mut patch = PendingPatch {
        hours,
        start,
        end,
        description,
        task: None,
    };

    let mut old_key = None;
    if let Some(query) = task_query {
        // Check the rest of the edit first, so a bad edit fails before the board search.
        apply_patch(&mut store.clone(), idx, patch.clone())?;
        let entry = store
            .entries
            .iter()
            .find(|e| e.idx == idx)
            .expect("apply_patch found the entry");
        old_key = Some(
            entry
                .task_key
                .clone()
                .unwrap_or_else(|| entry.task_id.clone()),
        );

        let cfg = config::load_config()?;
        let project = resolve_project(&cfg, &entry.project_code)?;
        let query = if query.trim().is_empty() {
            prompt_text("Search tasks:", None)?
        } else {
            query
        };
        let tasks = perform_search_tasks(&cfg, project, &query).await?;
        if tasks.is_empty() {
            return Err(KlockError::NotFound(format!(
                "No open tasks assigned to you match '{query}'"
            )));
        }
        patch.task = Some(fuzzy_select(
            tasks,
            |t| format!("[{}] {} ({})", t.key, t.title, t.status),
            "Select task:",
        )?);
    }

    apply_patch(&mut store, idx, patch)?;
    config::save_pending(&store)?;
    println!("{} Updated pending #{}", "✓".green(), idx);
    if let (Some(old), Some(e)) = (old_key, store.entries.iter().find(|e| e.idx == idx)) {
        println!(
            "      [{}] → [{}] {}",
            old,
            e.task_key.as_deref().unwrap_or(&e.task_id).bold(),
            e.task_title
        );
    }
    Ok(())
}

fn remove(idx: u32) -> Result<()> {
    let mut store = config::load_pending()?;
    remove_entry(&mut store, idx)?;
    config::save_pending(&store)?;
    println!("{} Removed pending #{}", "✓".green(), idx);
    Ok(())
}

async fn push(skip_confirm: bool, date: Option<NaiveDate>) -> Result<()> {
    let mut store = config::load_pending()?;
    let count = store
        .entries
        .iter()
        .filter(|e| date.is_none_or(|d| e.date == d))
        .count();
    if count == 0 {
        match date {
            Some(d) => println!("{} No pending entries on {d} to push.", "–".dimmed()),
            None => println!("{} No pending entries to push.", "–".dimmed()),
        }
        return Ok(());
    }

    let cfg = config::load_config()?;
    let entries = |n: usize| if n == 1 { "entry" } else { "entries" };
    match date {
        Some(d) => {
            let others = store.entries.len() - count;
            print!("About to push {count} pending {} on {d}.", entries(count));
            if others > 0 {
                print!(
                    " {others} on other dates {} pending.",
                    if others == 1 { "stays" } else { "stay" }
                );
            }
            println!();
        }
        None => println!("About to push {count} pending {}.", entries(count)),
    }
    if !skip_confirm && !prompt_confirm("Proceed?")? {
        println!("{} Cancelled.", "–".dimmed());
        return Ok(());
    }

    let mut history = config::load_history()?;
    let recorded_before = history.records.len();
    let report = push_all(&cfg, &mut store, &mut history, date).await;
    let recorded = history.records.len() - recorded_before;
    // History first: if saving the queue fails, the worklog IDs are still kept.
    config::save_history(&history)?;
    config::save_pending(&store)?;

    for (idx, clock_id) in &report.already_there {
        println!(
            "{} #{} already on '{}': a matching worklog exists, so nothing was posted",
            "·".dimmed(),
            idx,
            clock_id
        );
    }

    for (idx, msg) in &report.errors {
        println!("{} #{} {}", "✗".red(), idx, msg);
    }

    if report.partial > 0 {
        println!(
            "{} {} fully pushed, {} partial (kept in pending for retry)",
            "■".blue(),
            report.fully,
            report.partial
        );
    } else {
        println!("{} {} pushed", "■".blue(), report.fully);
    }
    if recorded > 0 {
        println!(
            "  {} {recorded} worklog{} saved: `klock history list --date YYYY-MM-DD` shows them, `klock history edit/delete <id>` fixes one",
            "·".dimmed(),
            if recorded == 1 { "" } else { "s" }
        );
    }
    Ok(())
}
