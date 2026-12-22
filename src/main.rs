//! See what Claude Code forgot when it compacted your session.

mod analyze;
mod log;
mod stats;
mod ui;

use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

use analyze::{Status, analyze, clean, clip, restore_note};
use log::Session;

/// See what Claude Code forgot when it compacted your session.
///
/// Reads the logs Claude Code already keeps. Nothing is modified or uploaded.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Folder with Claude Code project logs [default: ~/.claude/projects]
    #[arg(long, global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List sessions that were compacted
    List,
    /// Print what one compaction lost
    Report {
        /// Start of the session id [default: the newest]
        session: Option<String>,
        /// Which compaction, counting from 1 [default: the last]
        #[arg(short = 'n', long)]
        number: Option<usize>,
        /// Print everything as JSON
        #[arg(long, conflicts_with = "restore")]
        json: bool,
        /// With --json, leave out what was kept
        #[arg(long, requires = "json")]
        lost: bool,
        /// Print a note with the missing details, to paste into the session
        #[arg(long)]
        restore: bool,
    },
    /// Summarise all your sessions. Prints counts only, so it is safe to share
    Stats {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Open the interface with a made-up session
    Demo,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Command::Demo) = cli.command {
        return ui::run(vec![demo()]);
    }
    let dir = cli.dir.map_or_else(log::projects_dir, Ok)?;
    let sessions = log::load_all(&dir)?;
    if sessions.is_empty() {
        println!("No compacted sessions in {}.", dir.display());
        println!("Try `amnesia demo` to see what it looks like.");
        return Ok(());
    }
    match cli.command {
        None => ui::run(sessions),
        Some(Command::List) => print(&list(&sessions)),
        Some(Command::Stats { json }) => {
            let stats = stats::stats(&sessions);
            if json {
                print(&(serde_json::to_string_pretty(&stats)? + "\n"))
            } else {
                print(&stats.to_string())
            }
        }
        Some(Command::Report {
            session,
            number,
            json,
            lost,
            restore,
        }) => {
            let format = match (json, restore) {
                (true, _) => Format::Json { lost },
                (_, true) => Format::Note,
                _ => Format::Text,
            };
            report(&sessions, session.as_deref(), number, format)
        }
        Some(Command::Demo) => unreachable!("handled above"),
    }
}

/// Printing to a closed pipe (`amnesia list | head`) is not an error.
fn print(text: &str) -> Result<()> {
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

fn list(sessions: &[Session]) -> String {
    let mut out = String::new();
    for s in sessions {
        out.push_str(&format!(
            "{:<8}  {:>4}  {:>2}x  {:<24}  {}\n",
            clip(&s.id, 8),
            ago(s.modified),
            s.compactions.len(),
            clip(&clean(&s.project), 24),
            clip(&clean(&s.title), 60)
        ));
    }
    out
}

enum Format {
    Text,
    Note,
    Json { lost: bool },
}

fn report(
    sessions: &[Session],
    id: Option<&str>,
    number: Option<usize>,
    format: Format,
) -> Result<()> {
    let id = id.unwrap_or_default();
    let Some(session) = sessions.iter().find(|s| s.id.starts_with(id)) else {
        bail!("no compacted session starts with {id:?}; see `amnesia list`");
    };
    let total = session.compactions.len();
    let number = number.unwrap_or(total);
    if number == 0 || number > total {
        bail!("this session has {total} compaction(s), so -n must be 1 to {total}");
    }
    let mut r = analyze(&session.compactions[number - 1]);
    if let Format::Json { lost } = format {
        if lost {
            r.items.retain(|i| i.status != Status::Kept);
        }
        return print(&(serde_json::to_string_pretty(&r)? + "\n"));
    }
    let missing = r.items.iter().filter(|i| i.status == Status::Missing);
    if let Format::Note = format {
        return print(&restore_note(missing));
    }
    let mut out = format!(
        "{} · compaction {number} of {total} · {} → {} tokens\n{} missing, {} unclear, {} kept\n",
        clip(&session.id, 8),
        tokens(r.pre_tokens),
        tokens(r.post_tokens),
        r.count(Status::Missing),
        r.count(Status::Unclear),
        r.count(Status::Kept),
    );
    for status in [Status::Missing, Status::Unclear] {
        for item in r.items.iter().filter(|i| i.status == status) {
            let mark = if status == Status::Missing {
                '✗'
            } else {
                '~'
            };
            out.push_str(&format!(
                "\n{mark} {:<8}  {}",
                item.kind.label(),
                clip(&item.text, 160)
            ));
            if status == Status::Unclear {
                out.push_str(&format!("\n  closest:  {}", clip(&item.evidence, 160)));
            }
        }
    }
    print(&(out + "\n"))
}

pub fn demo() -> Session {
    log::parse(
        include_str!("../assets/demo.jsonl"),
        "demo".into(),
        SystemTime::now(),
    )
}

pub fn tokens(n: u64) -> String {
    if n >= 1000 {
        format!("{}k", (n + 500) / 1000)
    } else {
        n.to_string()
    }
}

pub fn ago(t: SystemTime) -> String {
    let secs = t.elapsed().unwrap_or_default().as_secs();
    match secs {
        0..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}
