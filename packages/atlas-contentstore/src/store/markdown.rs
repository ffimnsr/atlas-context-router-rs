//! M4 — markdown truth files for saved context artifacts.
//!
//! Durable artifacts live in `.atlas/artifacts/<source_id>.md` and are
//! committed to the repository. Session/runtime artifacts (hook events, hook
//! handoffs, review context, command output, MCP artifacts, ...) live in the
//! local-only `.atlas/session_artifacts/<source_id>.md` so they never enter
//! git history. `context.db` keeps only derived chunk/FTS/vocabulary indexes
//! rebuilt from both directories.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use atlas_core::{AtlasError, Result};
use atlas_store_markdown::slug::slugify;
use atlas_store_markdown::{Frontmatter, MarkdownRecord, MarkdownStore, Value};

use crate::store::SourceMeta;

/// Durable, committed artifact truth directory.
pub(super) const ARTIFACTS_DIR: &str = "artifacts";
/// Local-only artifact truth directory for session/runtime payloads.
pub(super) const SESSION_ARTIFACTS_DIR: &str = "session_artifacts";

/// Source types produced by Atlas session/runtime flows. These payloads are
/// local-only and are stored under `.atlas/session_artifacts/`, which is not
/// committed to the repository.
pub const SESSION_ARTIFACT_SOURCE_TYPES: &[&str] = &[
    "review_context",
    "explain_change",
    "impact_result",
    "command_output",
    "bridge_artifact",
    "hook_event",
    "hook_handoff",
    "mcp_artifact",
    "test",
    "reasoning_result",
    "file_read",
    "file_write",
];

/// Whether `source_type` identifies a session/runtime artifact.
pub fn is_session_artifact_source_type(source_type: &str) -> bool {
    SESSION_ARTIFACT_SOURCE_TYPES.contains(&source_type)
}

fn artifact_dir(source_type: &str) -> &'static str {
    if is_session_artifact_source_type(source_type) {
        SESSION_ARTIFACTS_DIR
    } else {
        ARTIFACTS_DIR
    }
}

fn artifact_path(source_id: &str, source_type: &str) -> PathBuf {
    let name = slugify(source_id);
    Path::new(artifact_dir(source_type)).join(format!("{name}.md"))
}

/// Write the artifact truth file. The body is the verbatim payload; frontmatter
/// carries retrieval metadata needed to rebuild the derived index.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_artifact(
    store: &MarkdownStore,
    meta: &SourceMeta,
    raw_text: &str,
    content_type: &str,
    created_at: &str,
    repo_fingerprints: &[String],
) -> Result<()> {
    let mut frontmatter = Frontmatter::new();
    frontmatter.set("id", Value::str(meta.id.clone()));
    frontmatter.set("label", Value::str(meta.label.clone()));
    frontmatter.set("source_type", Value::str(meta.source_type.clone()));
    frontmatter.set(
        "session_id",
        meta.session_id.clone().map_or(Value::Null, Value::str),
    );
    frontmatter.set(
        "agent_id",
        meta.agent_id.clone().map_or(Value::Null, Value::str),
    );
    frontmatter.set("content_type", Value::str(content_type));
    frontmatter.set("identity_kind", Value::str(meta.identity_kind.clone()));
    frontmatter.set("identity_value", Value::str(meta.identity_value.clone()));
    // Absolute roots are local-only. Durable truth files carry the portable
    // fingerprint instead; the local content store keeps roots for display
    // and exact-root fallback without committing the workspace layout.
    frontmatter.set(
        "repo_fingerprints",
        Value::list(repo_fingerprints.iter().cloned().map(Value::Str)),
    );
    frontmatter.set("created_at", Value::str(created_at));
    let record = MarkdownRecord::new(frontmatter, raw_text);
    let relative = artifact_path(&meta.id, &meta.source_type);
    store
        .with_writer_lock("artifacts", || store.write_record(&relative, &record))
        .map_err(|error| AtlasError::Other(format!("artifact markdown: {error}")))
}

/// Remove one artifact truth file from either artifact directory.
///
/// The caller only knows the source id, so both locations are probed. Missing
/// files are not an error.
pub(super) fn delete_artifact(store: &MarkdownStore, source_id: &str) -> Result<()> {
    let name = slugify(source_id);
    for dir in [ARTIFACTS_DIR, SESSION_ARTIFACTS_DIR] {
        let relative = Path::new(dir).join(format!("{name}.md"));
        store
            .delete_record(&relative)
            .map_err(|error| AtlasError::Other(format!("delete artifact markdown: {error}")))?;
    }
    Ok(())
}

/// Metadata reconstructed from one artifact file.
pub(super) struct ArtifactFile {
    pub source_id: String,
    pub label: String,
    pub source_type: String,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub content_type: String,
    pub identity_kind: String,
    pub identity_value: String,
    /// Legacy absolute roots. Read for migration only; never written back.
    pub repo_roots: Vec<String>,
    pub repo_ids: Vec<String>,
    pub repo_fingerprints: Vec<String>,
    /// Whether the truth file declared `repo_fingerprints` at all. Legacy files
    /// (field absent) still carry `repo_roots`; new files always declare the
    /// field and omit roots.
    pub has_repo_fingerprints: bool,
    /// Original artifact creation timestamp, preserved across rebuilds.
    pub created_at: Option<String>,
    pub body: String,
}

/// Read every artifact markdown file in the workspace.
///
/// Legacy session artifacts that still live in the committed directory are
/// relocated first so a rebuild never re-commits them and never sees two
/// copies of one source id.
pub(super) fn read_all(store: &MarkdownStore) -> Result<Vec<ArtifactFile>> {
    relocate_session_artifacts(store)?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for dir in [ARTIFACTS_DIR, SESSION_ARTIFACTS_DIR] {
        for relative in store
            .list_markdown(Path::new(dir))
            .map_err(|error| AtlasError::Other(format!("list artifacts: {error}")))?
        {
            let record = store.read_record(&relative).map_err(|error| {
                AtlasError::Other(format!("read {}: {error}", relative.display()))
            })?;
            let frontmatter = record.frontmatter;
            let source_id = frontmatter.get_str("id").unwrap_or_default().to_owned();
            if source_id.is_empty() || !seen.insert(source_id.clone()) {
                continue;
            }
            let strings = |field: &str| -> Vec<String> {
                frontmatter
                    .get_list(field)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            };
            let has_repo_fingerprints = frontmatter.get_list("repo_fingerprints").is_some();
            out.push(ArtifactFile {
                source_id,
                label: frontmatter.get_str("label").unwrap_or_default().to_owned(),
                source_type: frontmatter
                    .get_str("source_type")
                    .unwrap_or("mcp_artifact")
                    .to_owned(),
                session_id: frontmatter.get_str("session_id").map(str::to_owned),
                agent_id: frontmatter.get_str("agent_id").map(str::to_owned),
                content_type: frontmatter
                    .get_str("content_type")
                    .unwrap_or("text/plain")
                    .to_owned(),
                identity_kind: frontmatter
                    .get_str("identity_kind")
                    .unwrap_or("source_id")
                    .to_owned(),
                identity_value: frontmatter
                    .get_str("identity_value")
                    .unwrap_or_default()
                    .to_owned(),
                repo_roots: strings("repo_roots"),
                repo_ids: strings("repo_ids"),
                repo_fingerprints: strings("repo_fingerprints"),
                has_repo_fingerprints,
                created_at: frontmatter.get_str("created_at").map(str::to_owned),
                body: record.body,
            });
        }
    }
    Ok(out)
}

/// Count artifact truth files without reading their bodies.
pub(super) fn count_artifacts(store: &MarkdownStore) -> Result<usize> {
    relocate_session_artifacts(store)?;
    let mut count = 0usize;
    for dir in [ARTIFACTS_DIR, SESSION_ARTIFACTS_DIR] {
        count += store
            .list_markdown(Path::new(dir))
            .map_err(|error| AtlasError::Other(format!("list artifacts: {error}")))?
            .len();
    }
    Ok(count)
}

/// Move session/runtime artifacts out of the committed artifacts directory.
///
/// Returns the number of files relocated. Idempotent: durable source types are
/// left untouched. When the session copy already exists it wins and only the
/// stale committed copy is removed.
pub(super) fn relocate_session_artifacts(store: &MarkdownStore) -> Result<usize> {
    store
        .with_writer_lock("artifacts", || {
            let mut moved = 0usize;
            for relative in store.list_markdown(Path::new(ARTIFACTS_DIR))? {
                let frontmatter = match store.read_frontmatter(&relative) {
                    Ok(frontmatter) => frontmatter,
                    Err(_) => continue,
                };
                let Some(source_type) = frontmatter.get_str("source_type") else {
                    continue;
                };
                if !is_session_artifact_source_type(source_type) {
                    continue;
                }
                let Some(source_id) = frontmatter.get_str("id") else {
                    continue;
                };
                let target = artifact_path(source_id, source_type);
                if target == relative {
                    continue;
                }
                if !store.absolute(&target).exists() {
                    let record = store.read_record(&relative)?;
                    store.write_record(&target, &record)?;
                }
                store.delete_record(&relative)?;
                moved += 1;
            }
            Ok(moved)
        })
        .map_err(|error| AtlasError::Other(format!("relocate session artifacts: {error}")))
}

impl ArtifactFile {
    /// Rebuild indexing metadata from the truth file.
    pub(super) fn to_meta(&self) -> SourceMeta {
        SourceMeta {
            id: self.source_id.clone(),
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            source_type: self.source_type.clone(),
            label: self.label.clone(),
            repo_root: self.repo_roots.first().cloned(),
            repo_roots: self.repo_roots.clone(),
            repo_id: self.repo_ids.first().cloned(),
            repo_ids: self.repo_ids.clone(),
            identity_kind: self.identity_kind.clone(),
            identity_value: self.identity_value.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ContentStore, SourceMeta};
    use tempfile::TempDir;

    fn meta(id: &str, label: &str) -> SourceMeta {
        SourceMeta {
            id: id.to_owned(),
            session_id: Some("s1".to_owned()),
            agent_id: None,
            source_type: "mcp_artifact".to_owned(),
            label: label.to_owned(),
            repo_root: Some("/repo".to_owned()),
            repo_roots: vec!["/repo".to_owned()],
            repo_id: None,
            repo_ids: Vec::new(),
            identity_kind: "source_id".to_owned(),
            identity_value: id.to_owned(),
        }
    }

    fn open_store(dir: &TempDir) -> ContentStore {
        std::fs::create_dir_all(dir.path().join(".atlas")).unwrap();
        let path = dir.path().join(".atlas").join("context.db");
        ContentStore::open(path.to_str().unwrap()).unwrap()
    }

    #[test]
    fn index_artifact_writes_markdown_and_delete_removes_it() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        store
            .index_artifact(
                meta("src-1", "label: with colon"),
                "hello world",
                "text/plain",
            )
            .unwrap();

        let relative = artifact_path("src-1", "mcp_artifact");
        assert_eq!(
            relative,
            Path::new(SESSION_ARTIFACTS_DIR).join("src-1.md"),
            "session artifacts must not land in the committed directory"
        );
        let path = store.markdown.absolute(&relative);
        assert!(path.exists());
        let record = store.markdown.read_record(&relative).unwrap();
        assert_eq!(
            record.frontmatter.get_str("label"),
            Some("label: with colon")
        );
        assert_eq!(record.body, "hello world");

        store.delete_source("src-1").unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn rebuild_reproduces_chunk_boundaries_and_search() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        let body = "alpha paragraph\n\nbeta paragraph with more words\n";
        store
            .index_artifact(meta("src-2", "rebuild"), body, "text/plain")
            .unwrap();
        let before = store.get_chunks("src-2").unwrap();
        let hits_before = store.search("beta", &Default::default()).unwrap();

        store
            .conn
            .execute_batch(
                "DELETE FROM chunks_fts; DELETE FROM chunks_trigram; DELETE FROM chunks; DELETE FROM sources;",
            )
            .unwrap();
        assert!(store.get_chunks("src-2").unwrap().is_empty());

        let indexed = store.rebuild_from_markdown(true).unwrap();
        assert_eq!(indexed, 1);
        let after = store.get_chunks("src-2").unwrap();
        assert_eq!(
            before
                .iter()
                .map(|chunk| chunk.content.as_str())
                .collect::<Vec<_>>(),
            after
                .iter()
                .map(|chunk| chunk.content.as_str())
                .collect::<Vec<_>>()
        );
        let hits_after = store.search("beta", &Default::default()).unwrap();
        assert_eq!(hits_before.len(), hits_after.len());
    }

    #[test]
    fn rebuild_prunes_sources_whose_markdown_file_was_deleted() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        store
            .index_artifact(meta("src-prune", "prune"), "content to find", "text/plain")
            .unwrap();
        assert!(store.get_source("src-prune").unwrap().is_some());

        std::fs::remove_file(
            store
                .markdown
                .absolute(&artifact_path("src-prune", "mcp_artifact")),
        )
        .unwrap();
        store.rebuild_from_markdown(false).unwrap();

        assert!(
            store.get_source("src-prune").unwrap().is_none(),
            "incremental rebuild must prune rows without truth files"
        );
        assert!(
            store
                .search("content", &Default::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn artifact_body_round_trips_crlf_and_bom() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        let body = "\u{feff}line one\r\nline two\r\nno trailing newline";
        store
            .index_artifact(meta("src-3", "edge"), body, "text/plain")
            .unwrap();
        let record = store
            .markdown
            .read_record(&artifact_path("src-3", "mcp_artifact"))
            .unwrap();
        assert_eq!(record.body, body);
    }

    #[test]
    fn durable_and_session_source_types_route_to_separate_directories() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        let mut durable = meta("src-durable", "plan");
        durable.source_type = "plan".to_owned();
        store
            .index_artifact(durable, "plan body", "text/markdown")
            .unwrap();
        store
            .index_artifact(meta("src-session", "hook"), "hook body", "application/json")
            .unwrap();

        let durable_path = store
            .markdown
            .absolute(&Path::new(ARTIFACTS_DIR).join("src-durable.md"));
        let session_path = store
            .markdown
            .absolute(&Path::new(SESSION_ARTIFACTS_DIR).join("src-session.md"));
        assert!(durable_path.exists());
        assert!(session_path.exists());

        let read = read_all(&store.markdown).unwrap();
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn legacy_session_artifacts_relocate_out_of_the_committed_directory() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        // Simulate an artifact written before the storage split: a session
        // source type that still lives in the committed directory.
        let legacy = meta("src-legacy", "legacy hook");
        let mut frontmatter = Frontmatter::new();
        frontmatter.set("id", Value::str(legacy.id.clone()));
        frontmatter.set("label", Value::str(legacy.label.clone()));
        frontmatter.set("source_type", Value::str("hook_event"));
        frontmatter.set("identity_kind", Value::str("source_id"));
        frontmatter.set("identity_value", Value::str(legacy.identity_value.clone()));
        let record = MarkdownRecord::new(frontmatter, "legacy body");
        let committed = Path::new(ARTIFACTS_DIR).join("src-legacy.md");
        store.markdown.write_record(&committed, &record).unwrap();

        let read = read_all(&store.markdown).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].source_id, "src-legacy");
        assert_eq!(read[0].body, "legacy body");
        assert!(!store.markdown.absolute(&committed).exists());
        assert!(
            store
                .markdown
                .absolute(&Path::new(SESSION_ARTIFACTS_DIR).join("src-legacy.md"))
                .exists()
        );
    }

    #[test]
    fn relocation_keeps_durable_artifacts_in_place() {
        let dir = TempDir::new().unwrap();
        let mut store = open_store(&dir);
        let mut durable = meta("src-plan", "plan");
        durable.source_type = "decision".to_owned();
        store
            .index_artifact(durable, "decision body", "text/markdown")
            .unwrap();
        let committed = Path::new(ARTIFACTS_DIR).join("src-plan.md");

        assert_eq!(relocate_session_artifacts(&store.markdown).unwrap(), 0);
        assert!(store.markdown.absolute(&committed).exists());
    }
}
