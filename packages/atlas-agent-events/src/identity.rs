//! Portable artifact identity seeds.
//!
//! Artifact `identity_value` feeds `source_id = sha256(kind \0 value \0 content)`.
//! Hook, handoff, and wake artifacts used to seed it with the absolute repo
//! root, so the same recurring label produced a different id after a checkout
//! move. This module prefers the registry's remote-derived repo fingerprint,
//! which is stable across machines and checkout paths, and falls back to the
//! normalized root only when no remote is registered.

use atlas_repo::{RepoRegistry, stable_repo_fingerprint, stable_repo_id};
use camino::Utf8Path;

/// Return the portable seed used to build artifact `identity_value`.
///
/// The seed is always a repo fingerprint, never a plaintext root. It is the
/// registered remote-derived fingerprint when one exists (portable across
/// machines), otherwise the path-derived fingerprint (stable at the same path,
/// but still only a hash). The workspace layout is never persisted.
pub(crate) fn portable_repo_seed(repo_root: &str) -> String {
    let root = Utf8Path::new(repo_root);
    let remote_url = RepoRegistry::load(root).ok().and_then(|registry| {
        let repo_id = stable_repo_id(root);
        registry
            .registrations
            .iter()
            .find(|registration| {
                registration.repo_id == repo_id || registration.root.as_path() == root
            })
            .and_then(|registration| registration.vcs.remote_url.clone())
    });

    match remote_url.filter(|remote_url| !remote_url.trim().is_empty()) {
        Some(remote_url) => stable_repo_fingerprint(root, Some(remote_url.as_str())),
        None => stable_repo_fingerprint(root, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_adapters::{ArtifactIdentity, generate_source_id};
    use atlas_contentstore::{ContentStore, SourceMeta};
    use atlas_repo::{
        RepoRegistration, RepoRelationship, RepoRelationshipKind, TrustState, VcsMetadata,
    };
    use camino::Utf8PathBuf;
    use tempfile::TempDir;

    const REMOTE: &str = "git@github.com:acme/portable.git";

    fn repo_with_registry(dir: &TempDir, remote_url: Option<&str>) -> String {
        let root = std::fs::canonicalize(dir.path()).expect("canonical temp path");
        let root = Utf8PathBuf::from_path_buf(root).expect("utf8 temp path");
        let mut registry = RepoRegistry::new(stable_repo_id(root.as_path()));
        registry.upsert(RepoRegistration {
            repo_id: stable_repo_id(root.as_path()),
            root: root.clone(),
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
        });
        std::fs::create_dir_all(root.join(".atlas")).expect("create atlas dir");
        registry.save(root.as_path()).expect("save registry");
        root.to_string()
    }

    fn source_meta(
        source_id: &str,
        repo_root: &str,
        identity: &ArtifactIdentity,
        label: &str,
    ) -> SourceMeta {
        SourceMeta {
            id: source_id.to_owned(),
            session_id: None,
            agent_id: None,
            source_type: "hook_handoff".to_owned(),
            label: label.to_owned(),
            repo_root: Some(repo_root.to_owned()),
            repo_roots: vec![repo_root.to_owned()],
            repo_id: None,
            repo_ids: Vec::new(),
            identity_kind: identity.kind_str().to_owned(),
            identity_value: identity.value().to_owned(),
        }
    }

    #[test]
    fn moved_checkout_keeps_one_source_id_for_the_same_label() {
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();
        let root_a = repo_with_registry(&dir_a, Some(REMOTE));
        let root_b = repo_with_registry(&dir_b, Some(REMOTE));
        assert_ne!(root_a, root_b);

        let seed_a = portable_repo_seed(&root_a);
        let seed_b = portable_repo_seed(&root_b);
        assert!(
            seed_a.starts_with("repo_fp_"),
            "expected a fingerprint seed, got {seed_a}"
        );
        assert_eq!(seed_a, seed_b);
        assert!(!seed_a.contains(&root_a));
        assert!(!seed_a.contains(&root_b));

        let label = "hook:mcp:stop:handoff";
        let content = "{\"hook_event\":\"stop\"}";
        let identity_a = ArtifactIdentity::artifact_label(format!("{seed_a}:{label}"));
        let identity_b = ArtifactIdentity::artifact_label(format!("{seed_b}:{label}"));
        let id_a = generate_source_id(&identity_a, content);
        let id_b = generate_source_id(&identity_b, content);
        assert_eq!(
            id_a, id_b,
            "the same label from two moved roots must dedupe to one source id"
        );

        let store_dir = TempDir::new().unwrap();
        std::fs::create_dir_all(store_dir.path().join(".atlas")).unwrap();
        let db_path = store_dir.path().join(".atlas").join("context.db");
        let mut store = ContentStore::open(db_path.to_str().unwrap()).unwrap();
        store
            .index_artifact(
                source_meta(&id_a, &root_a, &identity_a, label),
                content,
                "application/json",
            )
            .unwrap();
        store
            .index_artifact(
                source_meta(&id_b, &root_b, &identity_b, label),
                content,
                "application/json",
            )
            .unwrap();
        let (sources, _chunks) = store.stats(None, None).unwrap();
        assert_eq!(sources, 1, "matching ids must replace, not duplicate");
    }

    #[test]
    fn missing_registry_falls_back_to_a_path_fingerprint() {
        let dir = TempDir::new().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let root = Utf8PathBuf::from_path_buf(root).expect("utf8 temp path");
        let seed = portable_repo_seed(root.as_str());
        assert_eq!(
            seed,
            stable_repo_fingerprint(Utf8Path::new(root.as_str()), None)
        );
        assert!(seed.starts_with("repo_fp_"));
        assert!(!seed.contains(root.as_str()));
    }

    #[test]
    fn registered_root_without_remote_falls_back_to_a_path_fingerprint() {
        let dir = TempDir::new().unwrap();
        let root = repo_with_registry(&dir, None);
        assert_eq!(
            portable_repo_seed(&root),
            stable_repo_fingerprint(Utf8Path::new(&root), None)
        );
        assert!(!portable_repo_seed(&root).contains(&root));
    }
}
