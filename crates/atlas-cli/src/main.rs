use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use atlas_core::{db, hash, journal, trash, AtlasPaths};

#[derive(Parser)]
#[command(
    name = "atlas",
    version,
    about = "Local-first intelligent file management. Every mutation is journaled; `atlas undo` reverts it."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// BLAKE3-hash files.
    Hash {
        /// Files to hash.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Emit JSON lines instead of `<hash>  <path>`.
        #[arg(long)]
        json: bool,
    },
    /// Manage the Atlas trash (safe delete).
    Trash {
        #[command(subcommand)]
        cmd: TrashCmd,
    },
    /// Undo the most recent batch(es) of file mutations.
    Undo {
        /// How many batches to undo.
        #[arg(default_value_t = 1)]
        count: usize,
        /// Skip hash verification of files being moved back.
        #[arg(long)]
        force: bool,
    },
    /// Show recent operation batches.
    History {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Check Atlas state: paths, database health, crash leftovers.
    Doctor,
}

#[derive(Subcommand)]
enum TrashCmd {
    /// Move files/directories to the trash (reversible with `atlas undo`).
    Put {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// List items currently in the trash.
    List,
    /// Restore items by id prefix, or the most recent item if no id given.
    Restore { ids: Vec<String> },
    /// Permanently delete trashed items. THE ONLY IRREVERSIBLE COMMAND.
    Empty {
        /// Required confirmation.
        #[arg(long)]
        yes: bool,
        /// Only purge items trashed more than N days ago.
        #[arg(long, value_name = "N")]
        older_than_days: Option<u64>,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let paths = AtlasPaths::resolve()?;
    let conn = db::open(&paths)?;

    match cli.cmd {
        Cmd::Hash { paths, json } => {
            let mut failed = false;
            for path in &paths {
                match hash::hash_file(path) {
                    Ok(h) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::json!({ "path": path, "blake3": h })
                            );
                        } else {
                            println!("{h}  {}", path.display());
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {}: {e}", path.display());
                        failed = true;
                    }
                }
            }
            Ok(exit(failed))
        }
        Cmd::Trash { cmd } => match cmd {
            TrashCmd::Put { paths: targets } => {
                let reports = trash::put(&conn, &paths, &targets)?;
                Ok(print_reports(&reports))
            }
            TrashCmd::List => {
                let entries = trash::list(&conn)?;
                if entries.is_empty() {
                    println!("trash is empty");
                } else {
                    for e in entries {
                        let kind = if e.is_dir { "dir " } else { "file" };
                        println!(
                            "{}  {}  {}  {}",
                            &e.id[..8],
                            kind,
                            e.trashed_at,
                            e.original_path.display()
                        );
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            TrashCmd::Restore { ids } => {
                let reports = trash::restore(&conn, &paths, &ids)?;
                Ok(print_reports(&reports))
            }
            TrashCmd::Empty {
                yes,
                older_than_days,
            } => {
                if !yes {
                    eprintln!(
                        "trash empty permanently deletes files and cannot be undone; re-run with --yes"
                    );
                    return Ok(ExitCode::FAILURE);
                }
                let purged = trash::empty(&conn, &paths, older_than_days)?;
                println!("permanently deleted {purged} item(s)");
                Ok(ExitCode::SUCCESS)
            }
        },
        Cmd::Undo { count, force } => {
            let reports = journal::undo(&conn, count, force)?;
            for line in reports {
                println!("{line}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::History { limit } => {
            let batches = journal::history(&conn, limit)?;
            if batches.is_empty() {
                println!("no operations recorded yet");
            } else {
                for b in batches {
                    println!(
                        "{}  {:7}  {}  {} ({} op(s))",
                        &b.id[..8],
                        b.status,
                        b.created_at,
                        b.description,
                        b.op_count
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Doctor => {
            println!("data dir : {}", paths.data_dir.display());
            println!("database : {}", paths.db_path.display());
            println!("trash dir: {}", paths.trash_dir.display());
            let mode: String =
                conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            println!("journal  : {mode}");
            let batches: i64 =
                conn.query_row("SELECT COUNT(*) FROM batches", [], |r| r.get(0))?;
            let trashed = trash::list(&conn)?.len();
            println!("batches  : {batches}");
            println!("trashed  : {trashed} item(s)");
            let pending = trash::pending_operations(&conn)?;
            if pending > 0 {
                println!(
                    "WARNING  : {pending} pending operation(s) found — a previous run may have crashed mid-mutation. Inspect with `atlas history`."
                );
            } else {
                println!("state    : clean");
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn print_reports(reports: &[trash::ItemReport]) -> ExitCode {
    let mut failed = false;
    for r in reports {
        match &r.outcome {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("error: {}: {e}", r.path.display());
                failed = true;
            }
        }
    }
    exit(failed)
}

fn exit(failed: bool) -> ExitCode {
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
