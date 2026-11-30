use super::*;
use atlas_store_sqlite::Store;

#[test]
fn isolate_history_moves_snapshots_and_clears_primary() {
    let dir = tempfile::tempdir().unwrap();
    let primary_path = dir.path().join("worldtree.db");
    let hist_path = dir.path().join("history.db");

    let mut store = Store::open(primary_path.to_str().unwrap()).unwrap();
    store.migrate().unwrap();
    store.upsert_repo(dir.path().to_str().unwrap()).unwrap();
    let repo_id = store
        .find_repo_id(dir.path().to_str().unwrap())
        .unwrap()
        .unwrap();
    // Insert a snapshot into primary
    store
        .insert_snapshot(repo_id, "commit1", Some("tree1"), 10, 20, 5, 1.0, 0)
        .unwrap();
    drop(store);

    assert!(atlas_store_sqlite::database_has_snapshots(
        primary_path.to_str().unwrap()
    ));
    assert!(!hist_path.exists());

    // Isolate
    isolate_history_database(primary_path.to_str().unwrap()).unwrap();

    // Verify history.db exists and has snapshots
    assert!(hist_path.exists());
    assert!(atlas_store_sqlite::database_has_snapshots(
        hist_path.to_str().unwrap()
    ));

    // Verify primary has NO snapshots left
    assert!(!atlas_store_sqlite::database_has_snapshots(
        primary_path.to_str().unwrap()
    ));
}
