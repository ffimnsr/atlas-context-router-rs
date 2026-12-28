//! Single-transaction batch persistence for `build_graph` and `update_graph`.
//!
//! Combines file rows, package-owner metadata, `parser_key`, nodes, FTS5 rows,
//! edges, and retrieval chunks into one SQLite transaction per batch, with a
//! fast insert path when writing into a freshly cleared repository slice.

use std::borrow::Cow;

use atlas_core::{AtlasError, PackageOwner, ParsedFile, RepoProvenance, Result};
use rusqlite::{Connection, params};
use tracing::info;

use super::{
    Store,
    helpers::{ensure_parsed_file_canonical, node_rationale_text},
    mutation_replace::{ProvenanceContext, do_replace_file_graph, insert_nodes_and_edges},
    retrieval::{do_insert_fresh_chunks_for_parsed_files, do_replace_chunks_for_parsed_files},
};

/// Pre-serialized file write payload prepared on a Rayon worker thread so the
/// single SQLite writer thread executes pure prepared-statement binds without
/// JSON serialization or chunk-text formatting.
pub struct PreparedFileWrite {
    pub parsed_file: ParsedFile,
    node_extras: Vec<String>,
    node_rationales: Vec<Option<String>>,
    node_chunks: Vec<String>,
    edge_extras: Vec<String>,
}

/// Pre-validate canonical paths and serialize `extra_json`, rationale strings,
/// and retrieval chunk texts off the SQLite thread.
pub fn prepare_file_write(
    source_repo_id: &str,
    parsed_file: ParsedFile,
) -> Result<PreparedFileWrite> {
    let parsed_file = match ensure_parsed_file_canonical(&parsed_file)? {
        Cow::Borrowed(_) => parsed_file,
        Cow::Owned(normalized) => normalized,
    };
    let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
        .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
    let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

    let mut node_extras = Vec::with_capacity(parsed_file.nodes.len());
    let mut node_rationales = Vec::with_capacity(parsed_file.nodes.len());
    let mut node_chunks = Vec::with_capacity(parsed_file.nodes.len());
    for n in &parsed_file.nodes {
        node_extras.push(
            prov_ctx
                .serialize_extra(&n.extra_json, n.repo_provenance.as_ref())?
                .into_owned(),
        );
        node_rationales.push(node_rationale_text(n));
        node_chunks.push(n.chunk_text());
    }

    let mut edge_extras = Vec::with_capacity(parsed_file.edges.len());
    for e in &parsed_file.edges {
        edge_extras.push(
            prov_ctx
                .serialize_extra(&e.extra_json, e.repo_provenance.as_ref())?
                .into_owned(),
        );
    }

    Ok(PreparedFileWrite {
        parsed_file,
        node_extras,
        node_rationales,
        node_chunks,
        edge_extras,
    })
}

/// One parsed file plus its file-level metadata written in a single batch.
pub struct FileWriteEntry<'a> {
    pub parsed_file: &'a ParsedFile,
    pub owner: Option<&'a PackageOwner>,
    pub parser_key: Option<&'a str>,
}

/// Counts and chunk-status returned by [`Store::write_parsed_batch_for_repo`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BatchWriteSummary {
    pub nodes_written: usize,
    pub edges_written: usize,
    pub chunk_upsert_failed: bool,
}

fn do_insert_fresh_file_graph(
    conn: &Connection,
    source_repo_id: &str,
    pf: &ParsedFile,
    owner: Option<&PackageOwner>,
    parser_key: Option<&str>,
    prov_ctx: &ProvenanceContext<'_>,
) -> Result<()> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

    {
        let mut insert_file = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO files
                     (path, language, hash, size, indexed_at, owner_id, owner_kind,
                      owner_root, owner_manifest_path, owner_name, parser_key, source_repo_id)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'), ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(db_err)?;
        insert_file
            .execute(params![
                pf.path,
                pf.language.as_deref(),
                pf.hash,
                pf.size,
                owner.map(|o| o.owner_id.as_str()),
                owner.map(|o| o.kind.as_str()),
                owner.map(|o| o.root.as_str()),
                owner.map(|o| o.manifest_path.as_str()),
                owner.and_then(|o| o.package_name.as_deref()),
                parser_key,
                source_repo_id,
            ])
            .map_err(db_err)?;
    }

    insert_nodes_and_edges(conn, source_repo_id, &pf.nodes, &pf.edges, prov_ctx)?;
    Ok(())
}

fn update_file_meta_in_txn(
    conn: &Connection,
    source_repo_id: &str,
    path: &str,
    owner: Option<&PackageOwner>,
    parser_key: Option<&str>,
) -> Result<()> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
    let mut stmt = conn
        .prepare_cached(
            "UPDATE files
             SET owner_id = ?1,
                 owner_kind = ?2,
                 owner_root = ?3,
                 owner_manifest_path = ?4,
                 owner_name = ?5,
                 parser_key = COALESCE(?6, parser_key)
             WHERE source_repo_id = ?7 AND path = ?8",
        )
        .map_err(db_err)?;
    stmt.execute(params![
        owner.map(|o| o.owner_id.as_str()),
        owner.map(|o| o.kind.as_str()),
        owner.map(|o| o.root.as_str()),
        owner.map(|o| o.manifest_path.as_str()),
        owner.and_then(|o| o.package_name.as_deref()),
        parser_key,
        source_repo_id,
        path,
    ])
    .map_err(db_err)?;
    Ok(())
}

impl Store {
    /// Insert pre-serialized files into an already-open bulk transaction for a
    /// freshly cleared repository slice.
    ///
    /// Callers bracket the full stream of batches with
    /// [`Self::begin_transaction`] / [`Self::commit_bulk_write_transaction`]
    /// (or [`Self::rollback_transaction`] on error), eliminating per-batch WAL
    /// commits and moving JSON/chunk serialization onto Rayon parse workers.
    pub fn write_prepared_fresh_batch_in_txn(
        &mut self,
        source_repo_id: &str,
        entries: &[(&PreparedFileWrite, Option<&PackageOwner>, Option<&str>)],
    ) -> Result<BatchWriteSummary> {
        if entries.is_empty() {
            return Ok(BatchWriteSummary::default());
        }
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

        let mut insert_file = self
            .conn
            .prepare_cached(
                "INSERT OR REPLACE INTO files
                     (path, language, hash, size, indexed_at, owner_id, owner_kind,
                      owner_root, owner_manifest_path, owner_name, parser_key, source_repo_id)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'), ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(db_err)?;
        let mut insert_node = self
            .conn
            .prepare_cached(
                "INSERT OR REPLACE INTO nodes
                     (kind, name, qualified_name, file_path, line_start, line_end,
                      language, parent_name, params, return_type, modifiers,
                      is_test, file_hash, extra_json, source_repo_id, rationale)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            )
            .map_err(db_err)?;
        let mut insert_node_fts = self
            .conn
            .prepare_cached(
                "INSERT INTO nodes_fts (rowid,
                         qualified_name, name, kind, file_path, language,
                         params, return_type, modifiers, rationale)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            )
            .map_err(db_err)?;
        let mut insert_edge = self
            .conn
            .prepare_cached(
                "INSERT INTO edges
                     (kind, source_qualified, target_qualified, file_path,
                      line, confidence, confidence_tier, extra_json, source_repo_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )
            .map_err(db_err)?;

        let mut total_nodes = 0usize;
        let mut total_edges = 0usize;
        for (prepared, owner, parser_key) in entries {
            let pf = &prepared.parsed_file;
            insert_file
                .execute(params![
                    pf.path,
                    pf.language.as_deref(),
                    pf.hash,
                    pf.size,
                    owner.map(|o| o.owner_id.as_str()),
                    owner.map(|o| o.kind.as_str()),
                    owner.map(|o| o.root.as_str()),
                    owner.map(|o| o.manifest_path.as_str()),
                    owner.and_then(|o| o.package_name.as_deref()),
                    *parser_key,
                    source_repo_id,
                ])
                .map_err(db_err)?;

            for ((n, extra), rationale) in pf
                .nodes
                .iter()
                .zip(prepared.node_extras.iter())
                .zip(prepared.node_rationales.iter())
            {
                insert_node
                    .execute(params![
                        n.kind.as_str(),
                        n.name,
                        n.qualified_name,
                        n.file_path,
                        n.line_start,
                        n.line_end,
                        n.language,
                        n.parent_name,
                        n.params,
                        n.return_type,
                        n.modifiers,
                        n.is_test as i32,
                        n.file_hash,
                        extra.as_str(),
                        source_repo_id,
                        rationale.as_deref(),
                    ])
                    .map_err(db_err)?;
                let rowid = self.conn.last_insert_rowid();
                insert_node_fts
                    .execute(params![
                        rowid,
                        n.qualified_name,
                        n.name,
                        n.kind.as_str(),
                        n.file_path,
                        n.language,
                        n.params,
                        n.return_type,
                        n.modifiers,
                        rationale.as_deref(),
                    ])
                    .map_err(db_err)?;
            }

            for (e, extra) in pf.edges.iter().zip(prepared.edge_extras.iter()) {
                insert_edge
                    .execute(params![
                        e.kind.as_str(),
                        e.source_qn,
                        e.target_qn,
                        e.file_path,
                        e.line,
                        e.confidence,
                        e.confidence_tier,
                        extra.as_str(),
                        source_repo_id,
                    ])
                    .map_err(db_err)?;
            }

            total_nodes += pf.nodes.len();
            total_edges += pf.edges.len();
            info!(
                path = pf.path.as_str(),
                nodes = pf.nodes.len(),
                edges = pf.edges.len(),
                "replaced file graph"
            );
        }

        drop(insert_file);
        drop(insert_node);
        drop(insert_node_fts);
        drop(insert_edge);

        let mut chunk_upsert_failed = false;
        if self
            .conn
            .execute_batch("SAVEPOINT atlas_chunks")
            .map_err(db_err)
            .is_ok()
        {
            let chunk_res = (|| -> Result<()> {
                let mut insert_chunk = self
                    .conn
                    .prepare_cached(
                        "INSERT OR REPLACE INTO retrieval_chunks
                             (source_repo_id, node_qn, chunk_idx, text, embedding)
                         VALUES (?1, ?2, 0, ?3, NULL)",
                    )
                    .map_err(db_err)?;
                for (prepared, _, _) in entries {
                    for (node, text) in prepared
                        .parsed_file
                        .nodes
                        .iter()
                        .zip(prepared.node_chunks.iter())
                    {
                        insert_chunk
                            .execute(params![source_repo_id, node.qualified_name, text.as_str()])
                            .map_err(db_err)?;
                    }
                }
                Ok(())
            })();
            match chunk_res {
                Ok(()) => {
                    let _ = self.conn.execute_batch("RELEASE SAVEPOINT atlas_chunks");
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT atlas_chunks; RELEASE SAVEPOINT atlas_chunks",
                    );
                    chunk_upsert_failed = true;
                    tracing::warn!("chunk batch upsert failed: {err:#}");
                }
            }
        } else {
            chunk_upsert_failed = true;
        }

        Ok(BatchWriteSummary {
            nodes_written: total_nodes,
            edges_written: total_edges,
            chunk_upsert_failed,
        })
    }

    /// Commit an active bulk write transaction and invalidate the chunk trie cache.
    pub fn commit_bulk_write_transaction(&self) -> Result<()> {
        self.commit_transaction()?;
        self.invalidate_trie_cache();
        Ok(())
    }

    /// Persist a batch of parsed files, owner metadata, `parser_key`s, and
    /// retrieval chunks in one SQLite transaction.
    ///
    /// When `fresh_repo` is true (immediately after [`Self::clear_repo_graph`]
    /// on a full build), skips per-file `old_nodes`, edge/node/chunk `DELETE`s,
    /// and correlated subqueries. Chunk indexing runs inside a savepoint so a
    /// chunk error degrades without rolling back graph nodes/edges.
    pub fn write_parsed_batch_for_repo(
        &mut self,
        source_repo_id: &str,
        entries: &[FileWriteEntry<'_>],
        fresh_repo: bool,
    ) -> Result<BatchWriteSummary> {
        if entries.is_empty() {
            return Ok(BatchWriteSummary::default());
        }

        let canonical_files: Vec<Cow<'_, ParsedFile>> = entries
            .iter()
            .map(|entry| ensure_parsed_file_canonical(entry.parsed_file))
            .collect::<Result<Vec<_>>>()?;

        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        let mut total_nodes = 0usize;
        let mut total_edges = 0usize;

        let write_graph = (|| -> Result<()> {
            for (entry, pf) in entries.iter().zip(canonical_files.iter()) {
                let pf_ref = pf.as_ref();
                if fresh_repo {
                    do_insert_fresh_file_graph(
                        &self.conn,
                        source_repo_id,
                        pf_ref,
                        entry.owner,
                        entry.parser_key,
                        &prov_ctx,
                    )?;
                } else {
                    do_replace_file_graph(
                        &self.conn,
                        source_repo_id,
                        &pf_ref.path,
                        &pf_ref.hash,
                        pf_ref.language.as_deref(),
                        pf_ref.size,
                        &pf_ref.nodes,
                        &pf_ref.edges,
                        &prov_ctx,
                    )?;
                    update_file_meta_in_txn(
                        &self.conn,
                        source_repo_id,
                        &pf_ref.path,
                        entry.owner,
                        entry.parser_key,
                    )?;
                }
                total_nodes += pf_ref.nodes.len();
                total_edges += pf_ref.edges.len();
                info!(
                    path = pf_ref.path.as_str(),
                    nodes = pf_ref.nodes.len(),
                    edges = pf_ref.edges.len(),
                    "replaced file graph"
                );
            }
            Ok(())
        })();

        if let Err(err) = write_graph {
            let _ = self.conn.execute_batch("ROLLBACK");
            return Err(err);
        }

        // Index retrieval chunks inside a savepoint in the same transaction so
        // a chunk failure degrades gracefully without losing graph persistence.
        let mut chunk_upsert_failed = false;
        if self
            .conn
            .execute_batch("SAVEPOINT atlas_chunks")
            .map_err(db_err)
            .is_ok()
        {
            let file_refs: Vec<&ParsedFile> = canonical_files.iter().map(Cow::as_ref).collect();
            let chunk_res = if fresh_repo {
                do_insert_fresh_chunks_for_parsed_files(&self.conn, source_repo_id, &file_refs)
            } else {
                do_replace_chunks_for_parsed_files(&self.conn, source_repo_id, &file_refs)
            };
            match chunk_res {
                Ok(_) => {
                    let _ = self.conn.execute_batch("RELEASE SAVEPOINT atlas_chunks");
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT atlas_chunks; RELEASE SAVEPOINT atlas_chunks",
                    );
                    chunk_upsert_failed = true;
                    tracing::warn!("chunk batch upsert failed: {err:#}");
                }
            }
        } else {
            chunk_upsert_failed = true;
        }

        self.conn.execute_batch("COMMIT").map_err(db_err)?;
        self.invalidate_trie_cache();

        Ok(BatchWriteSummary {
            nodes_written: total_nodes,
            edges_written: total_edges,
            chunk_upsert_failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, PackageOwnerKind};

    fn make_file(path: &str, sym: &str) -> ParsedFile {
        let qn = format!("{path}::fn::{sym}");
        ParsedFile {
            path: path.to_owned(),
            language: Some("rust".to_owned()),
            hash: format!("hash_{sym}"),
            size: Some(42),
            nodes: vec![
                Node {
                    id: NodeId::UNSET,
                    kind: NodeKind::File,
                    name: path.to_owned(),
                    qualified_name: path.to_owned(),
                    file_path: path.to_owned(),
                    line_start: 1,
                    line_end: 10,
                    language: "rust".to_owned(),
                    parent_name: None,
                    params: None,
                    return_type: None,
                    modifiers: None,
                    is_test: false,
                    file_hash: format!("hash_{sym}"),
                    extra_json: serde_json::Value::Null,
                    repo_provenance: None,
                },
                Node {
                    id: NodeId::UNSET,
                    kind: NodeKind::Function,
                    name: sym.to_owned(),
                    qualified_name: qn.clone(),
                    file_path: path.to_owned(),
                    line_start: 2,
                    line_end: 8,
                    language: "rust".to_owned(),
                    parent_name: Some(path.to_owned()),
                    params: Some("()".to_owned()),
                    return_type: None,
                    modifiers: None,
                    is_test: false,
                    file_hash: format!("hash_{sym}"),
                    extra_json: serde_json::json!({
                        "rationale": [{"line": 1, "kind": "doc", "text": "important note"}]
                    }),
                    repo_provenance: None,
                },
            ],
            edges: vec![Edge {
                id: 0,
                kind: EdgeKind::Contains,
                source_qn: path.to_owned(),
                target_qn: qn,
                file_path: path.to_owned(),
                line: Some(2),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            }],
        }
    }

    #[test]
    fn ensure_parsed_file_canonical_borrows_canonical_and_normalizes_dirty() {
        let clean = make_file("src/a.rs", "clean");
        let cow_clean = ensure_parsed_file_canonical(&clean).unwrap();
        assert!(matches!(cow_clean, Cow::Borrowed(_)));

        let dirty = make_file("./src/a.rs", "dirty");
        let cow_dirty = ensure_parsed_file_canonical(&dirty).unwrap();
        assert!(matches!(cow_dirty, Cow::Owned(_)));
        assert_eq!(cow_dirty.path, "src/a.rs");
        assert_eq!(cow_dirty.nodes[1].qualified_name, "src/a.rs::fn::dirty");
    }

    #[test]
    fn write_parsed_batch_fresh_and_replace_produce_identical_rows() {
        let owner = PackageOwner {
            owner_id: "cargo:demo".to_owned(),
            kind: PackageOwnerKind::Cargo,
            root: ".".to_owned(),
            manifest_path: "Cargo.toml".to_owned(),
            package_name: Some("demo".to_owned()),
        };
        let pf_a = make_file("src/a.rs", "alpha");
        let pf_b = make_file("src/b.rs", "beta");
        let entries = vec![
            FileWriteEntry {
                parsed_file: &pf_a,
                owner: Some(&owner),
                parser_key: Some("rust:r1:a15"),
            },
            FileWriteEntry {
                parsed_file: &pf_b,
                owner: Some(&owner),
                parser_key: Some("rust:r1:a15"),
            },
        ];

        let mut fresh_store = Store::open(":memory:").unwrap();
        let fresh_sum = fresh_store
            .write_parsed_batch_for_repo("repo_1", &entries, true)
            .unwrap();
        assert_eq!(fresh_sum.nodes_written, 4);
        assert_eq!(fresh_sum.edges_written, 2);
        assert!(!fresh_sum.chunk_upsert_failed);

        let mut replace_store = Store::open(":memory:").unwrap();
        let replace_sum = replace_store
            .write_parsed_batch_for_repo("repo_1", &entries, false)
            .unwrap();
        assert_eq!(fresh_sum, replace_sum);

        assert_eq!(
            fresh_store.file_hashes_for_repo("repo_1").unwrap(),
            replace_store.file_hashes_for_repo("repo_1").unwrap()
        );
        assert_eq!(
            fresh_store.file_parser_keys_for_repo("repo_1").unwrap(),
            replace_store.file_parser_keys_for_repo("repo_1").unwrap()
        );
        assert_eq!(
            fresh_store.file_owners_for_repo("repo_1").unwrap(),
            replace_store.file_owners_for_repo("repo_1").unwrap()
        );
        assert_eq!(
            fresh_store
                .nodes_by_file_for_repo("repo_1", "src/a.rs")
                .unwrap()
                .len(),
            replace_store
                .nodes_by_file_for_repo("repo_1", "src/a.rs")
                .unwrap()
                .len()
        );
        assert_eq!(
            fresh_store
                .edges_by_file_for_repo("repo_1", "src/a.rs")
                .unwrap()
                .len(),
            replace_store
                .edges_by_file_for_repo("repo_1", "src/a.rs")
                .unwrap()
                .len()
        );

        let count_chunks = |s: &Store| -> i64 {
            s.conn
                .query_row(
                    "SELECT COUNT(*) FROM retrieval_chunks WHERE source_repo_id = 'repo_1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(count_chunks(&fresh_store), 4);
        assert_eq!(count_chunks(&replace_store), 4);

        fresh_store
            .conn
            .execute(
                "INSERT INTO nodes_fts(nodes_fts) VALUES('integrity-check')",
                [],
            )
            .unwrap();
    }

    #[test]
    fn write_parsed_batch_rolls_back_atomically_on_mid_batch_error() {
        let mut store = Store::open(":memory:").unwrap();
        let good = make_file("src/good.rs", "ok_fn");
        let mut bad = make_file("src/bad.rs", "bad_fn");
        // Mismatched node file_path fails canonical validation before commit.
        bad.nodes[0].file_path = "src/other.rs".to_owned();

        let entries = vec![
            FileWriteEntry {
                parsed_file: &good,
                owner: None,
                parser_key: Some("rust:r1:a15"),
            },
            FileWriteEntry {
                parsed_file: &bad,
                owner: None,
                parser_key: Some("rust:r1:a15"),
            },
        ];

        assert!(
            store
                .write_parsed_batch_for_repo("repo_1", &entries, true)
                .is_err()
        );
        assert!(store.file_hashes_for_repo("repo_1").unwrap().is_empty());
        assert!(
            store
                .nodes_by_file_for_repo("repo_1", "src/good.rs")
                .unwrap()
                .is_empty()
        );
    }
}
