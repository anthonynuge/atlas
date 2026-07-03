//! End-to-end daemon tests: a real daemon on a real pipe/socket against
//! a temp data dir, driven by the blocking IPC client.

use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use atlas_core::{db, AtlasPaths};

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn daemon_serves_rpc_and_watches_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let paths = AtlasPaths::at(&data_dir).unwrap();
    db::open(&paths).unwrap(); // create schema before daemon + client race

    // Run the daemon on its own runtime thread.
    let daemon_paths = paths.clone();
    let daemon = std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(atlas_daemon::run(daemon_paths))
    });

    // Connect (retry while the endpoint comes up).
    let mut client = wait_for(Duration::from_secs(5), || {
        atlas_ipc::Client::connect(&data_dir).ok()
    })
    .expect("daemon should come up");

    // ping / status
    assert_eq!(
        client.call("ping", json!({})).unwrap().unwrap(),
        json!("pong")
    );
    let status = client.call("status", json!({})).unwrap().unwrap();
    assert_eq!(status["proto"], atlas_ipc::PROTO);

    // trash.put + journal.undo over IPC, journaled like any CLI mutation.
    let victim = work.join("doomed.txt");
    fs::write(&victim, "bye").unwrap();
    let result = client
        .call("trash.put", json!({ "paths": [victim] }))
        .unwrap()
        .unwrap();
    assert_eq!(result[0]["ok"], true, "{result}");
    assert!(!victim.exists());
    client
        .call("journal.undo", json!({ "count": 1 }))
        .unwrap()
        .unwrap();
    assert!(victim.exists(), "undo over IPC restored the file");

    // trash.empty requires explicit confirm.
    let err = client
        .call("trash.empty", json!({}))
        .unwrap()
        .expect_err("must refuse without confirm");
    assert!(err.contains("irreversible"));

    // watch.add, then drop a file in and expect it indexed.
    let added = client
        .call("watch.add", json!({ "root": work }))
        .unwrap()
        .unwrap();
    assert!(added["watch_id"].as_i64().is_some());
    let tracked = work.join("tracked.txt");
    fs::write(&tracked, "hello index").unwrap();

    let check = db::open(&paths).unwrap();
    let indexed = wait_for(Duration::from_secs(10), || {
        let n: i64 = check
            .query_row(
                "SELECT COUNT(*) FROM files WHERE path = ?1",
                [tracked.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap();
        (n == 1).then_some(())
    });
    assert!(indexed.is_some(), "watcher should index the new file");

    // Deleting the file un-indexes it.
    fs::remove_file(&tracked).unwrap();
    let forgotten = wait_for(Duration::from_secs(10), || {
        let n: i64 = check
            .query_row(
                "SELECT COUNT(*) FROM files WHERE path = ?1",
                [tracked.to_string_lossy()],
                |r| r.get(0),
            )
            .unwrap();
        (n == 0).then_some(())
    });
    assert!(forgotten.is_some(), "watcher should forget removed files");

    // Clean shutdown.
    client.call("shutdown", json!({})).unwrap().unwrap();
    let result = wait_for(Duration::from_secs(5), || daemon.is_finished().then_some(()));
    assert!(result.is_some(), "daemon should exit after shutdown");
}
