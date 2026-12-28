use super::*;
use crate::migrations::LATEST_VERSION;
use rusqlite::params;

// --- existing foundation tests -------------------------------------------

#[test]
fn migration_creates_schema() {
    let store = open_in_memory();
    let stats = store.stats().unwrap();
    assert_eq!(stats.file_count, 0);
    assert_eq!(stats.node_count, 0);
    assert_eq!(stats.edge_count, 0);
}

#[test]
fn migration_creates_optional_flow_tables() {
    let store = open_in_memory();
    let mut stmt = store
        .conn
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name IN ('flows', 'flow_memberships', 'communities')
             ORDER BY name",
        )
        .unwrap();
    let names = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(names, vec!["communities", "flow_memberships", "flows"]);
}

#[test]
fn migration_schema_matches_checked_in_schema_sql() {
    let store = open_in_memory();
    assert_eq!(
        normalize_schema_sql(&schema_dump(&store.conn)),
        normalize_schema_sql(include_str!("../../migrations/schema.sql"))
    );
}

#[test]
fn migration_schema_matches_versioned_schema_fixtures() {
    assert_eq!(
        MIGRATIONS.len() as i32,
        LATEST_VERSION,
        "add fixture when migration count changes"
    );

    for migration in MIGRATIONS {
        let conn = open_unmigrated_in_memory();
        apply_migrations_through(&conn, migration.version);
        assert_eq!(
            schema_dump(&conn),
            schema_fixture(migration.version),
            "schema fixture mismatch at migration {}",
            migration.version
        );
    }
}

#[test]
fn migration_upgrades_every_historical_version_to_latest_schema() {
    let latest_version = MIGRATIONS.last().expect("latest migration").version;
    let latest_fixture = include_str!("../../migrations/schema.sql");

    for version in 0..latest_version {
        let conn = open_unmigrated_in_memory();
        apply_migrations_through(&conn, version);
        let mut store = Store {
            conn,
            trie_cache: std::cell::RefCell::new(None),
            repo_provenance_cache: std::cell::RefCell::new(None),
            _thread_bound: std::marker::PhantomData,
        };
        store.migrate().unwrap();
        assert_eq!(
            normalize_schema_sql(&schema_dump(&store.conn)),
            normalize_schema_sql(latest_fixture),
            "upgrade mismatch from schema version {}",
            version
        );
    }
}

#[test]
fn migration_016_preserves_rows_and_allows_same_path_across_repos() {
    let conn = open_unmigrated_in_memory();
    apply_migrations_through(&conn, 15);
    conn.execute(
        "INSERT INTO files (path, language, hash, size, indexed_at, source_repo_id)
         VALUES ('src/lib.rs', 'rust', 'repo-a-hash', 10, '2026-01-01T00:00:00Z', 'repo-a')",
        [],
    )
    .unwrap();

    let mut store = Store {
        conn,
        trie_cache: std::cell::RefCell::new(None),
        repo_provenance_cache: std::cell::RefCell::new(None),
        _thread_bound: std::marker::PhantomData,
    };
    store.migrate().unwrap();
    store
        .conn
        .execute(
            "INSERT INTO files (path, language, hash, size, indexed_at, source_repo_id)
             VALUES ('src/lib.rs', 'rust', 'repo-b-hash', 20, '2026-01-02T00:00:00Z', 'repo-b')",
            [],
        )
        .unwrap();

    assert_eq!(
        store.file_hash_for_repo("repo-a", "src/lib.rs").unwrap(),
        Some("repo-a-hash".to_string())
    );
    assert_eq!(
        store.file_hash_for_repo("repo-b", "src/lib.rs").unwrap(),
        Some("repo-b-hash".to_string())
    );
}

#[test]
fn migration_020_repo_scopes_chunks_and_drops_ambiguous_rows() {
    let conn = open_unmigrated_in_memory();
    apply_migrations_through(&conn, 19);
    conn.execute(
        "INSERT INTO nodes (kind, name, qualified_name, file_path, source_repo_id)
         VALUES ('function', 'unique', 'unique.rs::fn::unique', 'unique.rs', 'repo_a'),
                ('function', 'shared', 'shared.rs::fn::shared', 'shared.rs', 'repo_a'),
                ('function', 'shared', 'shared.rs::fn::shared', 'shared.rs', 'repo_b')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO retrieval_chunks (node_qn, chunk_idx, text)
         VALUES ('unique.rs::fn::unique', 0, 'unique chunk'),
                ('shared.rs::fn::shared', 0, 'shared chunk'),
                ('orphan.rs::fn::orphan', 0, 'orphan chunk')",
        [],
    )
    .unwrap();

    let mut store = Store {
        conn,
        trie_cache: std::cell::RefCell::new(None),
        repo_provenance_cache: std::cell::RefCell::new(None),
        _thread_bound: std::marker::PhantomData,
    };
    store.migrate().unwrap();

    // Only the uniquely-owned qname survives; the multi-owner and orphan rows
    // cannot be attributed correctly and are regenerated on the next index.
    let mut stmt = store
        .conn
        .prepare(
            "SELECT source_repo_id, node_qn FROM retrieval_chunks
             ORDER BY source_repo_id, node_qn",
        )
        .unwrap();
    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [("repo_a".to_string(), "unique.rs::fn::unique".to_string())]
    );
}

#[test]
fn schema_version_stored() {
    let store = open_in_memory();
    let version: i32 = store
        .conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM metadata WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        version,
        MIGRATIONS.last().expect("latest migration").version
    );
}

#[test]
fn migration_framework_records_history_and_provenance() {
    let store = open_in_memory();
    let history_count: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(history_count, MIGRATIONS.len() as i64);

    let mut stmt = store
        .conn
        .prepare("SELECT DISTINCT direction FROM schema_migrations ORDER BY direction")
        .unwrap();
    let directions = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(directions, vec!["up"]);

    let (db_kind, created_by, last_opened_by): (String, String, String) = store
        .conn
        .query_row(
            "SELECT db_kind, created_by, last_opened_by FROM atlas_provenance WHERE singleton_key = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(db_kind, "worldtree");
    assert_eq!(created_by, format!("atlas v{}", env!("CARGO_PKG_VERSION")));
    assert_eq!(last_opened_by, created_by);
}

#[test]
fn rollback_and_reupgrade_restore_latest_schema() {
    let mut store = open_in_memory();
    store.migrate_to(3).unwrap();
    let downgraded_version: i32 = store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(downgraded_version, 3);
    assert!(
        !table_columns(&store.conn, "files")
            .iter()
            .any(|column| column == "owner_id")
    );
    let rollback_events: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE direction = 'down'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rollback_events, i64::from(LATEST_VERSION - 3));

    store.migrate().unwrap();
    assert_eq!(
        normalize_schema_sql(&schema_dump(&store.conn)),
        normalize_schema_sql(include_str!("../../migrations/schema.sql"))
    );
}

#[test]
fn wal_mode_enabled() {
    let store = open_in_memory();
    let mode: String = store
        .conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    // In-memory databases report "memory" regardless; file DBs report "wal".
    assert!(!mode.is_empty());
}

#[test]
fn wal_mode_enabled_on_file_db() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("test.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    atlas_db_utils::apply_atlas_pragmas(&conn).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal", "file DB must use WAL journal mode");
}

// --- stats correctness ---------------------------------------------------

#[test]
fn migration_019_preserves_nodes_and_fts_rows_on_upgrade() {
    let conn = open_unmigrated_in_memory();
    apply_migrations_through(&conn, 18);
    let mut store = Store {
        conn,
        trie_cache: std::cell::RefCell::new(None),
        repo_provenance_cache: std::cell::RefCell::new(None),
        _thread_bound: std::marker::PhantomData,
    };
    let node = make_node(
        NodeKind::Function,
        "survivor",
        "src/lib.rs::fn::survivor",
        "src/lib.rs",
        "rust",
    );
    // Seed rows at schema v18 with raw SQL: the live mutation path targets the
    // current schema and cannot insert into an older nodes table.
    store
        .conn
        .execute(
            "INSERT INTO nodes
                 (kind, name, qualified_name, file_path, line_start, line_end,
                  language, parent_name, params, return_type, modifiers,
                  is_test, file_hash, extra_json, source_repo_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                node.kind.as_str(),
                node.name,
                node.qualified_name,
                node.file_path,
                node.line_start,
                node.line_end,
                node.language,
                node.parent_name,
                node.params,
                node.return_type,
                node.modifiers,
                node.is_test as i32,
                node.file_hash,
                serde_json::Value::Null.to_string(),
                "repo_a",
            ],
        )
        .unwrap();

    store.migrate().unwrap();

    let nodes: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM nodes WHERE source_repo_id = 'repo_a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(nodes, 1, "node rows must survive the 019 table rebuild");
    let fts_hits: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM nodes_fts WHERE nodes_fts MATCH 'survivor'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        fts_hits, 1,
        "nodes_fts external-content rows must stay aligned after the rebuild"
    );
    assert!(
        !store
            .integrity_check()
            .unwrap()
            .iter()
            .any(|issue| issue.starts_with("legacy_repo_identity:")),
        "upgraded graph must not carry legacy identity rows"
    );
}

#[test]
fn stats_returns_nodes_by_kind() {
    let mut store = open_in_memory();
    let func = make_node(NodeKind::Function, "fn1", "a.rs::fn::fn1", "a.rs", "rust");
    let strct = make_node(
        NodeKind::Struct,
        "MyStruct",
        "a.rs::struct::MyStruct",
        "a.rs",
        "rust",
    );
    store
        .replace_file_graph_for_repo(
            "repo_test",
            "a.rs",
            "h",
            Some("rust"),
            None,
            &[func, strct],
            &[],
        )
        .unwrap();

    let stats = store.stats().unwrap();
    assert_eq!(stats.node_count, 2);
    assert!(stats.nodes_by_kind.iter().any(|(k, _)| k == "function"));
    assert!(stats.nodes_by_kind.iter().any(|(k, _)| k == "struct"));
}

#[test]
fn provenance_meta_matches_graph_stats_and_excludes_synthetic_rows() {
    let mut store = open_in_memory();
    let real = make_node(NodeKind::Function, "fn1", "a.rs::fn::fn1", "a.rs", "rust");
    store
        .replace_file_graph_for_repo("repo_test", "a.rs", "h", Some("rust"), None, &[real], &[])
        .unwrap();
    let synthetic = make_node(
        NodeKind::Module,
        "owner",
        ".atlas/synthetic/owner::module::owner",
        ".atlas/synthetic/owner",
        "json",
    );
    store
        .replace_file_graph_for_repo(
            "repo_test",
            ".atlas/synthetic/owner",
            "h",
            Some("json"),
            None,
            &[synthetic],
            &[],
        )
        .unwrap();

    let stats = store.graph_stats().unwrap();
    let provenance = store.provenance_meta().unwrap();
    assert_eq!(provenance.indexed_file_count, stats.file_count);
    assert_eq!(provenance.indexed_file_count, 1);
    assert_eq!(provenance.last_indexed_at, stats.last_indexed_at);
}

#[test]
fn stats_returns_languages() {
    let mut store = open_in_memory();
    let node = make_node(NodeKind::Function, "fn1", "a.rs::fn::fn1", "a.rs", "rust");
    store
        .replace_file_graph_for_repo("repo_test", "a.rs", "h", Some("rust"), None, &[node], &[])
        .unwrap();

    let stats = store.stats().unwrap();
    assert!(stats.languages.iter().any(|language| language == "rust"));
}

#[test]
fn stats_last_indexed_at_set_after_replace() {
    let mut store = open_in_memory();
    let node = make_node(NodeKind::Function, "fn1", "a.rs::fn::fn1", "a.rs", "rust");
    store
        .replace_file_graph_for_repo("repo_test", "a.rs", "h", Some("rust"), None, &[node], &[])
        .unwrap();

    let stats = store.stats().unwrap();
    assert!(
        stats.last_indexed_at.is_some(),
        "last_indexed_at should be set"
    );
}

#[test]
fn integrity_check_clean_db() {
    let store = open_in_memory();
    let issues = store
        .integrity_check()
        .expect("integrity_check should not error");
    assert!(
        issues.is_empty(),
        "fresh in-memory DB should have no issues: {issues:?}"
    );
}

#[test]
fn integrity_check_after_writes() {
    let mut store = open_in_memory();
    let node = make_node(NodeKind::Function, "foo", "a.rs::fn::foo", "a.rs", "rust");
    store
        .replace_file_graph_for_repo("repo_test", "a.rs", "h1", Some("rust"), None, &[node], &[])
        .unwrap();
    let issues = store
        .integrity_check()
        .expect("integrity_check should not error");
    assert!(
        issues.is_empty(),
        "DB with data should still pass integrity check: {issues:?}"
    );
}

#[test]
fn integrity_check_reports_noncanonical_path_rows() {
    let store = open_in_memory();
    store
        .conn
        .execute(
            "INSERT INTO files (path, hash, language, indexed_at, source_repo_id)
             VALUES (?1, 'h1', 'rust', '2025-01-01T00:00:00Z', 'repo_test')",
            ["./src/lib.rs"],
        )
        .unwrap();

    let issues = store.integrity_check().expect("integrity_check should run");
    assert!(issues.iter().any(|issue| {
        issue.contains("noncanonical_path:")
            && issue.contains("table=files")
            && issue.contains("canonical=src/lib.rs")
    }));
}

#[test]
fn integrity_check_reports_legacy_identity_rows() {
    let store = open_in_memory();
    store
        .conn
        .execute(
            "INSERT INTO files (path, hash, language, indexed_at, source_repo_id)
             VALUES ('src/legacy.rs', 'h1', 'rust', '2025-01-01T00:00:00Z', 'legacy')",
            [],
        )
        .unwrap();

    let issues = store.integrity_check().expect("integrity_check should run");
    assert!(issues.iter().any(|issue| {
        issue.starts_with("legacy_repo_identity:")
            && issue.contains("table=files")
            && issue.contains("source_repo_id=legacy")
    }));
    assert_eq!(
        store.graph_store_health_class().unwrap(),
        Some(atlas_core::GraphStoreHealthClass::LogicalInconsistency)
    );
}

// --- orphan-node query regression ----------------------------------------
//
// Ensures orphan_nodes() uses the correct edge schema column names
// (source_qualified / target_qualified), not stale aliases like source_qn.

#[test]
fn orphan_nodes_returns_isolated_nodes() {
    let mut store = open_in_memory();
    let isolated = make_node(NodeKind::Function, "lone", "a.rs::fn::lone", "a.rs", "rust");
    let connected_a = make_node(
        NodeKind::Function,
        "caller",
        "a.rs::fn::caller",
        "a.rs",
        "rust",
    );
    let connected_b = make_node(
        NodeKind::Function,
        "callee",
        "a.rs::fn::callee",
        "a.rs",
        "rust",
    );
    let edge = make_edge(
        EdgeKind::Calls,
        "a.rs::fn::caller",
        "a.rs::fn::callee",
        "a.rs",
    );
    store
        .replace_file_graph_for_repo(
            "repo_test",
            "a.rs",
            "h",
            Some("rust"),
            None,
            &[isolated.clone(), connected_a, connected_b],
            &[edge],
        )
        .unwrap();

    let orphans = store
        .orphan_nodes(100)
        .expect("orphan_nodes must not error");
    assert_eq!(orphans.len(), 1, "only the lone node should be an orphan");
    assert_eq!(orphans[0].qualified_name, "a.rs::fn::lone");
}

#[test]
fn orphan_nodes_empty_when_all_nodes_connected() {
    let mut store = open_in_memory();
    let a = make_node(NodeKind::Function, "a", "a.rs::fn::a", "a.rs", "rust");
    let b = make_node(NodeKind::Function, "b", "a.rs::fn::b", "a.rs", "rust");
    let edge = make_edge(EdgeKind::Calls, "a.rs::fn::a", "a.rs::fn::b", "a.rs");
    store
        .replace_file_graph_for_repo(
            "repo_test",
            "a.rs",
            "h",
            Some("rust"),
            None,
            &[a, b],
            &[edge],
        )
        .unwrap();

    let orphans = store
        .orphan_nodes(100)
        .expect("orphan_nodes must not error");
    assert!(
        orphans.is_empty(),
        "no orphans expected when all nodes have edges"
    );
}

#[test]
fn orphan_nodes_exempt_synthetic_metadata_nodes() {
    let mut store = open_in_memory();
    // Real-file orphan must still be reported.
    let real_orphan = make_node(NodeKind::Function, "lone", "a.rs::fn::lone", "a.rs", "rust");
    // Synthetic package/workspace nodes are legitimately edge-less when their
    // owner has no workspace-membership link or member files.
    let synthetic_package = make_node(
        NodeKind::Package,
        "fuzz",
        "package::cargo:fuzz/Cargo.toml",
        ".atlas/synthetic/owners/package/cargo/cargo_fuzz_Cargo_toml.atlas",
        "toml",
    );
    store
        .replace_file_graph_for_repo(
            "repo_test",
            "a.rs",
            "h-a",
            Some("rust"),
            None,
            std::slice::from_ref(&real_orphan),
            &[],
        )
        .unwrap();
    store
        .replace_file_graph_for_repo(
            "repo_test",
            ".atlas/synthetic/owners/package/cargo/cargo_fuzz_Cargo_toml.atlas",
            "h-syn",
            Some("toml"),
            None,
            &[synthetic_package],
            &[],
        )
        .unwrap();

    let orphans = store
        .orphan_nodes(100)
        .expect("orphan_nodes must not error");
    assert_eq!(
        orphans.len(),
        1,
        "real orphans must still be reported; synthetic nodes are exempt"
    );
    assert_eq!(orphans[0].qualified_name, "a.rs::fn::lone");
}

#[test]
fn orphan_nodes_all_when_no_edges() {
    let mut store = open_in_memory();
    let a = make_node(NodeKind::Function, "a", "a.rs::fn::a", "a.rs", "rust");
    let b = make_node(NodeKind::Function, "b", "a.rs::fn::b", "a.rs", "rust");
    store
        .replace_file_graph_for_repo("repo_test", "a.rs", "h", Some("rust"), None, &[a, b], &[])
        .unwrap();

    let orphans = store
        .orphan_nodes(100)
        .expect("orphan_nodes must not error");
    assert_eq!(
        orphans.len(),
        2,
        "all nodes are orphans when there are no edges"
    );
}

// --- lock/retry behavior -------------------------------------------------
//
// Verifies that busy_timeout lets a write succeed even when a second
// connection holds the WAL write lock momentarily.  Two threads share the
// same file-backed DB; the blocker holds BEGIN IMMEDIATE for ~100 ms then
// rolls back.  The store write must succeed within the 5 s busy_timeout.

#[test]
fn write_succeeds_while_second_connection_holds_wal_write_lock() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let (_dir, path, mut store) = open_file_backed();

    // Barrier: both threads start at the same time.
    let barrier = Arc::new(Barrier::new(2));
    let barrier2 = Arc::clone(&barrier);
    let path2 = path.clone();

    // Blocker thread: opens its own connection, holds a write transaction for
    // ~100 ms, then rolls back so the store's write can proceed.
    let blocker = thread::spawn(move || {
        let conn = rusqlite::Connection::open(&path2).unwrap();
        // Acquire the WAL write lock.
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        // Signal that the lock is held, then wait for the writer to start.
        barrier2.wait();
        thread::sleep(Duration::from_millis(100));
        conn.execute_batch("ROLLBACK").unwrap();
    });

    // Wait until the blocker has the write lock, then try to write.
    barrier.wait();

    let node = make_node(
        NodeKind::Function,
        "fn1",
        "lock.rs::fn::fn1",
        "lock.rs",
        "rust",
    );
    store
        .replace_file_graph_for_repo(
            "repo_test",
            "lock.rs",
            "h1",
            Some("rust"),
            None,
            &[node],
            &[],
        )
        .expect("write must succeed within busy_timeout after lock is released");

    blocker.join().unwrap();

    // Confirm the node landed in the DB.
    let stats = store.stats().unwrap();
    assert_eq!(stats.node_count, 1);
}
