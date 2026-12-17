<div align="center">

# klock

**A terminal time tracker that pulls tickets from your boards and logs work to your clocks.**

[![Rust](https://img.shields.io/badge/rust-2021-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](LICENSE)
[![Version](https://img.shields.io/badge/version-0.1.0-lightgrey?style=flat-square)](Cargo.toml)
[![Boards](https://img.shields.io/badge/boards-Jira%20%C2%B7%20ClickUp-0052CC?style=flat-square&logo=jira)](#how-it-works)
[![Clocks](https://img.shields.io/badge/clocks-Worklog%20%C2%B7%20Clockify-03A9F4?style=flat-square)](#how-it-works)

</div>


## Install

```sh
cargo install --path .
```

The terminal UI (`klock` with no subcommand) is off by default. To build it:

```sh
cargo install --path . --features tui
```

## Quick start

```sh
klock auth login       # 1. Authenticate at least one board and one clock
klock add ACME         # 2. Link a project to those integrations
klock start ACME       # 3. Start a session on a ticket
klock stop --at 1700   # 4. End the session — entries are queued for review
klock pending          # 5. Audit the queue…
klock pending push     #    …and push to all linked clocks
klock history          # 6. See what was pushed; fix it with `history edit/delete`
```

## Commands

| Command | Purpose |
|:--|:--|
| `klock auth login` / `logout` | Manage board and clock integrations |
| `klock add [CODE]` | Link a project to a board or clock |
| `klock remove [CODE]` | Unlink a board or clock from a project |
| `klock start [CODE] [QUERY]` | Search your open tickets and begin tracking |
| `klock stop [--at HHMM]` | End the session and queue the entry |
| `klock pending [list \| edit \| remove \| push]` | Audit and flush the queue (`--date YYYY-MM-DD` on `list` and `push`) |
| `klock history [list \| edit \| delete]` | List pushed worklogs, or change or delete one on its clock |
| `klock log [--summary]` | Show the active session, or your logged time per clock |
| `klock set [YYYY-MM-DD]` | Set the active logging date |

## How it works

- A project links to one or more **boards** (Jira, ClickUp) for ticket search and one or more **clocks** (Jira Worklog, Clockify) for time logging.
- `klock start` lists only tickets assigned to you that aren't done. Jira: `assignee = currentUser() AND statusCategory != Done`. ClickUp: your tasks in the project's space, without done or closed statuses. A blank search lists all of them. In Jira, the search is plain words: punctuation such as `( ) [ ] : * ? " -` is ignored, so wildcards and search operators don't work.
- `klock stop` does not post anywhere — it queues a single pending entry per session, carrying the list of clocks it should fan out to.
- An end time before the start time means the session ended after midnight. The entry is logged on the start date. Entries that go past midnight can be at most 12 hours, so a mistyped stop time is rejected instead of becoming a 23-hour entry.
- `klock pending list` groups entries by date and shows the daily total, overlaps, gaps, and the time already logged on each clock.
- `klock pending edit` keeps start, end and hours in step: change the start or end and the hours are recalculated; change the hours and the end moves (or the start, if you also give `--end`). An edit that sets all three to values that disagree is rejected.
- `klock pending push` writes the entry to every linked clock. Per-clock outcomes are tracked, so a partial failure stays in the queue and the next `push` skips the clocks that already succeeded.
- Before each post, `push` looks for a worklog of yours with the same start and length on that clock (same issue, for Jira). If one exists, for example because the response to an earlier push was lost, it is recorded and not posted again. If the check fails, nothing is posted for that clock.
- Every pushed worklog is saved with the clock's worklog ID. `klock history edit <id>` changes it on the clock (same start/end/hours rules as `pending edit`), and `klock history delete <id>` deletes it there. `history delete <id> --local` only forgets klock's record.
- `klock add` warns when a project logs to both a Jira clock and a Clockify clock: if Clockify syncs from Jira, each entry would reach Clockify twice.
- Clockify entries are written with a `[ISSUE-KEY] title` description and a `projectId` resolved by matching the Clockify project name to the Jira project — mirroring how the Clockify Jira marketplace app displays linked entries. Times are converted from your local time zone to UTC, and the end is the start plus the entry's length.
- When you add a Jira worklog clock to a project that already has a Jira board, klock reuses the board's API token. No second authentication.

## Storage

| Path | Contents |
|:--|:--|
| `~/.klock/config.toml` | Integrations and project links |
| `~/.klock/session.toml` | Active session |
| `~/.klock/state.toml` | Active logging date |
| `~/.klock/pending.toml` | Queued entries |
| `~/.klock/history.toml` | Pushed worklogs and their clock IDs |
| OS keyring | API tokens, service `klock-<integration-id>` |

## License

[MIT](LICENSE)
