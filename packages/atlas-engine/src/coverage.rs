//! Corpus coverage and graph freshness honesty.
//!
//! Coverage answers two operator questions in one place: how much of the
//! tracked corpus produced graph rows, and which unsupported extensions are
//! the largest remaining blind spots.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use atlas_parser::{ExternalParserConfig, ParserRegistry};
use atlas_store_sqlite::Store;
use camino::Utf8Path;
use serde::Serialize;

/// Maximum unclassified extensions reported, ranked by file count.
const TOP_EXTENSIONS: usize = 5;

/// Coverage of one repository's tracked files by the active parser registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CoverageSummary {
    pub files_scanned: usize,
    pub files_represented: usize,
    pub unclassified_top_extensions: Vec<(String, usize)>,
}

impl CoverageSummary {
    /// One-line verdict for text surfaces.
    pub fn verdict(&self) -> String {
        if self.files_scanned == 0 {
            return "no tracked files scanned".to_owned();
        }
        let unclassified: usize = self
            .unclassified_top_extensions
            .iter()
            .map(|(_, count)| *count)
            .sum();
        format!(
            "{}/{} tracked files represented ({} unclassified)",
            self.files_represented, self.files_scanned, unclassified
        )
    }
}

/// Measure coverage with an already-configured registry.
pub fn measure_coverage(
    repo_root: &Utf8Path,
    registry: &ParserRegistry,
    store: &Store,
    source_repo_id: &str,
) -> Result<CoverageSummary> {
    let files = atlas_repo::collect_files(repo_root, None)
        .context("cannot list tracked files for coverage")?;
    let mut unclassified: BTreeMap<String, usize> = BTreeMap::new();
    for path in &files {
        if registry.supports(path.as_str()) {
            continue;
        }
        let extension = path
            .extension()
            .map(|extension| format!(".{extension}"))
            .unwrap_or_else(|| "(none)".to_owned());
        *unclassified.entry(extension).or_default() += 1;
    }
    let mut unclassified_top_extensions: Vec<(String, usize)> = unclassified.into_iter().collect();
    unclassified_top_extensions
        .sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    unclassified_top_extensions.truncate(TOP_EXTENSIONS);
    let files_represented = store
        .file_hashes_for_repo(source_repo_id)
        .map(|hashes| hashes.len())
        .unwrap_or_default();
    Ok(CoverageSummary {
        files_scanned: files.len(),
        files_represented,
        unclassified_top_extensions,
    })
}

/// Measure coverage using the default registry plus config-declared external
/// parsers.
pub fn measure_repo_coverage(
    repo_root: &Utf8Path,
    store: &Store,
    source_repo_id: &str,
    external_parsers: &[ExternalParserConfig],
    extension_language: &BTreeMap<String, String>,
) -> Result<CoverageSummary> {
    let mut registry = ParserRegistry::with_defaults();
    registry
        .register_externals(external_parsers)
        .context("cannot register external parsers for coverage")?;
    registry
        .register_extension_aliases(extension_language)
        .context("cannot register parser extension aliases for coverage")?;
    measure_coverage(repo_root, &registry, store, source_repo_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{NodeId, NodeKind, ParsedFile};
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

    #[test]
    fn coverage_reports_represented_files_and_unparsed_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo_root.join("notes.txt"), "plain\n").unwrap();
        std::fs::write(repo_root.join("blob.unknownext"), "blob\n").unwrap();
        git(repo_root, &["add", "a.rs", "notes.txt", "blob.unknownext"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db = repo_root.join("worldtree.db");
        let mut store = Store::open(db.to_str().unwrap()).unwrap();
        store.migrate().unwrap();
        store
            .replace_files_transactional_for_repo(
                "repo_a",
                &[ParsedFile {
                    path: "a.rs".to_owned(),
                    language: Some("rust".to_owned()),
                    hash: "h".to_owned(),
                    size: None,
                    nodes: vec![atlas_core::Node {
                        id: NodeId::UNSET,
                        kind: NodeKind::Function,
                        name: "a".to_owned(),
                        qualified_name: "a.rs::fn::a".to_owned(),
                        file_path: "a.rs".to_owned(),
                        line_start: 1,
                        line_end: 1,
                        language: "rust".to_owned(),
                        parent_name: None,
                        params: None,
                        return_type: None,
                        modifiers: None,
                        is_test: false,
                        file_hash: "h".to_owned(),
                        extra_json: serde_json::Value::Null,
                        repo_provenance: None,
                    }],
                    edges: Vec::new(),
                }],
            )
            .unwrap();

        let registry = ParserRegistry::with_defaults();
        let coverage = measure_coverage(
            Utf8Path::from_path(repo_root).unwrap(),
            &registry,
            &store,
            "repo_a",
        )
        .unwrap();
        assert_eq!(coverage.files_scanned, 3);
        assert_eq!(coverage.files_represented, 1);
        let extensions: Vec<&str> = coverage
            .unclassified_top_extensions
            .iter()
            .map(|(extension, _)| extension.as_str())
            .collect();
        assert!(extensions.contains(&".txt"));
        assert!(extensions.contains(&".unknownext"));
        assert!(coverage.verdict().contains("1/3"));
    }
}
