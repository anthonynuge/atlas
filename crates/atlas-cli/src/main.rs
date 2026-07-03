use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use atlas_core::{db, dupes, hash, journal, locks, meta, organize, rename, trash, AtlasPaths};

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
    /// Bulk rename by regex + template. Dry-run by default; --apply executes.
    Rename {
        /// Regex matched against each file name (e.g. "IMG_(\d+)").
        pattern: String,
        /// Replacement template with capture groups (e.g. "photo-$1").
        template: String,
        /// Files, or directories whose direct children are considered.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Execute the plan (as one undoable batch).
        #[arg(long)]
        apply: bool,
    },
    /// Find duplicate files (exact; optionally near-duplicate images).
    Dupes {
        #[arg(required = true)]
        dirs: Vec<PathBuf>,
        /// Also group visually similar images (perceptual hash).
        #[arg(long)]
        images: bool,
        /// Ignore files smaller than this many bytes.
        #[arg(long, default_value_t = 1)]
        min_size: u64,
        #[arg(long)]
        json: bool,
    },
    /// Extract metadata (mime, EXIF, PDF info, media via ffprobe).
    Meta {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Compact single-line JSON (default is pretty-printed).
        #[arg(long)]
        json: bool,
    },
    /// File a directory's children into subfolders. Dry-run by default.
    Organize {
        dir: PathBuf,
        /// Grouping rule.
        #[arg(long, value_enum)]
        by: ByRule,
        /// Execute the plan (as one undoable batch).
        #[arg(long)]
        apply: bool,
    },
    /// Advisory locks: protect paths from Atlas mutations.
    Lock {
        #[command(subcommand)]
        cmd: LockCmd,
    },
    /// Check Atlas state: paths, database health, crash leftovers.
    Doctor,
}

#[derive(Clone, Copy, ValueEnum)]
enum ByRule {
    /// Into <ext>/ subfolders.
    Ext,
    /// Into YYYY-MM/ subfolders by modification time.
    Date,
}

#[derive(Subcommand)]
enum LockCmd {
    /// Protect a path (and everything under it) from Atlas mutations.
    Acquire {
        path: PathBuf,
        /// Who/why (shown when a mutation is blocked).
        #[arg(long, default_value = "cli")]
        holder: String,
    },
    /// Remove a lock.
    Release { path: PathBuf },
    /// Show all locks.
    List,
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
        Cmd::Rename {
            pattern,
            template,
            paths: targets,
            apply,
        } => {
            let plan = rename::plan(&pattern, &template, &targets)?;
            for c in &plan.conflicts {
                eprintln!("conflict: {c}");
            }
            if apply {
                let reports = rename::apply(&conn, &plan)?;
                Ok(print_reports(&reports))
            } else {
                for item in &plan.items {
                    println!(
                        "{} -> {}",
                        item.from.display(),
                        item.to.file_name().unwrap_or_default().to_string_lossy()
                    );
                }
                println!(
                    "dry run: {} rename(s), {} conflict(s), {} skipped — re-run with --apply",
                    plan.items.len(),
                    plan.conflicts.len(),
                    plan.skipped
                );
                Ok(exit(!plan.conflicts.is_empty()))
            }
        }
        Cmd::Dupes {
            dirs,
            images,
            min_size,
            json,
        } => {
            let report = dupes::scan(&conn, &dirs, min_size, images)?;
            for e in &report.errors {
                eprintln!("warning: {e}");
            }
            if json {
                for g in &report.groups {
                    println!(
                        "{}",
                        serde_json::json!({
                            "kind": g.kind, "size": g.size, "hash": g.hash, "paths": g.paths
                        })
                    );
                }
            } else if report.groups.is_empty() {
                println!("no duplicates found ({} file(s) scanned)", report.scanned);
            } else {
                for (i, g) in report.groups.iter().enumerate() {
                    let label = match g.kind {
                        "exact" => format!("exact, {} bytes each", g.size.unwrap_or(0)),
                        _ => "visually similar".to_string(),
                    };
                    println!("group {} ({}, {} files):", i + 1, label, g.paths.len());
                    for p in &g.paths {
                        println!("  {}", p.display());
                    }
                }
                println!(
                    "{} group(s) across {} scanned file(s); free space with e.g. `atlas trash put <the copies you don't want>`",
                    report.groups.len(),
                    report.scanned
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Meta {
            paths: targets,
            json,
        } => {
            let mut failed = false;
            for path in &targets {
                match meta::extract(&conn, path) {
                    Ok(value) => {
                        if json {
                            println!("{value}");
                        } else {
                            println!("{}", serde_json::to_string_pretty(&value)?);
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
        Cmd::Organize { dir, by, apply } => {
            let rule = match by {
                ByRule::Ext => organize::Rule::Ext,
                ByRule::Date => organize::Rule::Date,
            };
            let plan = organize::plan(&dir, rule)?;
            for c in &plan.conflicts {
                eprintln!("conflict: {c}");
            }
            if apply {
                let reports = organize::apply(&conn, &dir, &plan)?;
                Ok(print_reports(&reports))
            } else {
                for (from, to) in &plan.items {
                    println!(
                        "{} -> {}",
                        from.file_name().unwrap_or_default().to_string_lossy(),
                        to.strip_prefix(&dir).unwrap_or(to).display()
                    );
                }
                println!(
                    "dry run: {} move(s), {} conflict(s), {} skipped — re-run with --apply",
                    plan.items.len(),
                    plan.conflicts.len(),
                    plan.skipped
                );
                Ok(exit(!plan.conflicts.is_empty()))
            }
        }
        Cmd::Lock { cmd } => match cmd {
            LockCmd::Acquire { path, holder } => {
                locks::acquire(&conn, &path, &holder)?;
                println!("locked {}", path.display());
                Ok(ExitCode::SUCCESS)
            }
            LockCmd::Release { path } => {
                locks::release(&conn, &path)?;
                println!("released {}", path.display());
                Ok(ExitCode::SUCCESS)
            }
            LockCmd::List => {
                let all = locks::list(&conn)?;
                if all.is_empty() {
                    println!("no locks held");
                } else {
                    for l in all {
                        println!("{}  {}  {}", l.acquired_at, l.holder, l.path.display());
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
        },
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
