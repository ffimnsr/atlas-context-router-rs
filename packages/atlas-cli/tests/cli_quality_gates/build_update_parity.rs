use super::*;

fn atlas_json(repo_root: &Path, args: &[&str]) -> Value {
    let output = run_atlas(repo_root, args);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON from atlas {:?}: {err}\nstdout:\n{}",
            args,
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn atlas_text(repo_root: &Path, args: &[&str]) -> String {
    let output = run_atlas(repo_root, args);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn build_and_update_outputs_preserve_coverage_recovery_and_noop_parity() {
    let repo = setup_repo(&[
        ("src/lib.rs", "pub fn alpha() -> i32 { 1 }\n"),
        ("notes.txt", "plain notes\n"),
        ("schema.sql", "SELECT 1;\n"),
        ("LICENSE", "MIT\n"),
    ]);
    fs::write(repo.path().join("blob.bin"), [0u8, 1, 2, 3]).expect("write binary fixture");
    run_command(repo.path(), "git", &["add", "blob.bin"]);
    run_command(
        repo.path(),
        "git",
        &["commit", "--quiet", "-m", "add binary"],
    );

    let build_json = atlas_json(repo.path(), &["--json", "build", "--no-backup"]);
    assert_eq!(build_json["command"], "build");
    let build_data = &build_json["data"];
    assert_eq!(build_data["ok"], true);
    assert_eq!(build_data["recovery_mode"], "auto_quarantine_and_rebuild");
    assert_eq!(build_data["rebuild_result"], "not_needed");
    assert_eq!(build_data["rebuild_strategy"], "full_rebuild_from_source");

    // Verify single-pass build coverage matches standalone `measure_coverage` byte-for-byte.
    // Resolve the fixture root the same way `resolve_repo` does so macOS tempdir
    // symlinks (`/var` -> `/private/var`) do not split the stable repo identity.
    let repo_root_path = canonical_path(repo.path());
    let repo_root = camino::Utf8Path::from_path(&repo_root_path).expect("utf8 repo root");
    let db_path = repo_root_path.join(".atlas/worldtree.db");
    let store = Store::open(db_path.to_str().unwrap()).expect("open graph db");
    let source_repo_id = atlas_repo::stable_repo_id(repo_root);
    let registry = atlas_parser::ParserRegistry::with_defaults();
    let expected_cov = atlas_engine::coverage::measure_coverage(
        repo_root,
        &registry,
        &store,
        &source_repo_id,
    )
    .expect("measure coverage");
    assert_eq!(
        build_data["files_scanned"].as_u64(),
        Some(expected_cov.files_scanned as u64)
    );
    assert_eq!(
        build_data["files_represented"].as_u64(),
        Some(expected_cov.files_represented as u64)
    );
    assert_eq!(
        build_data["unclassified_top_extensions"],
        serde_json::to_value(&expected_cov.unclassified_top_extensions).unwrap()
    );

    // Recovery metadata persisted on the reused connection.
    let status = store
        .get_build_status(repo_root.as_str())
        .expect("read build status")
        .expect("build status row");
    assert_eq!(
        status.recovery_mode.as_deref(),
        Some("auto_quarantine_and_rebuild")
    );
    drop(store);

    // Text output preserves the exact Coverage line.
    let build_text = atlas_text(repo.path(), &["build", "--no-backup"]);
    assert!(
        build_text.contains(&format!(
            "{}/{} tracked files represented",
            expected_cov.files_represented, expected_cov.files_scanned
        )),
        "expected coverage line in build text output:\n{build_text}"
    );

    // 0-file no-op update preserves exact coverage fields and recovery metadata.
    let noop_json = atlas_json(repo.path(), &["--json", "update", "--no-backup"]);
    assert_eq!(noop_json["command"], "update");
    let noop_data = &noop_json["data"];
    assert_eq!(noop_data["ok"], true);
    assert_eq!(noop_data["parsed"], 0);
    assert_eq!(noop_data["deleted"], 0);
    assert_eq!(noop_data["renamed"], 0);
    assert_eq!(noop_data["recovery_mode"], "auto_quarantine_and_rebuild");
    assert_eq!(noop_data["rebuild_result"], "not_needed");
    assert_eq!(noop_data["rebuild_strategy"], "incremental_update");
    assert_eq!(noop_data["files_scanned"], build_data["files_scanned"]);
    assert_eq!(
        noop_data["files_represented"],
        build_data["files_represented"]
    );
    assert_eq!(
        noop_data["unclassified_top_extensions"],
        build_data["unclassified_top_extensions"]
    );

    let noop_text = atlas_text(repo.path(), &["update", "--no-backup"]);
    assert!(
        noop_text.contains(&format!(
            "{}/{} tracked files represented",
            expected_cov.files_represented, expected_cov.files_scanned
        )),
        "expected coverage line in no-op update text output:\n{noop_text}"
    );

    // Modify-only update reuses cached coverage and preserves byte-identical fields.
    fs::write(
        repo.path().join("src/lib.rs"),
        "pub fn alpha() -> i32 { 2 }\n",
    )
    .expect("modify src/lib.rs");
    let mod_json = atlas_json(
        repo.path(),
        &["--json", "update", "--files", "src/lib.rs", "--no-backup"],
    );
    let mod_data = &mod_json["data"];
    assert_eq!(mod_data["ok"], true);
    assert_eq!(mod_data["parsed"], 1);
    assert_eq!(mod_data["files_scanned"], build_data["files_scanned"]);
    assert_eq!(
        mod_data["files_represented"],
        build_data["files_represented"]
    );
    assert_eq!(
        mod_data["unclassified_top_extensions"],
        build_data["unclassified_top_extensions"]
    );

    // Adding a tracked unsupported file invalidates the coverage cache on update.
    fs::write(repo.path().join("extra.sql"), "SELECT 2;\n").expect("add extra.sql");
    run_command(repo.path(), "git", &["add", "src/lib.rs", "extra.sql"]);
    run_command(
        repo.path(),
        "git",
        &["commit", "--quiet", "-m", "add extra.sql"],
    );
    let add_json = atlas_json(repo.path(), &["--json", "update", "--no-backup"]);
    let add_data = &add_json["data"];
    assert_eq!(add_data["ok"], true);
    assert_eq!(
        add_data["files_scanned"].as_u64(),
        Some((expected_cov.files_scanned + 1) as u64)
    );
    assert!(
        add_data["unclassified_top_extensions"]
            .as_array()
            .expect("unclassified array")
            .iter()
            .any(|pair| pair[0] == ".sql" && pair[1] == 2),
        "expected .sql count to refresh to 2, got {}",
        add_data["unclassified_top_extensions"]
    );

    // Update WITH backup still verifies and creates backup file on disk.
    let bk_json = atlas_json(repo.path(), &["--json", "update", "--files", "src/lib.rs"]);
    let bk_data = &bk_json["data"];
    assert_eq!(bk_data["ok"], true);
    assert_eq!(bk_data["backup"]["quick_check_ok"], true);
    let bk_path = bk_data["backup"]["path"].as_str().expect("backup path");
    assert!(Path::new(bk_path).exists(), "backup file must exist");
}
