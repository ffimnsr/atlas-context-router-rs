use super::*;
use crate::store::{ContentStore, IndexingStats, SearchFilters, SourceMeta};
use atlas_repo::{
    RepoRegistration, RepoRegistry, RepoRelationship, RepoRelationshipKind, TrustState,
    VcsMetadata, stable_repo_fingerprint, stable_repo_id,
};
use camino::{Utf8Path, Utf8PathBuf};
use tempfile::TempDir;

const REMOTE: &str = "git@example.com:acme/ee.git";
const OLD_ROOT: &str = "/home/pastel/Projects/ee";
const NEW_ROOT: &str = "/Users/pastel/Projects/ee";

fn registration(root: &str, remote_url: Option<&str>) -> RepoRegistration {
    let root = Utf8PathBuf::from(root);
    RepoRegistration {
        repo_id: stable_repo_id(root.as_path()),
        root,
        display_alias: ".".to_owned(),
        vcs: VcsMetadata {
            head: None,
            default_branch: None,
            remote_url: remote_url.map(str::to_owned),
        },
        relationship: RepoRelationship {
            kind: RepoRelationshipKind::Root,
            parent_repo_id: None,
            parent_path: None,
        },
        trust_state: TrustState::Trusted,
        enabled: true,
        include_globs: None,
        exclude_globs: None,
        dependencies: Vec::new(),
    }
}

fn write_registry(dir: &std::path::Path, roots: &[&str]) {
    let repo_root = Utf8Path::new(dir.to_str().unwrap());
    let mut registry = RepoRegistry::new(stable_repo_id(repo_root));
    for root in roots {
        registry.upsert(registration(root, Some(REMOTE)));
    }
    registry.save(repo_root).unwrap();
}

fn open_db(dir: &TempDir) -> ContentStore {
    std::fs::create_dir_all(dir.path().join(".atlas")).unwrap();
    let path = dir.path().join(".atlas").join("context.db");
    ContentStore::open(path.to_str().unwrap()).unwrap()
}

fn repo_meta(id: &str, root: &str) -> SourceMeta {
    let mut meta = meta(id);
    meta.repo_root = Some(root.to_owned());
    meta.repo_roots = vec![root.to_owned()];
    meta
}

#[test]
fn scoped_search_survives_registered_repo_move() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[OLD_ROOT]);

    let db_path = dir.path().join(".atlas").join("context.db");
    {
        let mut store = ContentStore::open(db_path.to_str().unwrap()).unwrap();
        store
            .index_artifact(
                repo_meta("src-move", OLD_ROOT),
                "portable move token",
                "text/plain",
            )
            .unwrap();

        let saved = store.get_source("src-move").unwrap().unwrap();
        let portable = stable_repo_fingerprint(Utf8Path::new(NEW_ROOT), Some(REMOTE));
        assert!(
            saved.repo_fingerprints.contains(&portable),
            "save must persist the remote-derived fingerprint, got {:?}",
            saved.repo_fingerprints
        );
    }

    // Simulate the move: the registry now describes the new root with the same
    // remote. The derived index and markdown truth are untouched.
    write_registry(dir.path(), &[NEW_ROOT]);
    let store = ContentStore::open(db_path.to_str().unwrap()).unwrap();

    let moved = store
        .search_with_fallback(
            "portable",
            &SearchFilters {
                repo_roots: vec![NEW_ROOT.to_owned()],
                ..SearchFilters::default()
            },
        )
        .unwrap();
    assert!(
        moved.iter().any(|chunk| chunk.source_id == "src-move"),
        "artifact must be visible from the moved root via its fingerprint"
    );

    let unrelated = store
        .search_with_fallback(
            "portable",
            &SearchFilters {
                repo_roots: vec!["/some/other/repo".to_owned()],
                ..SearchFilters::default()
            },
        )
        .unwrap();
    assert!(unrelated.is_empty());
}

#[test]
fn legacy_rows_without_fingerprints_still_match_their_exact_root() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    store
        .index_artifact(
            repo_meta("src-legacy", OLD_ROOT),
            "legacy token",
            "text/plain",
        )
        .unwrap();
    // Simulate a row written before migration 013.
    store
        .conn
        .execute(
            "UPDATE sources SET repo_fingerprints_json = '[]' WHERE id = 'src-legacy'",
            [],
        )
        .unwrap();

    let exact = store
        .search_with_fallback(
            "legacy",
            &SearchFilters {
                repo_roots: vec![OLD_ROOT.to_owned()],
                ..SearchFilters::default()
            },
        )
        .unwrap();
    assert!(
        exact.iter().any(|chunk| chunk.source_id == "src-legacy"),
        "exact-root fallback must keep pre-fingerprint rows reachable"
    );
}

#[test]
fn rebuild_preserves_artifact_created_at_and_reports_stats() {
    let dir = TempDir::new().unwrap();
    let mut store = open_db(&dir);
    let created_at = "2020-01-02T03:04:05Z";
    store
        .index_artifact_with(
            repo_meta("src-created", NEW_ROOT),
            "alpha beta gamma",
            "text/plain",
            Some(created_at),
            &[],
        )
        .unwrap();

    let (indexed, stats) = store.rebuild_from_markdown_with_stats(true).unwrap();
    assert_eq!(indexed, 1);
    assert_eq!(stats.files_indexed, 1);
    assert!(stats.chunks_written >= 1);

    let row = store.get_source("src-created").unwrap().unwrap();
    assert_eq!(
        row.created_at, created_at,
        "rebuild must not stamp the artifact with the current time"
    );
    let artifacts = super::super::markdown::read_all(&store.markdown).unwrap();
    let artifact = artifacts
        .iter()
        .find(|artifact| artifact.source_id == "src-created")
        .expect("artifact truth file must exist");
    assert_eq!(artifact.created_at.as_deref(), Some(created_at));
}

#[test]
fn rebuild_adds_current_root_fingerprint_to_repaired_truth() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    let portable = stable_repo_fingerprint(Utf8Path::new(NEW_ROOT), Some(REMOTE));

    // A repaired truth file may still carry a fingerprint from the old root.
    store
        .index_artifact_with(
            repo_meta("src-repaired", NEW_ROOT),
            "repaired token",
            "text/plain",
            None,
            &["repo_fp_stale".to_owned()],
        )
        .unwrap();

    let row = store.get_source("src-repaired").unwrap().unwrap();
    assert!(row.repo_fingerprints.iter().any(|fp| fp == "repo_fp_stale"));
    assert!(
        row.repo_fingerprints.contains(&portable),
        "current root fingerprint must be added on top of stale truth: {:?}",
        row.repo_fingerprints
    );
}

#[test]
fn unportable_scope_reports_rows_without_reachable_anchor() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    store
        .index_artifact(repo_meta("src-old", OLD_ROOT), "old", "text/plain")
        .unwrap();
    store
        .index_artifact(repo_meta("src-new", NEW_ROOT), "new", "text/plain")
        .unwrap();

    // Synthetic artifacts with no repo scope are global by design.
    let mut global = meta("src-global");
    global.repo_root = None;
    global.repo_roots = Vec::new();
    store
        .index_artifact(global, "global", "text/plain")
        .unwrap();

    let (total, ids) = store.unportable_repo_scope_sources(NEW_ROOT, 10).unwrap();
    assert_eq!(
        total, 1,
        "only the unreachable legacy root must be reported"
    );
    assert_eq!(ids, vec!["src-old".to_owned()]);
}

#[test]
fn artifact_truth_omits_absolute_roots_and_keeps_fingerprints() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    store
        .index_artifact(repo_meta("src-private", NEW_ROOT), "private", "text/plain")
        .unwrap();

    let relative = std::path::Path::new("session_artifacts").join("src-private.md");
    let record = store.markdown.read_record(&relative).unwrap();
    assert!(
        record.frontmatter.get_list("repo_roots").is_none(),
        "durable truth must not store absolute roots"
    );
    assert!(
        record.frontmatter.get_list("repo_ids").is_none(),
        "path-derived repo ids are local-only"
    );
    assert!(
        record
            .frontmatter
            .get_list("repo_fingerprints")
            .is_some_and(|values| !values.is_empty()),
        "the portable fingerprint must be persisted"
    );
    let raw = std::fs::read_to_string(store.markdown.absolute(&relative)).unwrap();
    assert!(
        !raw.contains(NEW_ROOT),
        "the committed truth file must not expose the workspace layout"
    );
}

#[test]
fn rebuild_migrates_legacy_roots_out_of_truth_files() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    let legacy = format!(
        "---\nid: src-legacy\nlabel: legacy artifact\nsource_type: hook_event\nsession_id: null\nagent_id: null\ncontent_type: text/plain\nidentity_kind: artifact_label\nidentity_value: {OLD_ROOT}:legacy\nrepo_roots:\n  - {OLD_ROOT}\nrepo_ids: []\ncreated_at: 2020-01-01T00:00:00Z\n---\nlegacy body\n"
    );
    store
        .markdown
        .write_bytes(
            &std::path::Path::new("artifacts").join("src-legacy.md"),
            legacy.as_bytes(),
        )
        .unwrap();

    let (indexed, _) = store.rebuild_from_markdown_with_stats(false).unwrap();
    assert_eq!(indexed, 1);

    // The rebuild relocates the legacy session artifact out of the committed
    // directory before indexing it.
    assert!(
        !store
            .markdown
            .absolute(&std::path::Path::new("artifacts").join("src-legacy.md"))
            .exists(),
        "legacy session artifacts must move out of the committed directory"
    );
    let relative = std::path::Path::new("session_artifacts").join("src-legacy.md");
    let record = store.markdown.read_record(&relative).unwrap();
    assert!(record.frontmatter.get_list("repo_roots").is_none());
    assert!(
        record
            .frontmatter
            .get_list("repo_fingerprints")
            .is_some_and(|values| !values.is_empty())
    );
    let row = store.get_source("src-legacy").unwrap().unwrap();
    assert!(
        !row.repo_fingerprints.is_empty(),
        "legacy roots must be converted into a fingerprint on rebuild"
    );
}

#[test]
fn rebuild_resolves_local_scope_from_fingerprints_only() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[NEW_ROOT]);
    let mut store = open_db(&dir);
    store
        .index_artifact(repo_meta("src-scope", NEW_ROOT), "scope", "text/plain")
        .unwrap();
    // Simulate a truth file whose roots were already retired.
    store
        .conn
        .execute(
            "UPDATE sources SET repo_roots_json = '[]' WHERE id = 'src-scope'",
            [],
        )
        .unwrap();

    store.rebuild_from_markdown_with_stats(false).unwrap();
    let row = store.get_source("src-scope").unwrap().unwrap();
    assert_eq!(row.repo_roots, vec![NEW_ROOT.to_owned()]);
    assert_eq!(row.repo_root.as_deref(), Some(NEW_ROOT));
}

#[test]
fn status_lookup_falls_back_to_a_registered_alias() {
    let dir = TempDir::new().unwrap();
    write_registry(dir.path(), &[OLD_ROOT, NEW_ROOT]);
    let mut store = open_db(&dir);

    store.begin_indexing(OLD_ROOT, 3).unwrap();
    store
        .finish_indexing(
            OLD_ROOT,
            &IndexingStats {
                files_indexed: 3,
                chunks_written: 9,
                chunks_reused: 0,
            },
        )
        .unwrap();

    let status = store
        .get_index_status_for_repo(NEW_ROOT)
        .unwrap()
        .expect("alias status must resolve through the registry");
    assert_eq!(status.repo_root, OLD_ROOT);
    assert_eq!(status.files_indexed, 3);
}
