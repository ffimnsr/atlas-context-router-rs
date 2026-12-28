//! Full-build pipeline: scan tracked files, parse, persist to SQLite.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::time::Instant;

use anyhow::{Context, Result};
use atlas_core::{BudgetReport, BuildUpdateBudgetCounters, model::ParsedFile};
use atlas_parser::{ExternalParserConfig, ParserRegistry};
use atlas_repo::{
    collect_supported_files_with_coverage, discover_package_owners, find_repo_root, hash_bytes,
    head_ref, stable_repo_id,
};
use atlas_store_sqlite::{PreparedFileWrite, Store, prepare_file_write};
use camino::Utf8Path;
use rayon::prelude::*;

use crate::annotate::{annotate_parsed_file_owner, annotate_parsed_file_repo};
use crate::build_budget::{BuildBudgetDecision, BuildBudgetTracker};
use crate::config::BuildRunBudget;
use crate::owner_graph::refresh_owner_graphs;

mod progress;
pub use progress::{BuildProgressCallback, BuildProgressEvent};

/// Options controlling the build pipeline.
pub struct BuildOptions {
    /// Stop on the first parse error instead of continuing.
    pub fail_fast: bool,
    /// If true, parse and summarize without writing to the database.
    pub dry_run: bool,
    /// Number of files parsed per parallel batch.
    pub batch_size: usize,
    /// Centralized operational budget for one build run.
    pub budget: BuildRunBudget,
    /// Stable multi-repo registry id for rows written by this build.
    pub source_repo_id: Option<String>,
    /// Prefix qualified names so equal paths/symbols from separate repos cannot collide.
    pub namespace_qualified_names: bool,
    /// External (config-driven) parsers registered before the scan.
    pub external_parsers: Vec<ExternalParserConfig>,
    /// Extension-to-language aliases applied before parser dispatch.
    pub extension_language: BTreeMap<String, String>,
    /// Pre-write backup policy for `worldtree.db`.
    pub backup: crate::backup::BackupPolicy,
    /// Optional progress callback invoked during build stages.
    pub progress: Option<BuildProgressCallback>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            fail_fast: false,
            dry_run: false,
            batch_size: crate::config::DEFAULT_PARSE_BATCH_SIZE,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: Vec::new(),
            extension_language: BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        }
    }
}

/// Summary returned by `build_graph`.
#[derive(Debug, Default)]
pub struct BuildSummary {
    pub scanned: usize,
    pub skipped_unsupported: usize,
    pub skipped_unchanged: usize,
    pub parsed: usize,
    pub parse_errors: usize,
    pub chunk_upsert_failures: usize,
    pub call_target_reconcile_failures: usize,
    pub mention_resolved: usize,
    pub mention_ambiguous: usize,
    pub imports: crate::import_edges::ImportEdgeSummary,
    pub heritage: crate::heritage::HeritageSummary,
    pub files_scanned: usize,
    pub files_represented: usize,
    pub unclassified_top_extensions: Vec<(String, usize)>,
    pub nodes_inserted: usize,
    pub edges_inserted: usize,
    pub warnings: Vec<String>,
    pub budget_counters: BuildUpdateBudgetCounters,
    pub budget: BudgetReport,
    pub reachability: crate::reachability::ReachabilitySummary,
    pub backup: Option<atlas_store_sqlite::BackupInfo>,
    pub elapsed_ms: u128,
}

impl BuildSummary {
    pub fn is_degraded(&self) -> bool {
        self.budget.partial
            || self.chunk_upsert_failures > 0
            || self.call_target_reconcile_failures > 0
    }
}

/// Scan `repo_root`, parse all supported changed files, persist graph to `db_path`.
///
/// `repo_root` must be the directory returned by `find_repo_root` (absolute path
/// string).  `db_path` is the path to the Atlas SQLite database, which must
/// already exist (run `atlas init` first).
#[cfg(test)]
pub fn build_graph(
    repo_root: &Utf8Path,
    db_path: &str,
    opts: &BuildOptions,
) -> Result<BuildSummary> {
    let _ = crate::history_migrate::isolate_history_database(db_path);
    let mut store =
        Store::open(db_path).with_context(|| format!("cannot open database at {db_path}"))?;
    build_graph_with_store(repo_root, db_path, &mut store, opts, false)
}

/// Same as [`build_graph`], reusing an already-open [`Store`] handle so CLI
/// lifecycle orchestration avoids redundant SQLite opens and migrations.
pub(crate) fn build_graph_with_store(
    repo_root: &Utf8Path,
    db_path: &str,
    store: &mut Store,
    opts: &BuildOptions,
    source_verified_in_command: bool,
) -> Result<BuildSummary> {
    let started = Instant::now();
    let mut budget = BuildBudgetTracker::new(opts.budget);

    let _ = crate::history_migrate::isolate_history_database(db_path);
    let backup_info = crate::backup::pre_write_backup_with_verified_source(
        store,
        db_path,
        &opts.backup,
        opts.dry_run,
        source_verified_in_command,
    )?;
    store
        .tune_for_bulk_build()
        .context("cannot tune database for bulk build")?;
    let source_repo_id = opts
        .source_repo_id
        .clone()
        .unwrap_or_else(|| stable_repo_id(repo_root));
    store
        .upsert_repo(repo_root.as_str())
        .context("cannot register repo root for build state and history")?;

    if !opts.dry_run {
        store
            .clear_repo_graph(&source_repo_id)
            .context("cannot clear stale repository graph")?;
    }

    let mut registry = ParserRegistry::with_defaults();
    registry
        .register_externals(&opts.external_parsers)
        .context("cannot register external parsers")?;
    registry
        .register_extension_aliases(&opts.extension_language)
        .context("cannot register parser extension aliases")?;
    let registry = std::sync::Arc::new(registry);
    let owners = discover_package_owners(repo_root).context("cannot discover package owners")?;

    if let Some(cb) = &opts.progress {
        cb(BuildProgressEvent::ScanStarted);
    }
    let _scan_span = tracing::info_span!("build.scan").entered();

    // `file_hashes()` returns canonical graph file identities, so unchanged-file
    // reuse in full builds stays aligned with persisted graph keys and later
    // historical snapshot/file-hash reuse.
    let stored_hashes: HashMap<String, String> = store
        .file_hashes_for_repo(&source_repo_id)
        .context("cannot read stored hashes")?;
    let stored_parser_keys: HashMap<String, String> = store
        .file_parser_keys_for_repo(&source_repo_id)
        .context("cannot read stored parser keys")?;

    let (all_files, scan_stats, coverage_scan) = collect_supported_files_with_coverage(
        repo_root,
        Some(opts.budget.max_file_bytes),
        |rel_path| registry.supports(rel_path.as_str()),
    )
    .context("cannot collect tracked files")?;

    let mut skipped_unsupported = scan_stats.skipped_unsupported;
    let scanned = all_files.len() + skipped_unsupported + scan_stats.skipped_by_size;
    budget.set_files_discovered(all_files.len());
    budget.note_scanned_file_byte_skips(scan_stats.skipped_by_size);
    let mut skipped_unchanged = 0usize;
    let mut parse_errors = 0usize;

    type Candidate = (String, camino::Utf8PathBuf, Option<String>);
    let mut candidates: Vec<Candidate> = Vec::new();

    for rel_path in &all_files {
        if matches!(
            budget.maybe_stop_for_time(started),
            BuildBudgetDecision::Degraded
        ) {
            break;
        }

        let rel_str = rel_path.as_str().to_owned();
        let abs_path = repo_root.join(rel_path);
        let file_bytes = match fs::metadata(abs_path.as_std_path()) {
            Ok(meta) => meta.len(),
            Err(e) => {
                tracing::warn!("stat '{}' failed: {e}", rel_str);
                parse_errors += 1;
                if opts.fail_fast {
                    return Err(anyhow::Error::from(e)
                        .context(format!("stat '{rel_str}' failed (--fail-fast)")));
                }
                continue;
            }
        };

        match budget.try_accept_file(file_bytes) {
            BuildBudgetDecision::Continue => {}
            BuildBudgetDecision::Degraded => break,
            BuildBudgetDecision::Blocked => {
                unreachable!("build file acceptance does not hard-block")
            }
        }

        // Only check unchanged reuse when stored rows still exist (e.g. dry-run
        // against a populated DB). Hashing happens once in the parallel worker
        // on the in-memory bytes instead of reading every file twice.
        let expected_unchanged_hash = if stored_hashes.is_empty() {
            None
        } else {
            let parser_key = registry
                .language_for(&rel_str)
                .and_then(|language| atlas_parser::language_cache_key(&language));
            if stored_parser_keys.get(&rel_str) == parser_key.as_ref() {
                stored_hashes.get(&rel_str).cloned()
            } else {
                None
            }
        };

        candidates.push((rel_str, abs_path, expected_unchanged_hash));
    }

    drop(_scan_span);
    if let Some(cb) = &opts.progress {
        cb(BuildProgressEvent::ScanCompleted {
            total_files: all_files.len(),
        });
        cb(BuildProgressEvent::ParseStarted {
            total_files: candidates.len(),
        });
    }

    let _parse_span = tracing::info_span!("build.parse_and_write").entered();

    let mut parsed_count = 0usize;
    let mut total_nodes = 0usize;
    let mut total_edges = 0usize;
    let mut chunk_upsert_failures = 0usize;
    let mut call_target_reconcile_failures = 0usize;
    let mut reachability = crate::reachability::ReachabilitySummary::default();
    let mut resolved_paths: Vec<String> = Vec::new();
    let mut attempted_files = 0usize;
    let mut budget_blocked = false;

    enum WorkerOutcome {
        Prepared(PreparedFileWrite),
        DryRun(ParsedFile),
        Unchanged,
        Unsupported,
        Error(String),
    }

    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<(String, WorkerOutcome)>>(2);

    let candidates_chunks: Vec<Vec<Candidate>> = candidates
        .chunks(opts.batch_size)
        .map(|c| c.to_vec())
        .collect();
    let repo_root_str = repo_root.as_str().to_owned();
    let source_repo_id_buf = source_repo_id.clone();
    let namespace_qn = opts.namespace_qualified_names;
    let dry_run = opts.dry_run;
    let owners_clone = owners.clone();
    let registry_worker = std::sync::Arc::clone(&registry);

    let parse_worker = std::thread::spawn(move || {
        for chunk in candidates_chunks {
            let results: Vec<(String, WorkerOutcome)> = chunk
                .par_iter()
                .map(|(rel_str, abs_path, expected_hash)| {
                    let source = match fs::read(abs_path.as_std_path()) {
                        Ok(b) => b,
                        Err(e) => {
                            return (
                                rel_str.clone(),
                                WorkerOutcome::Error(format!("read error: {e}")),
                            );
                        }
                    };
                    let hash = hash_bytes(&source);
                    if expected_hash.as_deref() == Some(hash.as_str()) {
                        return (rel_str.clone(), WorkerOutcome::Unchanged);
                    }
                    match registry_worker.parse_checked(rel_str, &hash, &source, None) {
                        Ok(Some((mut pf, _tree))) => {
                            annotate_parsed_file_owner(
                                &mut pf,
                                owners_clone.owner_for_path(rel_str),
                            );
                            annotate_parsed_file_repo(
                                &mut pf,
                                &source_repo_id_buf,
                                &repo_root_str,
                                namespace_qn,
                            );
                            if dry_run {
                                (rel_str.clone(), WorkerOutcome::DryRun(pf))
                            } else {
                                match prepare_file_write(&source_repo_id_buf, pf) {
                                    Ok(prepared) => {
                                        (rel_str.clone(), WorkerOutcome::Prepared(prepared))
                                    }
                                    Err(err) => (
                                        rel_str.clone(),
                                        WorkerOutcome::Error(format!("prepare error: {err}")),
                                    ),
                                }
                            }
                        }
                        Ok(None) => (rel_str.clone(), WorkerOutcome::Unsupported),
                        Err(msg) => (rel_str.clone(), WorkerOutcome::Error(msg)),
                    }
                })
                .collect();
            if tx.send(results).is_err() {
                break;
            }
        }
    });

    // On an empty DB (fresh build or single-repo rebuild), defer non-unique
    // secondary indexes and per-row FTS5 inserts until after bulk load for
    // faster ingestion and ~98% B-tree page density.
    let deferred_indexes = if !opts.dry_run {
        store
            .begin_deferred_bulk_indexes()
            .context("cannot defer secondary indexes for bulk build")?
    } else {
        false
    };

    // Keep the entire fresh-build parse-and-write stream in one SQLite
    // transaction so WAL commits happen once instead of once per 64-file batch.
    if !opts.dry_run
        && let Err(err) = store.begin_transaction()
    {
        if deferred_indexes {
            let _ = store.finish_deferred_bulk_indexes(false);
        }
        return Err(err).context("cannot start bulk build transaction");
    }

    let write_loop_res: Result<()> = (|| {
        while let Ok(results) = rx.recv() {
            if matches!(
                budget.maybe_stop_for_time(started),
                BuildBudgetDecision::Degraded
            ) {
                break;
            }

            let mut prepared_batch: Vec<PreparedFileWrite> = Vec::with_capacity(results.len());
            let mut dry_batch_len = 0usize;
            for (rel_str, outcome) in results {
                match outcome {
                    WorkerOutcome::Unchanged => {
                        skipped_unchanged += 1;
                    }
                    WorkerOutcome::Prepared(prepared) => {
                        attempted_files += 1;
                        parsed_count += 1;
                        resolved_paths.push(prepared.parsed_file.path.clone());
                        prepared_batch.push(prepared);
                    }
                    WorkerOutcome::DryRun(pf) => {
                        attempted_files += 1;
                        parsed_count += 1;
                        resolved_paths.push(pf.path.clone());
                        total_nodes += pf.nodes.len();
                        total_edges += pf.edges.len();
                        dry_batch_len += 1;
                    }
                    WorkerOutcome::Unsupported => {
                        attempted_files += 1;
                        skipped_unsupported += 1;
                    }
                    WorkerOutcome::Error(msg) => {
                        attempted_files += 1;
                        tracing::warn!("parsing '{}' failed: {msg}", rel_str);
                        parse_errors += 1;
                        if matches!(
                            budget.note_parse_failure(attempted_files),
                            BuildBudgetDecision::Blocked
                        ) {
                            budget_blocked = true;
                        }
                        if opts.fail_fast {
                            return Err(anyhow::anyhow!(
                                "parsing '{rel_str}' failed: {msg} (--fail-fast)"
                            ));
                        }
                    }
                }

                if budget_blocked {
                    break;
                }
            }

            let batch_parsed_count = if opts.dry_run {
                dry_batch_len
            } else {
                prepared_batch.len()
            };

            if !prepared_batch.is_empty() && !opts.dry_run {
                let parser_keys: Vec<Option<String>> = prepared_batch
                    .iter()
                    .map(|p| {
                        registry
                            .language_for(&p.parsed_file.path)
                            .and_then(|language| atlas_parser::language_cache_key(&language))
                    })
                    .collect();
                let entries: Vec<(
                    &PreparedFileWrite,
                    Option<&atlas_core::PackageOwner>,
                    Option<&str>,
                )> = prepared_batch
                    .iter()
                    .zip(parser_keys.iter())
                    .map(|(p, parser_key)| {
                        (
                            p,
                            owners.owner_for_path(&p.parsed_file.path),
                            parser_key.as_deref(),
                        )
                    })
                    .collect();
                let written = store
                    .write_prepared_fresh_batch_in_txn_with_fts(
                        &source_repo_id,
                        &entries,
                        deferred_indexes,
                    )
                    .context("cannot store parsed files")?;
                total_nodes += written.nodes_written;
                total_edges += written.edges_written;
                if written.chunk_upsert_failed {
                    chunk_upsert_failures += 1;
                }
            }

            if let Some(cb) = &opts.progress {
                cb(BuildProgressEvent::BatchCompleted {
                    parsed_batch: batch_parsed_count,
                    total_parsed: parsed_count,
                    total_files: candidates.len(),
                });
            }

            if budget_blocked {
                break;
            }
        }
        Ok(())
    })();

    drop(rx);
    let _ = parse_worker.join();

    if let Err(err) = write_loop_res {
        if !opts.dry_run {
            let _ = store.rollback_transaction();
            if deferred_indexes {
                let _ = store.finish_deferred_bulk_indexes(false);
            }
        }
        return Err(err);
    }

    if !opts.dry_run {
        store
            .commit_bulk_write_transaction()
            .context("cannot commit bulk build transaction")?;
        if deferred_indexes {
            store
                .finish_deferred_node_indexes(true)
                .context("cannot rebuild node/file indexes and FTS5 after bulk build")?;
        }
    }

    drop(_parse_span);

    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "package_owners",
            });
        }
        if let Err(err) = refresh_owner_graphs(
            store,
            repo_root,
            &owners,
            &source_repo_id,
            opts.namespace_qualified_names,
        ) {
            if deferred_indexes {
                let _ = store.finish_deferred_edge_indexes();
            }
            return Err(err).context("cannot refresh package/workspace nodes");
        }
    }

    let mut import_edges = crate::import_edges::ImportEdgeSummary::default();
    let mut heritage = crate::heritage::HeritageSummary::default();
    let mut mention_resolved = 0usize;
    let mut mention_ambiguous = 0usize;
    let mut warnings = Vec::new();
    let (budget_counters, budget_report) = budget.finish();

    if !opts.dry_run {
        // Load one shared repo node snapshot for import, heritage, reference,
        // and doc-mention passes (none of which mutate the `nodes` table).
        let post_snapshot =
            crate::post_process_snapshot::RepoNodeSnapshot::load(store, repo_root, &source_repo_id)
                .ok();

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "import_edges",
            });
        }
        let import_res = match post_snapshot.as_ref() {
            Some(snap) => crate::import_edges::refresh_import_edges_with_snapshot(
                store,
                repo_root,
                &source_repo_id,
                snap,
                None,
            )
            .map(|(summary, _)| summary),
            None => crate::import_edges::refresh_import_edges(store, repo_root, &source_repo_id),
        };
        match import_res {
            Ok(summary) => import_edges = summary,
            Err(err) => {
                tracing::warn!("import-edge resolution failed during build: {err:#}");
            }
        }

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted { phase: "heritage" });
        }
        let heritage_res = match post_snapshot.as_ref() {
            Some(snap) => crate::heritage::refresh_heritage_edges_with_snapshot(
                store,
                repo_root,
                &source_repo_id,
                snap,
                None,
            )
            .map(|(summary, _)| summary),
            None => crate::heritage::refresh_heritage_edges(store, repo_root, &source_repo_id),
        };
        match heritage_res {
            Ok(summary) => heritage = summary,
            Err(err) => {
                tracing::warn!("heritage-edge resolution failed during build: {err:#}");
            }
        }

        if !resolved_paths.is_empty() {
            if let Some(cb) = &opts.progress {
                cb(BuildProgressEvent::PostProcessStarted {
                    phase: "call_targets",
                });
            }
            match crate::call_resolution::reconcile_call_targets_with_config(
                store,
                repo_root,
                &source_repo_id,
                &resolved_paths,
                post_snapshot.as_ref().map(|snap| &snap.resolver_config),
            ) {
                Ok(reconcile) => {
                    tracing::debug!(
                        touched_files = reconcile.touched_files,
                        "call-target reconcile complete"
                    );
                    reachability = reconcile.reachability;
                }
                Err(err) => {
                    call_target_reconcile_failures += 1;
                    tracing::warn!("late call-target resolution failed during build: {err:#}");
                }
            }
        }

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "reference_edges",
            });
        }
        let reference_enabled = crate::Config::load(&crate::paths::atlas_dir(repo_root.as_str()))
            .map(|config| config.graph.reference_edges)
            .unwrap_or(true);
        let ref_res = match post_snapshot.as_ref() {
            Some(snap) => crate::reference_edges::apply_reference_edges_with_snapshot(
                store,
                repo_root,
                &source_repo_id,
                reference_enabled,
                snap,
                None,
            )
            .map(|(summary, _)| summary),
            None => crate::reference_edges::apply_reference_edges(
                store,
                repo_root,
                &source_repo_id,
                reference_enabled,
            ),
        };
        match ref_res {
            Ok(summary) => tracing::debug!(
                files = summary.files,
                edges = summary.edges,
                unresolved = summary.unresolved,
                "reference edges complete"
            ),
            Err(err) => tracing::warn!("reference-edge pass failed during build: {err:#}"),
        }

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "doc_mentions",
            });
        }
        let mention_res = match post_snapshot.as_ref() {
            Some(snap) => crate::doc_mentions::refresh_doc_mentions_with_snapshot(
                store,
                repo_root,
                &source_repo_id,
                snap,
                None,
            )
            .map(|(summary, _)| summary),
            None => crate::doc_mentions::refresh_doc_mentions(store, repo_root, &source_repo_id),
        };
        match mention_res {
            Ok(summary) => {
                mention_resolved = summary.resolved;
                mention_ambiguous = summary.ambiguous;
            }
            Err(err) => warnings.push(format!("doc mention resolution degraded: {err:#}")),
        }

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "fold_duplicates",
            });
        }
        if deferred_indexes {
            store
                .create_deferred_edge_order_index()
                .context("cannot create idx_edges_order before duplicate edge fold")?;
        }
        match store.fold_duplicate_edges_for_repo(&source_repo_id) {
            Ok(fold) => {
                tracing::debug!(
                    groups_folded = fold.groups_folded,
                    rows_removed = fold.rows_removed,
                    "duplicate edge fold complete"
                );
            }
            Err(err) => warnings.push(format!("duplicate edge folding degraded: {err:#}")),
        }
        if deferred_indexes {
            store
                .finish_deferred_edge_indexes()
                .context("cannot recreate deferred edge indexes after duplicate fold")?;
        }
    }
    if chunk_upsert_failures > 0 {
        let suffix = if chunk_upsert_failures == 1 { "" } else { "s" };
        warnings.push(format!(
            "retrieval chunk indexing degraded ({chunk_upsert_failures} failure{suffix})"
        ));
    }
    if call_target_reconcile_failures > 0 {
        let suffix = if call_target_reconcile_failures == 1 {
            ""
        } else {
            "s"
        };
        warnings.push(format!(
            "call target reconciliation degraded ({call_target_reconcile_failures} failure{suffix})"
        ));
    }

    let coverage = crate::coverage::coverage_from_scan(coverage_scan, store, &source_repo_id);
    let summary = BuildSummary {
        scanned,
        skipped_unsupported,
        skipped_unchanged,
        parsed: parsed_count,
        parse_errors,
        chunk_upsert_failures,
        call_target_reconcile_failures,
        mention_resolved,
        mention_ambiguous,
        imports: import_edges,
        heritage,
        files_scanned: coverage.files_scanned,
        files_represented: coverage.files_represented,
        unclassified_top_extensions: coverage.unclassified_top_extensions.clone(),
        nodes_inserted: total_nodes,
        edges_inserted: total_edges,
        warnings,
        budget_counters,
        budget: budget_report,
        reachability,
        backup: backup_info,
        elapsed_ms: started.elapsed().as_millis(),
    };

    // Record the synced git ref on clean runs so a later default `atlas
    // update` can diff against it and pick up committed changes. Degraded
    // runs keep any previous ref so a subsequent update re-diffs broadly.
    if !opts.dry_run
        && !summary.is_degraded()
        && let Some(head) = head_ref(repo_root)
    {
        if let Err(error) = store.set_last_indexed_ref(repo_root.as_str(), &source_repo_id, &head) {
            tracing::warn!("cannot record indexed ref: {error:#}");
        }
        if let Err(error) = store.set_built_at_commit(repo_root.as_str(), &source_repo_id, &head) {
            tracing::warn!("cannot record built commit: {error:#}");
        }
    }

    if !opts.dry_run {
        let fingerprint = crate::parser_fingerprint::compute(&opts.external_parsers);
        store
            .set_parser_fingerprint(&source_repo_id, &fingerprint)
            .context("cannot record parser fingerprint")?;
        let cov_key = crate::coverage::coverage_cache_key(&fingerprint, &opts.extension_language);
        crate::coverage::persist_coverage_cache(store, &source_repo_id, &cov_key, &coverage);
        if let Err(error) = store.finish_bulk_build() {
            tracing::warn!("cannot finish bulk WAL checkpoint after build: {error:#}");
        }
    }

    if let Some(cb) = &opts.progress {
        cb(BuildProgressEvent::Finished);
    }

    Ok(summary)
}

/// Detect and return the repo root for `start_dir`, delegating to git.
///
/// Convenience wrapper exposed for callers that only have a raw path string.
#[allow(dead_code)]
pub fn resolve_repo_root(start_dir: &str) -> Result<camino::Utf8PathBuf> {
    find_repo_root(Utf8Path::new(start_dir)).context("cannot find git repo root")
}

#[cfg(test)]
mod tests;
