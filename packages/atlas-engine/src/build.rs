//! Full-build pipeline: scan tracked files, parse, persist to SQLite.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::time::Instant;

use anyhow::{Context, Result};
use atlas_core::{BudgetReport, BuildUpdateBudgetCounters, model::ParsedFile};
use atlas_parser::{ExternalParserConfig, ParserRegistry};
use atlas_repo::{
    collect_supported_files_with_stats, discover_package_owners, find_repo_root, hash_file,
    head_ref, stable_repo_id,
};
use atlas_store_sqlite::Store;
use camino::Utf8Path;
use rayon::prelude::*;

use crate::annotate::{annotate_parsed_file_owner, annotate_parsed_file_repo};
use crate::build_budget::{BuildBudgetDecision, BuildBudgetTracker};
use crate::call_resolution::reconcile_call_targets;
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
pub fn build_graph(
    repo_root: &Utf8Path,
    db_path: &str,
    opts: &BuildOptions,
) -> Result<BuildSummary> {
    let started = Instant::now();
    let mut budget = BuildBudgetTracker::new(opts.budget);

    let _ = crate::history_migrate::isolate_history_database(db_path);
    let mut store =
        Store::open(db_path).with_context(|| format!("cannot open database at {db_path}"))?;
    let backup_info = crate::backup::pre_write_backup(&store, db_path, &opts.backup, opts.dry_run)?;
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
        for path in store
            .file_paths_with_prefix_for_repo(&source_repo_id, "")
            .context("cannot list existing graph files")?
        {
            store
                .delete_file_graph_for_repo(&source_repo_id, &path)
                .with_context(|| format!("cannot clear stale graph for '{path}'"))?;
        }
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

    let (all_files, scan_stats) = collect_supported_files_with_stats(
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

    type Candidate = (String, camino::Utf8PathBuf, String);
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

        let hash = match hash_file(&abs_path) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("hashing '{}' failed: {e}", rel_str);
                parse_errors += 1;
                if opts.fail_fast {
                    return Err(e.context(format!("hashing '{rel_str}' failed (--fail-fast)")));
                }
                continue;
            }
        };
        let parser_key = registry
            .language_for(&rel_str)
            .and_then(|language| atlas_parser::language_cache_key(&language));

        if stored_hashes.get(&rel_str).is_some_and(|h| h == &hash)
            && stored_parser_keys.get(&rel_str) == parser_key.as_ref()
        {
            skipped_unchanged += 1;
            continue;
        }

        candidates.push((rel_str, abs_path, hash));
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

    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<(String, Result<ParsedFile, String>)>>(2);

    let candidates_chunks: Vec<Vec<(String, camino::Utf8PathBuf, String)>> = candidates
        .chunks(opts.batch_size)
        .map(|c| c.to_vec())
        .collect();
    let repo_root_str = repo_root.as_str().to_owned();
    let source_repo_id_buf = source_repo_id.clone();
    let namespace_qn = opts.namespace_qualified_names;
    let owners_clone = owners.clone();
    let registry_worker = std::sync::Arc::clone(&registry);

    let parse_worker = std::thread::spawn(move || {
        for chunk in candidates_chunks {
            let results: Vec<(String, Result<ParsedFile, String>)> = chunk
                .par_iter()
                .map(|(rel_str, abs_path, hash)| {
                    let source = match fs::read(abs_path.as_std_path()) {
                        Ok(b) => b,
                        Err(e) => return (rel_str.clone(), Err(format!("read error: {e}"))),
                    };
                    match registry_worker.parse_checked(rel_str, hash, &source, None) {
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
                            (rel_str.clone(), Ok(pf))
                        }
                        Ok(None) => (rel_str.clone(), Err("unsupported (skipped)".into())),
                        Err(msg) => (rel_str.clone(), Err(msg)),
                    }
                })
                .collect();
            if tx.send(results).is_err() {
                break;
            }
        }
    });

    while let Ok(results) = rx.recv() {
        if matches!(
            budget.maybe_stop_for_time(started),
            BuildBudgetDecision::Degraded
        ) {
            break;
        }

        let mut parsed_files: Vec<ParsedFile> = Vec::with_capacity(results.len());
        for (rel_str, outcome) in results {
            attempted_files += 1;
            match outcome {
                Ok(pf) => {
                    parsed_count += 1;
                    resolved_paths.push(pf.path.clone());
                    parsed_files.push(pf);
                }
                Err(msg) if msg == "unsupported (skipped)" => {
                    skipped_unsupported += 1;
                }
                Err(msg) => {
                    tracing::warn!("parsing '{}' failed: {msg}", rel_str);
                    parse_errors += 1;
                    if matches!(
                        budget.note_parse_failure(attempted_files),
                        BuildBudgetDecision::Blocked
                    ) {
                        budget_blocked = true;
                    }
                    if opts.fail_fast {
                        drop(rx);
                        let _ = parse_worker.join();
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

        if !parsed_files.is_empty() && !opts.dry_run {
            // Single-connection persistence phase: DB writes happen while
            // the parse worker parses the next batch.
            let (n, e) = store
                .replace_files_transactional_for_repo(&source_repo_id, &parsed_files)
                .context("cannot store parsed files")?;
            store.begin_transaction()?;
            let metadata_res = (|| -> Result<()> {
                for pf in &parsed_files {
                    store
                        .upsert_file_owner_for_repo(
                            &source_repo_id,
                            &pf.path,
                            owners.owner_for_path(&pf.path),
                        )
                        .with_context(|| format!("cannot store owner metadata for {}", pf.path))?;
                    if let Some(parser_key) = registry
                        .language_for(&pf.path)
                        .and_then(|language| atlas_parser::language_cache_key(&language))
                    {
                        store
                            .set_file_parser_key_for_repo(&source_repo_id, &pf.path, &parser_key)
                            .with_context(|| format!("cannot store parser key for {}", pf.path))?;
                    }
                }
                Ok(())
            })();
            if let Err(err) = metadata_res {
                let _ = store.rollback_transaction();
                return Err(err);
            }
            store.commit_transaction()?;
            total_nodes += n;
            total_edges += e;

            // Index chunk text for retrieval (embeddings generated separately).
            if let Err(err) = store.replace_chunks_for_parsed_files(&source_repo_id, &parsed_files)
            {
                chunk_upsert_failures += 1;
                tracing::warn!("chunk batch upsert failed: {err:#}");
            }
        }

        if opts.dry_run {
            total_nodes += parsed_files.iter().map(|pf| pf.nodes.len()).sum::<usize>();
            total_edges += parsed_files.iter().map(|pf| pf.edges.len()).sum::<usize>();
        }

        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::BatchCompleted {
                parsed_batch: parsed_files.len(),
                total_parsed: parsed_count,
                total_files: candidates.len(),
            });
        }

        if budget_blocked {
            break;
        }
    }
    let _ = parse_worker.join();

    drop(_parse_span);

    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "package_owners",
            });
        }
        refresh_owner_graphs(
            &mut store,
            repo_root,
            &owners,
            &source_repo_id,
            opts.namespace_qualified_names,
        )
        .context("cannot refresh package/workspace nodes")?;
    }

    let mut import_edges = crate::import_edges::ImportEdgeSummary::default();
    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "import_edges",
            });
        }
        match crate::import_edges::refresh_import_edges(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => import_edges = summary,
            Err(err) => {
                tracing::warn!("import-edge resolution failed during build: {err:#}");
            }
        }
    }

    let mut heritage = crate::heritage::HeritageSummary::default();
    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted { phase: "heritage" });
        }
        match crate::heritage::refresh_heritage_edges(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => heritage = summary,
            Err(err) => {
                tracing::warn!("heritage-edge resolution failed during build: {err:#}");
            }
        }
    }

    if !resolved_paths.is_empty() && !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "call_targets",
            });
        }
        match reconcile_call_targets(&mut store, repo_root, &source_repo_id, &resolved_paths) {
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

    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "reference_edges",
            });
        }
        let reference_enabled = crate::Config::load(&crate::paths::atlas_dir(repo_root.as_str()))
            .map(|config| config.graph.reference_edges)
            .unwrap_or(true);
        match crate::reference_edges::apply_reference_edges(
            &mut store,
            repo_root,
            &source_repo_id,
            reference_enabled,
        ) {
            Ok(summary) => tracing::debug!(
                files = summary.files,
                edges = summary.edges,
                unresolved = summary.unresolved,
                "reference edges complete"
            ),
            Err(err) => tracing::warn!("reference-edge pass failed during build: {err:#}"),
        }
    }

    let (budget_counters, budget_report) = budget.finish();
    let mut warnings = Vec::new();
    let mut mention_resolved = 0usize;
    let mut mention_ambiguous = 0usize;
    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "doc_mentions",
            });
        }
        match crate::doc_mentions::refresh_doc_mentions(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => {
                mention_resolved = summary.resolved;
                mention_ambiguous = summary.ambiguous;
            }
            Err(err) => warnings.push(format!("doc mention resolution degraded: {err:#}")),
        }
    }
    if !opts.dry_run {
        if let Some(cb) = &opts.progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "fold_duplicates",
            });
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

    let coverage = crate::coverage::measure_coverage(repo_root, &registry, &store, &source_repo_id)
        .unwrap_or_default();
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
        unclassified_top_extensions: coverage.unclassified_top_extensions,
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
