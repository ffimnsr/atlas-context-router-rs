//! Portable repo-scope resolution for artifact filters.
//!
//! `repo_roots_json` stores the absolute root captured when an artifact was
//! written. Absolute roots are not portable: the same repository checked out on
//! another machine, under another user, or in a CI workspace has a different
//! root string. Repo fingerprints are portable because
//! [`stable_repo_fingerprint`] hashes the git remote URL when the registry knows
//! one.
//!
//! This module resolves requested roots into the exact roots *and* fingerprints
//! that should match them, so scoped reads keep working after a move while
//! exact-root rows written before fingerprints existed remain visible.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use atlas_repo::{RepoRegistry, stable_repo_fingerprint};
use camino::Utf8Path;

/// Registry-derived view of which roots and fingerprints identify the same repo.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepoScope {
    /// Registered root -> fingerprints (remote-derived and path-derived).
    root_fingerprints: BTreeMap<String, BTreeSet<String>>,
    /// Fingerprint -> registered roots that resolve to it.
    fingerprint_roots: BTreeMap<String, BTreeSet<String>>,
}

/// Explicit root and fingerprint sets resolved from a filter request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RepoScopeExpansion {
    pub roots: BTreeSet<String>,
    pub fingerprints: BTreeSet<String>,
}

impl RepoScope {
    /// Load the registry that owns `atlas_dir`. Missing or unreadable
    /// registries resolve to an empty scope; exact-root filters still apply.
    pub(crate) fn load(atlas_dir: &Path) -> Self {
        let repo_root = if atlas_dir.file_name().is_some_and(|name| name == ".atlas") {
            // Production layout: `<repo>/.atlas/context.db`.
            atlas_dir.parent()
        } else {
            // Custom `--db` layout: the database lives at the repo root.
            Some(atlas_dir)
        };
        let Some(repo_root) = repo_root else {
            return Self::default();
        };
        let Some(repo_root) = Utf8Path::from_path(repo_root) else {
            return Self::default();
        };
        match RepoRegistry::load(repo_root) {
            Ok(registry) => Self::from_registry(&registry),
            Err(_) => Self::default(),
        }
    }

    pub(crate) fn from_registry(registry: &RepoRegistry) -> Self {
        let mut scope = Self::default();
        for registration in &registry.registrations {
            let root = registration.root.as_path();
            let mut fingerprints = BTreeSet::new();
            fingerprints.insert(stable_repo_fingerprint(root, None));
            if let Some(remote_url) = registration.vcs.remote_url.as_deref() {
                fingerprints.insert(stable_repo_fingerprint(root, Some(remote_url)));
            }
            for fingerprint in &fingerprints {
                scope
                    .fingerprint_roots
                    .entry(fingerprint.clone())
                    .or_default()
                    .insert(root.as_str().to_owned());
            }
            scope
                .root_fingerprints
                .entry(root.as_str().to_owned())
                .or_default()
                .extend(fingerprints);
        }
        scope
    }

    /// Fingerprints that identify `root`.
    ///
    /// The path-derived fingerprint is always included so rows written before
    /// the registry existed (or written without one) still match their exact
    /// root.
    pub(crate) fn fingerprints_for_root(&self, root: &str) -> BTreeSet<String> {
        let mut fingerprints = self
            .root_fingerprints
            .get(root)
            .cloned()
            .unwrap_or_default();
        fingerprints.insert(stable_repo_fingerprint(Utf8Path::new(root), None));
        fingerprints
    }

    /// Every root registered in `.atlas/repo-registry.toml`.
    pub(crate) fn registered_roots(&self) -> BTreeSet<String> {
        self.root_fingerprints.keys().cloned().collect()
    }

    /// Registered roots that describe the same repo as `root`.
    pub(crate) fn roots_for_root(&self, root: &str) -> BTreeSet<String> {
        let mut roots = BTreeSet::new();
        for fingerprint in self.fingerprints_for_root(root) {
            if let Some(aliases) = self.fingerprint_roots.get(&fingerprint) {
                roots.extend(aliases.iter().cloned());
            }
        }
        roots
    }

    /// The fingerprint persisted with artifacts for `root`.
    ///
    /// The registry's remote-derived fingerprint wins because it is portable.
    /// When no remote is registered the path-derived fingerprint is used, so a
    /// plaintext workspace path is never persisted in durable markdown.
    pub(crate) fn fingerprint_for_root(&self, root: &str) -> String {
        let path_fingerprint = stable_repo_fingerprint(Utf8Path::new(root), None);
        if let Some(fingerprints) = self.root_fingerprints.get(root)
            && let Some(remote_fingerprint) = fingerprints
                .iter()
                .find(|fingerprint| **fingerprint != path_fingerprint)
        {
            return remote_fingerprint.clone();
        }
        path_fingerprint
    }

    /// Registered roots that resolve to any of `fingerprints`.
    pub(crate) fn roots_for_fingerprints(&self, fingerprints: &[String]) -> BTreeSet<String> {
        let mut roots = BTreeSet::new();
        for fingerprint in fingerprints {
            if let Some(aliases) = self.fingerprint_roots.get(fingerprint) {
                roots.extend(aliases.iter().cloned());
            }
        }
        roots
    }

    /// Resolve requested roots into the roots and fingerprints a filter should
    /// match. Empty or blank roots are ignored.
    pub(crate) fn expand<'a>(
        &self,
        requested_roots: impl IntoIterator<Item = &'a str>,
    ) -> RepoScopeExpansion {
        let mut expansion = RepoScopeExpansion::default();
        for root in requested_roots {
            let root = root.trim();
            if root.is_empty() {
                continue;
            }
            expansion.roots.insert(root.to_owned());
            expansion.roots.extend(self.roots_for_root(root));
            expansion
                .fingerprints
                .extend(self.fingerprints_for_root(root));
        }
        expansion
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_repo::{
        RepoRegistration, RepoRelationship, RepoRelationshipKind, TrustState, VcsMetadata,
        stable_repo_id,
    };
    use camino::Utf8PathBuf;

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

    #[test]
    fn expand_includes_exact_root_and_fingerprints() {
        let scope = RepoScope::default();
        let expansion = scope.expand(["/repo/a"]);
        assert!(expansion.roots.contains("/repo/a"));
        assert!(
            expansion
                .fingerprints
                .contains(&stable_repo_fingerprint(Utf8Path::new("/repo/a"), None))
        );
    }

    #[test]
    fn registry_entry_for_a_different_root_does_not_leak() {
        let mut registry = RepoRegistry::new("repo_x".to_owned());
        registry.upsert(registration(
            "/old/repo",
            Some("git@example.com:acme/ee.git"),
        ));
        let scope = RepoScope::from_registry(&registry);
        let other_remote_fingerprint = stable_repo_fingerprint(
            Utf8Path::new("/old/repo"),
            Some("git@example.com:acme/ee.git"),
        );

        assert!(
            !scope
                .fingerprints_for_root("/new/repo")
                .contains(&other_remote_fingerprint),
            "an unregistered root must not inherit another repo's remote fingerprint"
        );
    }

    #[test]
    fn registered_remote_fingerprint_links_moved_roots() {
        let remote_fingerprint = stable_repo_fingerprint(
            Utf8Path::new("/new/repo"),
            Some("git@example.com:acme/ee.git"),
        );

        let mut registry = RepoRegistry::new("repo_x".to_owned());
        registry.upsert(registration(
            "/new/repo",
            Some("git@example.com:acme/ee.git"),
        ));
        registry.upsert(registration(
            "/old/repo",
            Some("git@example.com:acme/ee.git"),
        ));

        let expansion = RepoScope::from_registry(&registry).expand(["/new/repo"]);
        assert!(expansion.fingerprints.contains(&remote_fingerprint));
        assert!(expansion.roots.contains("/new/repo"));
        assert!(
            expansion.roots.contains("/old/repo"),
            "roots sharing a remote fingerprint are aliases of the same repo"
        );
    }

    #[test]
    fn expand_ignores_blank_roots() {
        let expansion = RepoScope::default().expand(["  ", ""]);
        assert!(expansion.roots.is_empty());
        assert!(expansion.fingerprints.is_empty());
    }

    #[test]
    fn fingerprint_for_root_prefers_remote_and_never_exposes_a_path() {
        let mut registry = RepoRegistry::new("repo_x".to_owned());
        registry.upsert(registration("/repo/a", Some("git@example.com:acme/ee.git")));
        registry.upsert(registration("/repo/no-remote", None));
        let scope = RepoScope::from_registry(&registry);

        assert_eq!(
            scope.fingerprint_for_root("/repo/a"),
            stable_repo_fingerprint(
                Utf8Path::new("/repo/a"),
                Some("git@example.com:acme/ee.git")
            )
        );
        let no_remote = scope.fingerprint_for_root("/repo/no-remote");
        let unregistered = scope.fingerprint_for_root("/unregistered/repo");
        for fingerprint in [no_remote, unregistered] {
            assert!(fingerprint.starts_with("repo_fp_"));
            assert!(!fingerprint.contains("/repo"));
        }
        assert_eq!(
            scope.fingerprint_for_root("/repo/no-remote"),
            stable_repo_fingerprint(Utf8Path::new("/repo/no-remote"), None)
        );
    }

    #[test]
    fn roots_for_fingerprints_resolves_registered_aliases() {
        let mut registry = RepoRegistry::new("repo_x".to_owned());
        registry.upsert(registration("/repo/a", Some("git@example.com:acme/ee.git")));
        registry.upsert(registration("/repo/b", Some("git@example.com:acme/ee.git")));
        let scope = RepoScope::from_registry(&registry);
        let fingerprint = scope.fingerprint_for_root("/repo/a");

        let roots = scope.roots_for_fingerprints(&[fingerprint]);
        assert!(roots.contains("/repo/a"));
        assert!(roots.contains("/repo/b"));
    }
}
