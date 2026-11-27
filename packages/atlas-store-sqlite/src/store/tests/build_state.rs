use super::*;

// ---------------------------------------------------------------------------
// Graph build lifecycle state tests
// ---------------------------------------------------------------------------

#[test]
fn begin_build_sets_state_building() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.state, GraphBuildState::Building);
    assert_eq!(status.nodes_written, 0);
    assert!(status.last_error.is_none());
}

#[test]
fn last_indexed_ref_roundtrip_and_status_field() {
    let store = open_in_memory();
    assert_eq!(store.last_indexed_ref("/repo").unwrap(), None);

    store
        .set_last_indexed_ref("/repo", "repo_1", "abc123")
        .unwrap();
    assert_eq!(
        store.last_indexed_ref("/repo").unwrap().as_deref(),
        Some("abc123")
    );
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.last_indexed_ref.as_deref(), Some("abc123"));
    assert_eq!(status.source_repo_id, "repo_1");

    // Upsert advances the ref and preserves it across begin_build resets.
    store.begin_build_for_repo("repo_1", "/repo").unwrap();
    store
        .set_last_indexed_ref("/repo", "repo_1", "def456")
        .unwrap();
    assert_eq!(
        store.last_indexed_ref("/repo").unwrap().as_deref(),
        Some("def456")
    );
}

#[test]
fn parser_fingerprint_roundtrip_is_repo_scoped() {
    let store = open_in_memory();
    assert_eq!(store.parser_fingerprint("repo_1").unwrap(), None);

    store.set_parser_fingerprint("repo_1", "rev1:abc").unwrap();
    assert_eq!(
        store.parser_fingerprint("repo_1").unwrap().as_deref(),
        Some("rev1:abc")
    );
    assert_eq!(store.parser_fingerprint("repo_2").unwrap(), None);

    store.set_parser_fingerprint("repo_1", "rev1:def").unwrap();
    assert_eq!(
        store.parser_fingerprint("repo_1").unwrap().as_deref(),
        Some("rev1:def")
    );
}

#[test]
fn finish_build_after_begin_sets_built_with_counters() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 10,
                files_processed: 9,
                files_accepted: 9,
                files_skipped_by_byte_budget: 1,
                files_failed: 1,
                bytes_accepted: 1024,
                bytes_skipped: 2048,
                nodes_written: 50,
                edges_written: 30,
                budget_stop_reason: Some("max_file_bytes".to_owned()),
            },
        )
        .unwrap();
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.state, GraphBuildState::Built);
    assert_eq!(status.files_discovered, 10);
    assert_eq!(status.files_processed, 9);
    assert_eq!(status.files_accepted, 9);
    assert_eq!(status.files_skipped_by_byte_budget, 1);
    assert_eq!(status.files_failed, 1);
    assert_eq!(status.bytes_accepted, 1024);
    assert_eq!(status.bytes_skipped, 2048);
    assert_eq!(status.nodes_written, 50);
    assert_eq!(status.edges_written, 30);
    assert_eq!(status.budget_stop_reason.as_deref(), Some("max_file_bytes"));
    assert!(status.last_built_at.is_some());
    assert!(status.last_error.is_none());
}

#[test]
fn fail_build_after_begin_sets_build_failed_with_error() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .fail_build_for_repo("repo_test", "/repo", "disk full")
        .unwrap();
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.state, GraphBuildState::BuildFailed);
    assert_eq!(status.last_error.as_deref(), Some("disk full"));
}

#[test]
fn build_recovery_metadata_persists_quarantine_details() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 1,
                files_processed: 1,
                files_accepted: 1,
                files_skipped_by_byte_budget: 0,
                files_failed: 0,
                bytes_accepted: 10,
                bytes_skipped: 0,
                nodes_written: 1,
                edges_written: 0,
                budget_stop_reason: None,
            },
        )
        .unwrap();
    store
        .set_build_recovery_metadata_for_repo(
            "repo_test",
            "/repo",
            Some("auto_quarantine_and_rebuild"),
            Some("/repo/.atlas/worldtree.db.quarantine.20260805T010203Z.0"),
        )
        .unwrap();

    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(
        status.recovery_mode.as_deref(),
        Some("auto_quarantine_and_rebuild")
    );
    assert_eq!(
        status.quarantine_path.as_deref(),
        Some("/repo/.atlas/worldtree.db.quarantine.20260805T010203Z.0")
    );
}

#[test]
fn get_build_status_returns_none_when_no_row() {
    let store = open_in_memory();
    let result = store.get_build_status("/nonexistent").unwrap();
    assert!(result.is_none());
}

#[test]
fn last_built_at_ms_tracks_finish_and_stays_null_before_it() {
    let store = open_in_memory();
    assert_eq!(store.last_built_at_ms("/repo").unwrap(), None);

    // `begin_build` writes no `last_built_at`, so an interrupted build reports
    // no timestamp until `finish_build` lands.
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    assert_eq!(store.last_built_at_ms("/repo").unwrap(), None);

    let before_ms = now_epoch_ms();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 1,
                files_processed: 1,
                files_accepted: 1,
                files_skipped_by_byte_budget: 0,
                files_failed: 0,
                bytes_accepted: 10,
                bytes_skipped: 0,
                nodes_written: 1,
                edges_written: 0,
                budget_stop_reason: None,
            },
        )
        .unwrap();
    let after_ms = now_epoch_ms();

    let built_ms = store.last_built_at_ms("/repo").unwrap().expect("timestamp");
    // `datetime('now')` truncates to whole seconds, so allow 2s lower-bound
    // slack for truncation and 1s upper-bound slack for clock skew.
    assert!(
        built_ms + 2000 >= before_ms && built_ms <= after_ms + 1000,
        "last_built_at_ms {built_ms} outside [{before_ms}, {after_ms}] window"
    );
    assert_eq!(store.last_built_at_ms("/nonexistent").unwrap(), None);
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

#[test]
fn list_build_statuses_returns_all_repos() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo/a").unwrap();
    store.begin_build_for_repo("repo_test", "/repo/b").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo/b",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 5,
                files_processed: 5,
                files_accepted: 5,
                files_skipped_by_byte_budget: 0,
                files_failed: 0,
                bytes_accepted: 500,
                bytes_skipped: 0,
                nodes_written: 20,
                edges_written: 10,
                budget_stop_reason: None,
            },
        )
        .unwrap();
    let statuses = store.list_build_statuses().unwrap();
    assert_eq!(statuses.len(), 2);
    // Ordered by repo_root
    assert_eq!(statuses[0].repo_root, "/repo/a");
    assert_eq!(statuses[0].state, GraphBuildState::Building);
    assert_eq!(statuses[1].repo_root, "/repo/b");
    assert_eq!(statuses[1].state, GraphBuildState::Built);
}

#[test]
fn interrupted_build_state_stays_building() {
    // Simulate a crash: begin_build called but finish/fail never called.
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    // Reopen — state must still be 'building', detectable by doctor.
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.state, GraphBuildState::Building);
}

#[test]
fn counters_overwritten_on_repeated_finish() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 5,
                files_processed: 5,
                files_accepted: 5,
                files_skipped_by_byte_budget: 0,
                files_failed: 0,
                bytes_accepted: 500,
                bytes_skipped: 0,
                nodes_written: 10,
                edges_written: 5,
                budget_stop_reason: None,
            },
        )
        .unwrap();
    // Second build run
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Built,
                files_discovered: 20,
                files_processed: 18,
                files_accepted: 18,
                files_skipped_by_byte_budget: 2,
                files_failed: 2,
                bytes_accepted: 1800,
                bytes_skipped: 200,
                nodes_written: 80,
                edges_written: 40,
                budget_stop_reason: Some("max_total_bytes_per_run".to_owned()),
            },
        )
        .unwrap();
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.files_discovered, 20);
    assert_eq!(status.files_accepted, 18);
    assert_eq!(status.nodes_written, 80);
}

#[test]
fn finish_build_persists_degraded_state_and_stop_reason() {
    let store = open_in_memory();
    store.begin_build_for_repo("repo_test", "/repo").unwrap();
    store
        .finish_build_for_repo(
            "repo_test",
            "/repo",
            BuildFinishStats {
                state: GraphBuildState::Degraded,
                files_discovered: 6,
                files_processed: 4,
                files_accepted: 4,
                files_skipped_by_byte_budget: 2,
                files_failed: 0,
                bytes_accepted: 400,
                bytes_skipped: 200,
                nodes_written: 12,
                edges_written: 8,
                budget_stop_reason: Some("max_total_bytes_per_run".to_owned()),
            },
        )
        .unwrap();

    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.state, GraphBuildState::Degraded);
    assert_eq!(
        status.budget_stop_reason.as_deref(),
        Some("max_total_bytes_per_run")
    );
    assert_eq!(status.files_skipped_by_byte_budget, 2);
}

#[test]
fn built_at_commit_roundtrip_and_status_field() {
    let store = open_in_memory();
    assert_eq!(store.built_at_commit("/repo").unwrap(), None);
    store
        .set_built_at_commit("/repo", "repo_1", "abc123")
        .unwrap();
    assert_eq!(
        store.built_at_commit("/repo").unwrap().as_deref(),
        Some("abc123")
    );
    let status = store.get_build_status("/repo").unwrap().unwrap();
    assert_eq!(status.built_at_commit.as_deref(), Some("abc123"));
    assert_eq!(
        store.latest_built_at_commit().unwrap().as_deref(),
        Some("abc123")
    );
}
