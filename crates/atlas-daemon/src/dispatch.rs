//! Method dispatch: deserialize typed params, run the atlas-core call on
//! a blocking thread (SQLite + file I/O), serialize the result.

use std::sync::Arc;

use serde_json::{json, Value};

use atlas_core::{dupes, journal, meta, organize, rename, trash, watch};
use atlas_ipc as ipc;

use crate::{watcher, DaemonState};

type RpcResult = Result<Value, String>;

pub async fn dispatch(state: Arc<DaemonState>, method: String, params: Value) -> RpcResult {
    match method.as_str() {
        "ping" => Ok(json!("pong")),
        "status" => {
            let conn = state.conn.lock().unwrap();
            let files: i64 = conn
                .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            let watches = watch::list(&conn).map_err(|e| e.to_string())?;
            Ok(json!({
                "proto": ipc::PROTO,
                "version": env!("CARGO_PKG_VERSION"),
                "uptime_s": state.started.elapsed().as_secs(),
                "indexed_files": files,
                "watches": watches.len(),
            }))
        }
        "shutdown" => {
            let _ = state.shutdown.send(true);
            Ok(json!({ "stopping": true }))
        }
        "watch.add" => {
            let p: ipc::WatchAddParams = parse(params)?;
            let added = {
                let conn = state.conn.lock().unwrap();
                watch::add(&conn, &p.root, p.recursive).map_err(|e| e.to_string())?
            };
            watcher::reload(&state).map_err(|e| e.to_string())?;
            Ok(json!({ "watch_id": added.id, "root": added.root }))
        }
        "watch.rm" => {
            let p: ipc::WatchRmParams = parse(params)?;
            {
                let conn = state.conn.lock().unwrap();
                watch::remove(&conn, &p.root).map_err(|e| e.to_string())?;
            }
            watcher::reload(&state).map_err(|e| e.to_string())?;
            Ok(json!({ "removed": true }))
        }
        "watch.list" => {
            let conn = state.conn.lock().unwrap();
            let watches = watch::list(&conn).map_err(|e| e.to_string())?;
            Ok(json!(watches
                .iter()
                .map(|w| json!({
                    "watch_id": w.id,
                    "root": w.root,
                    "recursive": w.recursive,
                    "enabled": w.enabled
                }))
                .collect::<Vec<_>>()))
        }
        // Everything below touches files and/or does real work: run blocking.
        _ => {
            let result = tokio::task::spawn_blocking(move || blocking_dispatch(state, method, params))
                .await
                .map_err(|e| format!("worker panicked: {e}"))?;
            result
        }
    }
}

fn blocking_dispatch(state: Arc<DaemonState>, method: String, params: Value) -> RpcResult {
    let conn = state.conn.lock().unwrap();
    match method.as_str() {
        "journal.history" => {
            let p: ipc::HistoryParams = parse(params)?;
            let batches = journal::history(&conn, p.limit).map_err(|e| e.to_string())?;
            Ok(json!(batches
                .iter()
                .map(|b| json!({
                    "id": b.id, "description": b.description,
                    "created_at": b.created_at, "status": b.status, "op_count": b.op_count
                }))
                .collect::<Vec<_>>()))
        }
        "journal.undo" => {
            let p: ipc::UndoParams = parse(params)?;
            let reports = journal::undo(&conn, p.count, p.force).map_err(|e| e.to_string())?;
            Ok(json!(reports))
        }
        "trash.put" => {
            let p: ipc::PathsParams = parse(params)?;
            let reports = trash::put(&conn, &state.paths, &p.paths).map_err(|e| e.to_string())?;
            Ok(reports_json(&reports))
        }
        "trash.list" => {
            let entries = trash::list(&conn).map_err(|e| e.to_string())?;
            Ok(json!(entries
                .iter()
                .map(|e| json!({
                    "id": e.id, "original_path": e.original_path,
                    "is_dir": e.is_dir, "trashed_at": e.trashed_at
                }))
                .collect::<Vec<_>>()))
        }
        "trash.restore" => {
            let p: ipc::RestoreParams = parse(params)?;
            let reports =
                trash::restore(&conn, &state.paths, &p.ids).map_err(|e| e.to_string())?;
            Ok(reports_json(&reports))
        }
        "trash.empty" => {
            let p: ipc::EmptyParams = parse(params)?;
            if !p.confirm {
                return Err("trash.empty is irreversible; set confirm: true".into());
            }
            let purged = trash::empty(&conn, &state.paths, p.older_than_days)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "purged": purged }))
        }
        "files.hash" => {
            let p: ipc::PathsParams = parse(params)?;
            let mut out = Vec::new();
            for path in &p.paths {
                match atlas_core::hash::hash_file(path) {
                    Ok(h) => out.push(json!({ "path": path, "blake3": h })),
                    Err(e) => out.push(json!({ "path": path, "error": e.to_string() })),
                }
            }
            Ok(json!(out))
        }
        "files.meta" => {
            let p: ipc::MetaParams = parse(params)?;
            meta::extract(&conn, &p.path).map_err(|e| e.to_string())
        }
        "rename.bulk" => {
            let p: ipc::RenameParams = parse(params)?;
            let plan = rename::plan(&p.pattern, &p.template, &p.paths).map_err(|e| e.to_string())?;
            let items: Vec<_> = plan
                .items
                .iter()
                .map(|i| json!({ "from": i.from, "to": i.to }))
                .collect();
            if p.apply {
                let reports = rename::apply(&conn, &plan).map_err(|e| e.to_string())?;
                Ok(json!({ "items": items, "applied": true, "results": reports_json(&reports) }))
            } else {
                Ok(json!({ "items": items, "applied": false, "conflicts": plan.conflicts, "skipped": plan.skipped }))
            }
        }
        "organize.apply" => {
            let p: ipc::OrganizeParams = parse(params)?;
            let rule = match p.by.as_str() {
                "ext" => organize::Rule::Ext,
                "date" => organize::Rule::Date,
                other => return Err(format!("unknown organize rule: {other}")),
            };
            let plan = organize::plan(&p.dir, rule).map_err(|e| e.to_string())?;
            let items: Vec<_> = plan
                .items
                .iter()
                .map(|(from, to)| json!({ "from": from, "to": to }))
                .collect();
            if p.apply {
                let reports = organize::apply(&conn, &p.dir, &plan).map_err(|e| e.to_string())?;
                Ok(json!({ "items": items, "applied": true, "results": reports_json(&reports) }))
            } else {
                Ok(json!({ "items": items, "applied": false, "conflicts": plan.conflicts, "skipped": plan.skipped }))
            }
        }
        "dupes.scan" => {
            let p: ipc::DupesParams = parse(params)?;
            let report =
                dupes::scan(&conn, &p.dirs, p.min_size, p.images).map_err(|e| e.to_string())?;
            Ok(json!({
                "scanned": report.scanned,
                "errors": report.errors,
                "groups": report.groups.iter().map(|g| json!({
                    "kind": g.kind, "size": g.size, "hash": g.hash, "paths": g.paths
                })).collect::<Vec<_>>(),
            }))
        }
        other => Err(format!("unknown method: {other}")),
    }
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("invalid params: {e}"))
}

fn reports_json(reports: &[journal::ItemReport]) -> Value {
    json!(reports
        .iter()
        .map(|r| match &r.outcome {
            Ok(msg) => json!({ "path": r.path, "ok": true, "message": msg }),
            Err(e) => json!({ "path": r.path, "ok": false, "message": e }),
        })
        .collect::<Vec<_>>())
}
