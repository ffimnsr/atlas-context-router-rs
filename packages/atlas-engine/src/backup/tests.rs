use super::*;
use atlas_core::ParsedFile;

fn store_with_db() -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("worldtree.db");
    let mut store = Store::open(db_path.to_str().unwrap()).unwrap();
    store.migrate().unwrap();
    store
        .replace_files_transactional_for_repo(
            "repo_a",
            &[ParsedFile {
                path: "src/a.rs".to_owned(),
                language: Some("rust".to_owned()),
                hash: "h".to_owned(),
                size: None,
                nodes: Vec::new(),
                edges: Vec::new(),
            }],
        )
        .unwrap();
    (store, dir)
}

#[test]
fn dry_run_creates_no_backup() {
    let (store, dir) = store_with_db();
    let db_path = dir.path().join("worldtree.db");
    let info = pre_write_backup(
        &store,
        db_path.to_str().unwrap(),
        &BackupPolicy::default(),
        true,
    )
    .unwrap();
    assert!(info.is_none());
    assert!(!dir.path().join("backups").exists());
}

#[test]
fn disabled_policy_creates_no_backup() {
    let (store, dir) = store_with_db();
    let db_path = dir.path().join("worldtree.db");
    let info = pre_write_backup(
        &store,
        db_path.to_str().unwrap(),
        &BackupPolicy::disabled(),
        false,
    )
    .unwrap();
    assert!(info.is_none());
    assert!(!dir.path().join("backups").exists());
}

#[test]
fn backup_failure_fails_closed() {
    let (store, dir) = store_with_db();
    let db_path = dir.path().join("worldtree.db");
    // A regular file named `backups` makes directory creation fail.
    std::fs::write(dir.path().join("backups"), b"not a directory").unwrap();
    let error = pre_write_backup(
        &store,
        db_path.to_str().unwrap(),
        &BackupPolicy::default(),
        false,
    )
    .expect_err("backup failure must abort");
    assert!(
        format!("{error:#}").contains("backup"),
        "error must name the failed step: {error:#}"
    );
}

#[test]
fn backup_creates_one_file_and_prunes_to_policy() {
    let (store, dir) = store_with_db();
    let db_path = dir.path().join("worldtree.db");
    let policy = BackupPolicy::default().with_keep(2);
    for _ in 0..3 {
        pre_write_backup(&store, db_path.to_str().unwrap(), &policy, false).unwrap();
    }
    let backups = atlas_store_sqlite::list_backups(&dir.path().join("backups"));
    assert_eq!(backups.len(), 2);
    assert_eq!(policy.with_keep(10).keep, 2, "keep is hard-capped at 2");
}
