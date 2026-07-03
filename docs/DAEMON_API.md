# Atlas Daemon API

Status: deterministic methods, watch folders, and the pipe/socket
transport are implemented. The HTTP listener and the job model
(`job.*`, `ai.*`, `search.*`) arrive with Phases 3–4.

The daemon (`atlasd`) owns long-lived state: watch folders, the file
index, warm AI models (Ollama with `keep_alive: -1`, plus a supervised
Python worker for OCR/embeddings). Clients — the `atlas` CLI, the yazi
plugin, and future integrations (launcher, Windows Explorer, Obsidian,
VS Code) — are thin.

## Transport

| Platform | Primary IPC | Optional HTTP |
|---|---|---|
| Windows | named pipe `\\.\pipe\atlas` | `http://127.0.0.1:7343` |
| Linux   | `$XDG_RUNTIME_DIR/atlas.sock` | `http://127.0.0.1:7343` |

- Protocol: newline-delimited JSON-RPC 2.0 over the pipe/socket. The
  (future) HTTP server exposes the same methods as `POST /rpc` and is
  bound to loopback only. **No other network listeners, ever.**
- The endpoint name embeds a hash of the data dir, so distinct data dirs
  (e.g. test sandboxes) get distinct daemons: `\\.\pipe\atlas-<hash>` on
  Windows, `<data_dir>/daemon.sock` on Unix.
- Single-user: pipe/socket created with owner-only permissions.
- Versioning: `status` returns `{proto: 1, version: "0.1.0"}`; clients
  check `proto` and refuse to talk across major bumps.

## Job model

Fast calls return results inline. Slow calls (OCR, classify, dupes scan,
embedding backfill) return `{job_id}` immediately; the daemon emits
`job.progress` notifications on the same connection, and any client may
poll `job.status` / call `job.cancel`. Jobs that mutate files journal
through the same Phase 0 machinery — `atlas undo` reverts daemon-driven
mutations identically.

## Methods

```
ping                          -> "pong"
status                        -> {proto, version, uptime_s, models: [...], watches: n, jobs: [...]}
shutdown                      -> ack; daemon flushes and exits

journal.history {limit}       -> [{id, description, created_at, status, op_count}]
journal.undo {count, force}   -> [{batch_id, description, reverted_ops}]

trash.put {paths: [...]}      -> per-item {path, ok, message}
trash.list {}                 -> [{id, original_path, is_dir, trashed_at}]
trash.restore {ids: [...]}    -> per-item results (empty ids = newest)
trash.empty {older_than_days?, confirm: true} -> {purged}

files.hash {paths}            -> [{path, blake3}]
files.meta {path}             -> {mime, size, mtime, exif?, pdf?, media?}

rename.bulk {pattern, template, paths, dry_run} -> [{from, to, applied}]
dupes.scan {roots}            -> job; result: [[path, path, ...], ...] groups
organize.apply {dir, rule, dry_run}             -> job; journaled moves

watch.add {root, recursive}   -> {watch_id}
watch.rm {watch_id}           -> ack
watch.list {}                 -> [{watch_id, root, enabled}]

ai.ocr {path, full_parse}     -> job; result: {text, blocks?}
ai.name {path}                -> {suggestions: ["..."]}   (apply via rename)
ai.classify {paths}           -> job; result: [{path, label, confidence}]
ai.describe {path}            -> job; result: {caption, ocr_used: bool}

search.semantic {query, top}  -> [{path, score, snippet}]
search.similar {path, top}    -> [{path, score}]

job.status {job_id}           -> {state: queued|running|done|error|cancelled, progress, result?}
job.cancel {job_id}           -> ack
```

## Degradation rules

- Daemon down → CLI executes deterministic methods (journal/trash/files/
  rename/dupes) directly against SQLite; AI/search methods fail with
  "daemon not running".
- Ollama down → all `ai.*`/`search.*` fail cleanly; nothing deterministic
  is affected (hard rule: deterministic features never depend on AI).
- SQLite is accessed by at most one writer: when the daemon runs, clients
  proxy everything through it; direct CLI access is only for daemon-down
  operation (WAL + busy_timeout make brief overlap safe).
