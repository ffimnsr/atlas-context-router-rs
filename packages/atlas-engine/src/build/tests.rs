use super::*;
use atlas_core::{BudgetStatus, Node, NodeId, NodeKind};
use atlas_parser::{ExternalParserConfig, ExternalSymbolRule};
use atlas_store_sqlite::Store;
use std::process::Command;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Atlas Test")
        .env("GIT_AUTHOR_EMAIL", "test@atlas")
        .env("GIT_COMMITTER_NAME", "Atlas Test")
        .env("GIT_COMMITTER_EMAIL", "test@atlas")
        .status()
        .expect("git command");
    assert!(status.success(), "git {args:?} failed");
}

/// Copy the vendored tree-sitter-rust grammar C sources into a tempdir so
/// the loader compiles it (same path a user grammar checkout would take).
fn external_rust_grammar() -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("grammar").join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let registry_dir = std::path::PathBuf::from(env!("CARGO_HOME")).join("registry/src");
    let mut found = None;
    for vendor_dir in std::fs::read_dir(&registry_dir).unwrap() {
        let vendor_dir = vendor_dir.unwrap().path();
        if !vendor_dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&vendor_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("tree-sitter-rust-") && entry.path().join("src/parser.c").exists() {
                found = Some(entry.path().join("src"));
                break;
            }
        }
        if found.is_some() {
            break;
        }
    }
    let src = found.unwrap_or_else(|| {
        panic!(
            "vendored tree-sitter-rust grammar source not found under {}",
            registry_dir.display()
        )
    });
    for file in ["parser.c", "scanner.c", "grammar.json", "node-types.json"] {
        std::fs::copy(src.join(file), src_dir.join(file)).unwrap();
    }
    std::fs::create_dir_all(src_dir.join("tree_sitter")).unwrap();
    for entry in std::fs::read_dir(src.join("tree_sitter")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(
            entry.path(),
            src_dir.join("tree_sitter").join(entry.file_name()),
        )
        .unwrap();
    }
    let root = camino::Utf8PathBuf::from(dir.path().join("grammar").to_string_lossy().into_owned());
    (dir, root)
}

#[test]
fn build_graph_parses_external_language_from_config() {
    let (_grammar_dir, grammar_root) = external_rust_grammar();
    let lib_cache = tempfile::tempdir().unwrap();
    let external = ExternalParserConfig {
        language_name: "rust".to_owned(),
        extensions: vec!["myrs".to_owned()],
        grammar_dir: Some(grammar_root.to_string()),
        grammar_lib_dir: Some(lib_cache.path().to_string_lossy().into_owned()),
        symbols: vec![ExternalSymbolRule {
            tree_kind: "function_item".to_owned(),
            node_kind: NodeKind::Function,
            name_field: "name".to_owned(),
            params_field: None,
            return_type_field: None,
            modifier_node_kinds: Vec::new(),
        }],
        call_node_kinds: Vec::new(),
        ..Default::default()
    };

    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    git(repo_root, &["init", "--quiet"]);
    std::fs::write(
        repo_root.join("main.myrs"),
        "fn hello() -> i32 {\n    1\n}\n",
    )
    .unwrap();
    git(repo_root, &["add", "main.myrs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![external],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();
    assert_eq!(summary.parsed, 1, "external-language file must be parsed");

    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    let sigs = store.node_signatures_by_file("main.myrs").unwrap();
    assert!(
        sigs.contains_key("main.myrs::function::hello"),
        "external-language symbol must be in the graph"
    );
}

#[test]
fn build_graph_dispatches_extension_aliases_to_target_language() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    git(repo_root, &["init", "--quiet"]);
    std::fs::create_dir_all(repo_root.join("templates")).unwrap();
    std::fs::write(
        repo_root.join("templates/item.tmpl"),
        "fn item() -> i32 {\n    1\n}\n",
    )
    .unwrap();
    git(repo_root, &["add", "templates/item.tmpl"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: Vec::new(),
            extension_language: std::collections::BTreeMap::from([(
                "tmpl".to_owned(),
                "rust".to_owned(),
            )]),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    assert_eq!(summary.parsed, 1, "aliased extension must be parsed");
    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    let sigs = store
        .node_signatures_by_file("templates/item.tmpl")
        .unwrap();
    assert!(
        sigs.contains_key("templates/item.tmpl::fn::item"),
        "alias must dispatch through the rust handler: {sigs:?}"
    );
}

#[test]
#[cfg(unix)]
fn build_graph_counts_plugin_failures_as_parse_errors() {
    let external = ExternalParserConfig {
        language_name: "custom".to_owned(),
        extensions: vec!["cust".to_owned()],
        command: Some("printf".to_owned()),
        args: vec!["not json".to_owned()],
        ..Default::default()
    };

    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("main.cust"), "fn hello() {}\n").unwrap();
    git(repo_root, &["add", "main.cust"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: false,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![external],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .expect("plugin failure is a per-file parse error, not a build abort");
    assert_eq!(
        summary.parsed, 0,
        "parsed={} parse_errors={} unsupported={}",
        summary.parsed, summary.parse_errors, summary.skipped_unsupported
    );
    assert_eq!(summary.parse_errors, 1);
}

#[test]
fn build_graph_records_indexed_ref_after_clean_build() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(repo_root, &["add", "a.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions::default(),
    )
    .unwrap();

    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    let head = head_ref(Utf8Path::from_path(repo_root).unwrap()).unwrap();
    assert_eq!(
        store
            .last_indexed_ref(repo_root.to_str().unwrap())
            .unwrap()
            .as_deref(),
        Some(head.as_str()),
        "clean full build must record the synced HEAD ref"
    );
}

#[test]
fn build_graph_replaces_same_hash_stale_file_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(
        repo_root.join("lib.rs"),
        "pub struct Greeter;\nimpl Greeter { pub fn greet(&self) {} }\n",
    )
    .unwrap();
    git(repo_root, &["add", "lib.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let lib_path = repo_root.join("lib.rs");
    let file_path = Utf8Path::from_path(&lib_path).unwrap();
    let file_hash = atlas_repo::hash_file(file_path).unwrap();
    let source_repo_id = atlas_repo::stable_repo_id(Utf8Path::from_path(repo_root).unwrap());

    let mut store = Store::open(db_path.to_str().unwrap()).unwrap();
    store
        .replace_file_graph_for_repo(
            &source_repo_id,
            "lib.rs",
            &file_hash,
            Some("rust"),
            None,
            &[Node {
                id: NodeId::UNSET,
                kind: NodeKind::Function,
                name: "stale".to_owned(),
                qualified_name: "lib.rs::fn::stale".to_owned(),
                file_path: "lib.rs".to_owned(),
                line_start: 1,
                line_end: 1,
                language: "rust".to_owned(),
                parent_name: Some("lib.rs".to_owned()),
                params: Some("()".to_owned()),
                return_type: None,
                modifiers: None,
                is_test: false,
                file_hash: file_hash.clone(),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            }],
            &[],
        )
        .unwrap();

    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    assert_eq!(
        summary.skipped_unchanged, 0,
        "full build must not skip stored hashes"
    );
    assert_eq!(summary.parsed, 1, "full build must reparse tracked files");

    let refreshed = Store::open(db_path.to_str().unwrap()).unwrap();
    let qnames = refreshed.node_signatures_by_file("lib.rs").unwrap();
    assert!(!qnames.contains_key("lib.rs::fn::stale"));
    assert!(qnames.contains_key("lib.rs::struct::Greeter"));
    assert!(qnames.contains_key("lib.rs::method::Greeter::greet"));
    assert!(refreshed.dangling_edges(20).unwrap().is_empty());
    assert!(
        refreshed
            .find_repo_id(repo_root.to_str().unwrap())
            .unwrap()
            .is_some(),
        "full build must register repo root in repos table"
    );
}

#[test]
fn parser_key_drift_reparses_only_affected_language() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(repo_root.join("b.go"), "package main\n\nfunc B() {}\n").unwrap();
    git(repo_root, &["add", "a.rs", "b.go"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let utf8_root = Utf8Path::from_path(repo_root).unwrap();
    let first = build_graph(
        utf8_root,
        db_path.to_str().unwrap(),
        &BuildOptions::default(),
    )
    .unwrap();
    assert_eq!(first.parsed, 2, "first build parses every tracked file");

    let source_repo_id = atlas_repo::stable_repo_id(utf8_root);
    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    store
        .set_file_parser_key_for_repo(&source_repo_id, "a.rs", "rust:r0:a0")
        .unwrap();
    drop(store);

    // Dry-run keeps the full-build wipe out of the way so hash+parser_key
    // reuse is observable without changing full-build semantics.
    let opts = BuildOptions {
        dry_run: true,
        ..BuildOptions::default()
    };
    let second = build_graph(utf8_root, db_path.to_str().unwrap(), &opts).unwrap();
    assert_eq!(
        second.skipped_unchanged, 1,
        "untouched language must reuse its stored row"
    );
    assert_eq!(
        second.parsed, 1,
        "only the language whose extractor key drifted must re-extract"
    );
}

#[test]
fn build_backup_failure_aborts_before_graph_write_and_no_backup_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(repo_root, &["add", "a.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let utf8_root = Utf8Path::from_path(repo_root).unwrap();
    build_graph(
        utf8_root,
        db_path.to_str().unwrap(),
        &BuildOptions::default(),
    )
    .unwrap();

    let backups = repo_root.join("backups");
    if backups.is_dir() {
        std::fs::remove_dir_all(&backups).unwrap();
    }
    std::fs::write(&backups, b"not a directory").unwrap();

    let error = build_graph(
        utf8_root,
        db_path.to_str().unwrap(),
        &BuildOptions::default(),
    )
    .expect_err("backup failure must abort the build");
    assert!(
        format!("{error:#}").to_ascii_lowercase().contains("backup"),
        "error must name the backup step: {error:#}"
    );
    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    assert!(
        !store.node_signatures_by_file("a.rs").unwrap().is_empty(),
        "backup must run before the first graph write"
    );
    drop(store);

    std::fs::remove_file(&backups).unwrap();
    let opts = BuildOptions {
        backup: crate::backup::BackupPolicy::disabled(),
        progress: None,
        ..BuildOptions::default()
    };
    build_graph(utf8_root, db_path.to_str().unwrap(), &opts)
        .expect("--no-backup must let the build proceed");
    assert!(
        !backups.exists(),
        "disabled backup policy must not create a backup directory"
    );
}

#[test]
fn build_graph_marks_partial_when_max_files_per_run_hit() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(repo_root.join("b.rs"), "pub fn b() {}\n").unwrap();
    git(repo_root, &["add", "a.rs", "b.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let budget = BuildRunBudget {
        max_files_per_run: 1,
        max_parse_failure_ratio_bps: 10_000,
        ..BuildRunBudget::default()
    };
    let db_path = repo_root.join("worldtree.db");

    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget,
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    assert_eq!(summary.budget.budget_status, BudgetStatus::PartialResult);
    assert_eq!(summary.budget_counters.files_accepted, 1);
    assert_eq!(
        summary.budget_counters.budget_stop_reason.as_deref(),
        Some("max_files_per_run")
    );
    assert_eq!(summary.parsed, 1);
}

#[test]
fn build_graph_marks_partial_when_total_byte_budget_hit() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn a() { let _x = 1; }\n").unwrap();
    std::fs::write(repo_root.join("b.rs"), "pub fn b() { let _y = 2; }\n").unwrap();
    git(repo_root, &["add", "a.rs", "b.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let first_size = std::fs::metadata(repo_root.join("a.rs")).unwrap().len();
    let budget = BuildRunBudget {
        max_total_bytes_per_run: first_size,
        max_parse_failure_ratio_bps: 10_000,
        ..BuildRunBudget::default()
    };
    let db_path = repo_root.join("worldtree.db");

    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget,
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    assert_eq!(summary.budget.budget_status, BudgetStatus::PartialResult);
    assert_eq!(summary.budget_counters.files_accepted, 1);
    assert_eq!(summary.budget_counters.files_skipped_by_byte_budget, 1);
    assert_eq!(summary.budget_counters.bytes_accepted, first_size);
    assert_eq!(
        summary.budget_counters.budget_stop_reason.as_deref(),
        Some("max_total_bytes_per_run")
    );
}

// --- parallel parse → sequential write boundary --------------------------
//
// Verifies that the full build pipeline collects all parallel parse results
// before writing anything to the store.  A batch_size of 1 forces the
// Rayon closure to run once per file; all resulting `ParsedFile` values are
// collected into `results` before the sequential store write phase begins.
// Every parsed function node must appear in the store after the build
// completes, regardless of which Rayon thread produced it.
#[test]
fn build_parallel_parse_completes_before_store_write() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();

    git(repo_root, &["init", "--quiet"]);
    std::fs::write(repo_root.join("a.rs"), "pub fn alpha() {}\n").unwrap();
    std::fs::write(repo_root.join("b.rs"), "pub fn beta() {}\n").unwrap();
    std::fs::write(repo_root.join("c.rs"), "pub fn gamma() {}\n").unwrap();
    git(repo_root, &["add", "a.rs", "b.rs", "c.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        // batch_size=1 forces one file per Rayon batch; all results must
        // be collected before the sequential write phase processes them.
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 1,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    assert_eq!(summary.parsed, 3, "all three files must be parsed");

    // Every function from every parallel-parsed file must land in the store.
    // If any write phase ran before parse collection finished, nodes from
    // later batches would be missing.
    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    assert!(
        store
            .node_signatures_by_file("a.rs")
            .unwrap()
            .contains_key("a.rs::fn::alpha"),
        "a.rs::fn::alpha must be in the store"
    );
    assert!(
        store
            .node_signatures_by_file("b.rs")
            .unwrap()
            .contains_key("b.rs::fn::beta"),
        "b.rs::fn::beta must be in the store"
    );
    assert!(
        store
            .node_signatures_by_file("c.rs")
            .unwrap()
            .contains_key("c.rs::fn::gamma"),
        "c.rs::fn::gamma must be in the store"
    );
}

#[test]
fn build_summary_marks_degraded_for_chunk_failures() {
    let summary = BuildSummary {
        chunk_upsert_failures: 1,
        ..BuildSummary::default()
    };

    assert!(summary.is_degraded());
}

#[test]
fn build_graph_namespaces_qualified_name_collisions_across_repos() {
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let repo_a = root_a.path();
    let repo_b = root_b.path();

    git(repo_a, &["init", "--quiet"]);
    git(repo_b, &["init", "--quiet"]);
    std::fs::create_dir_all(repo_a.join("src")).unwrap();
    std::fs::create_dir_all(repo_b.join("src")).unwrap();
    std::fs::write(repo_a.join("src/lib.rs"), "pub fn helper() {}\n").unwrap();
    std::fs::write(repo_b.join("src/lib.rs"), "pub fn helper() {}\n").unwrap();
    git(repo_a, &["add", "."]);
    git(repo_b, &["add", "."]);
    git(repo_a, &["commit", "--quiet", "-m", "repo a"]);
    git(repo_b, &["commit", "--quiet", "-m", "repo b"]);

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("worldtree.db");
    let repo_a_root =
        atlas_repo::canonical_filesystem_path(Utf8Path::from_path(repo_a).unwrap()).unwrap();
    let repo_b_root =
        atlas_repo::canonical_filesystem_path(Utf8Path::from_path(repo_b).unwrap()).unwrap();
    let repo_a_id = atlas_repo::stable_repo_id(repo_a_root.as_path());
    let repo_b_id = atlas_repo::stable_repo_id(repo_b_root.as_path());

    build_graph(
        Utf8Path::from_path(repo_a).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: Some(repo_a_id.clone()),
            namespace_qualified_names: true,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();
    build_graph(
        Utf8Path::from_path(repo_b).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: Some(repo_b_id.clone()),
            namespace_qualified_names: true,
            external_parsers: vec![],
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();

    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    let node_a = store
        .node_by_qname(&format!("repo::{repo_a_id}::src/lib.rs::fn::helper"))
        .unwrap()
        .expect("repo a node");
    let node_b = store
        .node_by_qname(&format!("repo::{repo_b_id}::src/lib.rs::fn::helper"))
        .unwrap()
        .expect("repo b node");

    assert_eq!(node_a.file_path, "src/lib.rs");
    assert_eq!(node_b.file_path, "src/lib.rs");
    assert_eq!(
        node_a.repo_provenance.as_ref().map(|p| p.repo_id.as_str()),
        Some(repo_a_id.as_str())
    );
    assert_eq!(
        node_b.repo_provenance.as_ref().map(|p| p.repo_id.as_str()),
        Some(repo_b_id.as_str())
    );
    assert!(node_a.extra_json.get("repo_id").is_none());
    assert!(node_b.extra_json.get("repo_id").is_none());
    assert_ne!(node_a.qualified_name, node_b.qualified_name);
    assert!(
        store
            .file_hashes_for_repo(&repo_a_id)
            .unwrap()
            .contains_key("src/lib.rs"),
        "repo a file inventory must survive repo b build"
    );
    assert!(
        store
            .file_hashes_for_repo(&repo_b_id)
            .unwrap()
            .contains_key("src/lib.rs"),
        "repo b file inventory must coexist at same relative path"
    );
}

#[test]
fn build_graph_notifies_progress_events() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    git(repo_root, &["init", "--quiet"]);
    std::fs::write(
        repo_root.join("main.rs"),
        "pub fn hello() -> i32 {\n    42\n}\n",
    )
    .unwrap();
    git(repo_root, &["add", "main.rs"]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let db_path = repo_root.join("worldtree.db");
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let events_clone = std::sync::Arc::clone(&events);
    let callback: BuildProgressCallback = std::sync::Arc::new(move |event| {
        events_clone.lock().unwrap().push(event);
    });

    let _summary = build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: Vec::new(),
            extension_language: std::collections::BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: Some(callback),
        },
    )
    .unwrap();

    let recorded = events.lock().unwrap();
    assert!(recorded.contains(&BuildProgressEvent::ScanStarted));
    assert!(recorded.iter().any(
        |e| matches!(e, BuildProgressEvent::ScanCompleted { total_files } if *total_files >= 1)
    ));
    assert!(recorded.iter().any(
        |e| matches!(e, BuildProgressEvent::ParseStarted { total_files } if *total_files >= 1)
    ));
    assert!(recorded.iter().any(|e| matches!(e, BuildProgressEvent::BatchCompleted { total_parsed, .. } if *total_parsed >= 1)));
    assert!(recorded.iter().any(|e| matches!(
        e,
        BuildProgressEvent::PostProcessStarted {
            phase: "import_edges"
        }
    )));
    assert!(recorded.contains(&BuildProgressEvent::Finished));
}

#[test]
fn parallel_call_reconcile_is_deterministic_across_repeated_builds() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    git(repo_root, &["init", "--quiet"]);
    std::fs::write(
        repo_root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo_root.join("src")).unwrap();
    std::fs::write(
        repo_root.join("src/lib.rs"),
        "pub mod helper;\npub mod caller;\n",
    )
    .unwrap();
    std::fs::write(
        repo_root.join("src/helper.rs"),
        "pub fn compute_value(x: i32) -> i32 { x + 1 }\n",
    )
    .unwrap();
    std::fs::write(
        repo_root.join("src/caller.rs"),
        "use crate::helper::compute_value;\npub fn run() -> i32 { compute_value(41) }\n",
    )
    .unwrap();
    git(repo_root, &["add", "."]);
    git(repo_root, &["commit", "--quiet", "-m", "init"]);

    let utf8_root = Utf8Path::from_path(repo_root).unwrap();
    let repo_id = atlas_repo::stable_repo_id(utf8_root);

    let snapshot_edges = |db_name: &str| {
        let db_path = repo_root.join(db_name);
        let summary = build_graph(
            utf8_root,
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                backup: crate::backup::BackupPolicy::disabled(),
                ..BuildOptions::default()
            },
        )
        .unwrap();
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let mut edges: Vec<(String, String, String, Option<String>)> = store
            .all_edges_by_file_for_repo(&repo_id)
            .unwrap()
            .into_values()
            .flatten()
            .map(|e| (e.file_path, e.source_qn, e.target_qn, e.confidence_tier))
            .collect();
        edges.sort();
        (edges, summary.reachability)
    };

    let (edges_a, reach_a) = snapshot_edges("a.db");
    let (edges_b, reach_b) = snapshot_edges("b.db");
    assert_eq!(edges_a, edges_b);
    assert_eq!(reach_a, reach_b);
    assert!(edges_a.iter().any(|(_, src, dst, _)| {
        src == "src/caller.rs::fn::run" && dst == "src/helper.rs::fn::compute_value"
    }));
}
