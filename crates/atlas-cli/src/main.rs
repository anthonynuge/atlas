use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use atlas_core::{db, dupes, hash, journal, locks, meta, organize, rename, trash, watch, AtlasPaths};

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
    /// Control the atlasd daemon (IPC server + watch folders).
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCmd,
    },
    /// Watch folders: keep the file index fresh via the daemon.
    Watch {
        #[command(subcommand)]
        cmd: WatchCmd,
    },
    /// Extract text from files (plain text, PDF text, image OCR).
    Ocr {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Emit JSON objects instead of raw text.
        #[arg(long)]
        json: bool,
    },
    /// Suggest AI-generated file names (local model via Ollama).
    Name {
        path: PathBuf,
        /// Rename to the top suggestion (journaled; `atlas undo` reverts).
        #[arg(long)]
        apply: bool,
        /// Number of suggestions.
        #[arg(short = 'n', long, default_value_t = 3)]
        count: usize,
    },
    /// Classify documents into your folder taxonomy (local model).
    Classify {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Comma-separated labels (overrides [taxonomy] in config.toml).
        #[arg(long)]
        labels: Option<String>,
        /// Move each file into <BASE>/<label>/ after classifying (journaled).
        #[arg(long, value_name = "BASE")]
        move_to: Option<PathBuf>,
    },
    /// Build/update the semantic search index for files or directories.
    Embed {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Rebuild the index from scratch (required after changing the
        /// embedding model).
        #[arg(long)]
        force: bool,
    },
    /// Natural-language search over indexed files.
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        top: usize,
        #[arg(long)]
        json: bool,
    },
    /// Find files similar to a given (indexed) file.
    Similar {
        path: PathBuf,
        #[arg(long, default_value_t = 10)]
        top: usize,
    },
    /// Describe an image/screenshot (OCR-first, local VLM fallback).
    Describe {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Always use the vision model, even for text-heavy screenshots.
        #[arg(long)]
        vlm: bool,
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
enum DaemonCmd {
    /// Start atlasd in the background (no-op if already running).
    Start,
    /// Ask a running atlasd to shut down.
    Stop,
    /// Show daemon status (uptime, watches, indexed files).
    Status,
}

#[derive(Subcommand)]
enum WatchCmd {
    /// Watch a directory; its files feed the index incrementally.
    Add {
        root: PathBuf,
        /// Watch only the directory itself, not subdirectories.
        #[arg(long)]
        no_recursive: bool,
    },
    /// Stop watching a directory.
    Rm { root: PathBuf },
    /// List watched directories.
    List,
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
        Cmd::Ocr {
            paths: targets,
            json,
        } => {
            let cfg = atlas_ai::config::Config::load(&paths.data_dir)?;
            let mut failed = false;
            for path in &targets {
                match atlas_ai::extract::text(&conn, &cfg.ocr, path) {
                    Ok(extraction) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::json!({
                                    "path": path, "kind": extraction.kind,
                                    "producer": extraction.producer, "text": extraction.content
                                })
                            );
                        } else {
                            if targets.len() > 1 {
                                println!("==> {} <==", path.display());
                            }
                            println!("{}", extraction.content);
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
        Cmd::Name { path, apply, count } => {
            let (cfg, model) = ai_context(&paths)?;
            let suggestions =
                atlas_ai::naming::suggest(&model, &conn, &cfg.ocr, &path, count.max(1))?;
            if apply {
                let new_name = &suggestions[0];
                let target = path.with_file_name(new_name);
                let batch_id = journal::begin_batch(
                    &conn,
                    &format!("ai rename {}", path.display()),
                )?;
                let from = atlas_core::fsops::absolutize(&path)?;
                locks::assert_unlocked(&conn, &from)?;
                journal::journaled_move(&conn, &batch_id, 0, &from, &target)?;
                journal::finish_batch(&conn, &batch_id)?;
                println!("{} -> {new_name}", path.display());
            } else {
                for (i, s) in suggestions.iter().enumerate() {
                    println!("{}. {s}", i + 1);
                }
                println!("(apply the top suggestion with --apply; undo with `atlas undo`)");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Classify {
            paths: targets,
            labels,
            move_to,
        } => {
            let (cfg, model) = ai_context(&paths)?;
            let labels: Vec<String> = match labels {
                Some(s) => s
                    .split(',')
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect(),
                None => cfg.taxonomy.labels.clone(),
            };
            let mut failed = false;
            let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
            for path in &targets {
                match atlas_ai::classify::classify(&model, &conn, &cfg.ocr, path, &labels) {
                    Ok(c) => {
                        println!("{}  {}", c.label, path.display());
                        if let Some(base) = &move_to {
                            let from = atlas_core::fsops::absolutize(path)?;
                            let file_name = from.file_name().unwrap_or_default().to_os_string();
                            moves.push((from, base.join(&c.label).join(file_name)));
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {}: {e}", path.display());
                        failed = true;
                    }
                }
            }
            if !moves.is_empty() {
                let batch_id = journal::begin_batch(
                    &conn,
                    &format!("classify-move {} file(s)", moves.len()),
                )?;
                for (seq, (from, to)) in moves.iter().enumerate() {
                    match locks::assert_unlocked(&conn, from)
                        .and_then(|()| journal::journaled_move(&conn, &batch_id, seq as i64, from, to))
                    {
                        Ok(()) => println!("moved {} -> {}", from.display(), to.display()),
                        Err(e) => {
                            eprintln!("error: {}: {e}", from.display());
                            failed = true;
                        }
                    }
                }
                journal::finish_batch(&conn, &batch_id)?;
            }
            Ok(exit(failed))
        }
        Cmd::Embed {
            paths: targets,
            force,
        } => {
            let (cfg, embedder) = embed_context(&paths)?;
            atlas_ai::search::ensure_ready(&conn, &embedder, force)?;
            let report = atlas_ai::search::embed_paths(&conn, &embedder, &cfg.ocr, &targets)?;
            for e in &report.errors {
                eprintln!("skipped: {e}");
            }
            println!(
                "indexed {} file(s), {} already current, {} skipped",
                report.embedded,
                report.skipped,
                report.errors.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Search { query, top, json } => {
            let (_cfg, embedder) = embed_context(&paths)?;
            atlas_ai::search::ensure_ready(&conn, &embedder, false)?;
            let hits = atlas_ai::search::search(&conn, &embedder, &query, top)?;
            if hits.is_empty() {
                println!("no matches (index files first with `atlas embed <dir>`)");
            }
            for h in hits {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({ "path": h.path, "distance": h.score, "snippet": h.snippet })
                    );
                } else {
                    println!("{:.3}  {}", h.score, h.path.display());
                    println!("       {}", h.snippet);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Similar { path, top } => {
            let (_cfg, embedder) = embed_context(&paths)?;
            atlas_ai::search::ensure_ready(&conn, &embedder, false)?;
            let hits = atlas_ai::search::similar(&conn, &path, top)?;
            if hits.is_empty() {
                println!("no similar files found");
            }
            for h in hits {
                println!("{:.3}  {}", h.score, h.path.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Describe {
            paths: targets,
            vlm,
        } => {
            let cfg = atlas_ai::config::Config::load(&paths.data_dir)?;
            let vision = atlas_ai::vision::OllamaVision::new(
                &cfg.ai.ollama_url,
                &cfg.ai.vision_model,
                &cfg.ai.keep_alive,
            )?;
            let mut failed = false;
            for path in &targets {
                match atlas_ai::vision::describe(&conn, &vision, &cfg.ocr, path, vlm) {
                    Ok(d) => {
                        if targets.len() > 1 {
                            println!("==> {} <==", path.display());
                        }
                        println!("[{}]", d.source);
                        println!("{}", d.text);
                    }
                    Err(e) => {
                        eprintln!("error: {}: {e}", path.display());
                        failed = true;
                    }
                }
            }
            Ok(exit(failed))
        }
        Cmd::Daemon { cmd } => match cmd {
            DaemonCmd::Start => {
                if ping(&paths) {
                    println!("daemon already running");
                    return Ok(ExitCode::SUCCESS);
                }
                spawn_daemon(&paths)?;
                for _ in 0..50 {
                    if ping(&paths) {
                        println!("daemon started");
                        return Ok(ExitCode::SUCCESS);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                eprintln!(
                    "daemon did not come up; check {}",
                    paths.data_dir.join("daemon.log").display()
                );
                Ok(ExitCode::FAILURE)
            }
            DaemonCmd::Stop => match atlas_ipc::Client::connect(&paths.data_dir) {
                Ok(mut client) => {
                    client
                        .call("shutdown", serde_json::json!({}))?
                        .map_err(anyhow::Error::msg)?;
                    println!("daemon stopping");
                    Ok(ExitCode::SUCCESS)
                }
                Err(_) => {
                    println!("daemon not running");
                    Ok(ExitCode::SUCCESS)
                }
            },
            DaemonCmd::Status => match atlas_ipc::Client::connect(&paths.data_dir) {
                Ok(mut client) => {
                    let status = client
                        .call("status", serde_json::json!({}))?
                        .map_err(anyhow::Error::msg)?;
                    println!("{}", serde_json::to_string_pretty(&status)?);
                    Ok(ExitCode::SUCCESS)
                }
                Err(_) => {
                    println!("daemon not running");
                    Ok(ExitCode::FAILURE)
                }
            },
        },
        Cmd::Watch { cmd } => match cmd {
            WatchCmd::Add { root, no_recursive } => {
                // Prefer the daemon so watching starts immediately.
                match atlas_ipc::Client::connect(&paths.data_dir) {
                    Ok(mut client) => {
                        client
                            .call(
                                "watch.add",
                                serde_json::json!({ "root": root, "recursive": !no_recursive }),
                            )?
                            .map_err(anyhow::Error::msg)?;
                        println!("watching {}", root.display());
                    }
                    Err(_) => {
                        watch::add(&conn, &root, !no_recursive)?;
                        println!(
                            "registered {} (daemon not running; watching begins with `atlas daemon start`)",
                            root.display()
                        );
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            WatchCmd::Rm { root } => {
                match atlas_ipc::Client::connect(&paths.data_dir) {
                    Ok(mut client) => {
                        client
                            .call("watch.rm", serde_json::json!({ "root": root }))?
                            .map_err(anyhow::Error::msg)?;
                    }
                    Err(_) => watch::remove(&conn, &root)?,
                }
                println!("stopped watching {}", root.display());
                Ok(ExitCode::SUCCESS)
            }
            WatchCmd::List => {
                let watches = watch::list(&conn)?;
                if watches.is_empty() {
                    println!("no watched directories");
                } else {
                    for w in watches {
                        println!(
                            "{}  {}{}",
                            w.root.display(),
                            if w.recursive { "(recursive)" } else { "(flat)" },
                            if w.enabled { "" } else { "  [disabled]" }
                        );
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

/// Load AI config and a checked Ollama client (clear error if down).
fn ai_context(
    paths: &AtlasPaths,
) -> Result<(atlas_ai::config::Config, atlas_ai::ollama::OllamaClient)> {
    let cfg = atlas_ai::config::Config::load(&paths.data_dir)?;
    let client = atlas_ai::ollama::OllamaClient::new(
        &cfg.ai.ollama_url,
        &cfg.ai.model,
        &cfg.ai.keep_alive,
    )?;
    client.check()?;
    Ok((cfg, client))
}

/// Load AI config and a ready Ollama embedder.
fn embed_context(
    paths: &AtlasPaths,
) -> Result<(atlas_ai::config::Config, atlas_ai::ollama::OllamaEmbedder)> {
    let cfg = atlas_ai::config::Config::load(&paths.data_dir)?;
    let embedder =
        atlas_ai::ollama::OllamaEmbedder::new(&cfg.ai.ollama_url, &cfg.ai.embed_model)?;
    Ok((cfg, embedder))
}

fn ping(paths: &AtlasPaths) -> bool {
    atlas_ipc::Client::connect(&paths.data_dir)
        .ok()
        .and_then(|mut c| c.call("ping", serde_json::json!({})).ok())
        .map(|r| r.is_ok())
        .unwrap_or(false)
}

/// Spawn atlasd (found next to this executable) detached, logging to
/// <data_dir>/daemon.log.
fn spawn_daemon(paths: &AtlasPaths) -> Result<()> {
    let exe = std::env::current_exe()?;
    let atlasd = exe
        .parent()
        .map(|d| d.join(if cfg!(windows) { "atlasd.exe" } else { "atlasd" }))
        .filter(|p| p.exists())
        .ok_or_else(|| anyhow::anyhow!("atlasd binary not found next to {}", exe.display()))?;
    let log = std::fs::File::create(paths.data_dir.join("daemon.log"))?;
    let mut cmd = std::process::Command::new(atlasd);
    cmd.env("ATLAS_DATA_DIR", &paths.data_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: survives this console.
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    cmd.spawn()?;
    Ok(())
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
