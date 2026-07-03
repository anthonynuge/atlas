//! Filesystem watchers: every enabled root in the `watches` table gets a
//! notify watcher; events incrementally maintain the `files` index
//! (create/modify -> upsert with hash invalidation; remove -> forget).
//! Atlas's own data dir is never indexed.

use std::path::Path;
use std::sync::Arc;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use atlas_core::{index, watch};

use crate::DaemonState;

/// Keeps the watcher (and thereby its event thread) alive.
pub struct WatchSet {
    _watcher: RecommendedWatcher,
    pub roots: usize,
}

/// (Re)build all watchers from the `watches` table.
pub fn reload(state: &Arc<DaemonState>) -> notify::Result<()> {
    let watches = {
        let conn = state.conn.lock().unwrap();
        watch::list(&conn).map_err(|e| notify::Error::generic(&e.to_string()))?
    };

    let event_state = state.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        if let Ok(event) = event {
            handle_event(&event_state, event);
        }
    })?;

    let mut roots = 0;
    for w in watches.iter().filter(|w| w.enabled) {
        let mode = if w.recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        match watcher.watch(&w.root, mode) {
            Ok(()) => roots += 1,
            Err(e) => eprintln!("watch failed for {}: {e}", w.root.display()),
        }
    }

    *state.watcher.lock().unwrap() = Some(WatchSet {
        _watcher: watcher,
        roots,
    });
    eprintln!("watching {roots} root(s)");
    Ok(())
}

fn handle_event(state: &Arc<DaemonState>, event: Event) {
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        return;
    }
    for path in &event.paths {
        if path.starts_with(&state.paths.data_dir) {
            continue; // never index our own journal/trash/db
        }
        if let Err(e) = sync_path(state, path) {
            eprintln!("index update failed for {}: {e}", path.display());
        }
    }
}

/// Reconcile one path against reality: file exists -> upsert; gone ->
/// forget it (and any children, if it was a directory).
fn sync_path(state: &Arc<DaemonState>, path: &Path) -> atlas_core::Result<()> {
    let conn = state.conn.lock().unwrap();
    if path.is_file() {
        let (size, mtime) = index::stat(path)?;
        index::ensure(&conn, path, size, mtime)?;
    } else if !path.exists() {
        watch::forget_path(&conn, path)?;
    }
    Ok(())
}
