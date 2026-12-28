//! Shared preloaded repo node snapshot for post-processing passes.
//!
//! Full builds run `refresh_import_edges`, `refresh_heritage_edges`,
//! `apply_reference_edges`, and `refresh_doc_mentions` sequentially. None of
//! those passes mutate `nodes`, so loading the repo's node inventory and
//! resolver config once avoids four redundant full-table scans and directory
//! walks.

use std::collections::HashMap;

use anyhow::{Context, Result};
use atlas_core::Node;
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, load_resolver_config};

pub(crate) struct RepoNodeSnapshot {
    /// Sorted canonical file paths from the `files` table for `source_repo_id`.
    pub(crate) paths: Vec<String>,
    /// All nodes for `source_repo_id`, grouped by canonical `file_path` and
    /// ordered by `(line_start, qualified_name)`.
    pub(crate) nodes_by_file: HashMap<String, Vec<Node>>,
    /// Import resolver configuration (tsconfigs, go.mod, java files, reachability).
    pub(crate) resolver_config: ResolverConfig,
}

impl RepoNodeSnapshot {
    pub(crate) fn load(store: &Store, repo_root: &Utf8Path, source_repo_id: &str) -> Result<Self> {
        let paths = store
            .file_paths_with_prefix_for_repo(source_repo_id, "")
            .context("cannot list indexed file paths for post-processing snapshot")?;
        let nodes_by_file = store
            .all_nodes_by_file_for_repo(source_repo_id)
            .context("cannot load repo nodes for post-processing snapshot")?;
        let resolver_config = load_resolver_config(repo_root);
        Ok(Self {
            paths,
            nodes_by_file,
            resolver_config,
        })
    }

    pub(crate) fn nodes_for_file(&self, path: &str) -> &[Node] {
        self.nodes_by_file
            .get(path)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}
