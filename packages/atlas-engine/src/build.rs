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

    let mut store =
        Store::open(db_path).with_context(|| format!("cannot open database at {db_path}"))?;
    let backup_info = crate::backup::pre_write_backup(&store, db_path, &opts.backup, opts.dry_run)?;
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
    let owners = discover_package_owners(repo_root).context("cannot discover package owners")?;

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

    for chunk in candidates.chunks(opts.batch_size) {
        if matches!(
            budget.maybe_stop_for_time(started),
            BuildBudgetDecision::Degraded
        ) {
            break;
        }

        // SQLite work stays outside this Rayon closure. Workers only read and
        // parse files; `Store` writes happen sequentially after collection.
        let results: Vec<(String, Result<ParsedFile, String>)> = chunk
            .par_iter()
            .map(|(rel_str, abs_path, hash)| {
                let source = match fs::read(abs_path.as_std_path()) {
                    Ok(b) => b,
                    Err(e) => return (rel_str.clone(), Err(format!("read error: {e}"))),
                };
                match registry.parse_checked(rel_str, hash, &source, None) {
                    Ok(Some((mut pf, _tree))) => {
                        annotate_parsed_file_owner(&mut pf, owners.owner_for_path(rel_str));
                        annotate_parsed_file_repo(
                            &mut pf,
                            &source_repo_id,
                            repo_root.as_str(),
                            opts.namespace_qualified_names,
                        );
                        (rel_str.clone(), Ok(pf))
                    }
                    Ok(None) => (rel_str.clone(), Err("unsupported (skipped)".into())),
                    Err(msg) => (rel_str.clone(), Err(msg)),
                }
            })
            .collect();

        let mut parsed_files: Vec<ParsedFile> = Vec::with_capacity(chunk.len());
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
            // Single-connection persistence phase: DB writes happen after the
            // parallel parse batch completes.
            let (n, e) = store
                .replace_files_transactional_for_repo(&source_repo_id, &parsed_files)
                .context("cannot store parsed files")?;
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

        if budget_blocked {
            break;
        }
    }

    drop(_parse_span);

    if !opts.dry_run {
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
        match crate::import_edges::refresh_import_edges(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => import_edges = summary,
            Err(err) => {
                tracing::warn!("import-edge resolution failed during build: {err:#}");
            }
        }
    }

    let mut heritage = crate::heritage::HeritageSummary::default();
    if !opts.dry_run {
        match crate::heritage::refresh_heritage_edges(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => heritage = summary,
            Err(err) => {
                tracing::warn!("heritage-edge resolution failed during build: {err:#}");
            }
        }
    }

    if !resolved_paths.is_empty() && !opts.dry_run {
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
        match crate::doc_mentions::refresh_doc_mentions(&mut store, repo_root, &source_repo_id) {
            Ok(summary) => {
                mention_resolved = summary.resolved;
                mention_ambiguous = summary.ambiguous;
            }
            Err(err) => warnings.push(format!("doc mention resolution degraded: {err:#}")),
        }
    }
    if !opts.dry_run {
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
mod tests {
    use super::*;
    use atlas_core::{BudgetStatus, Node, NodeId, NodeKind};
    use atlas_parser::{ExternalParserConfig, ExternalSymbolRule};
    use atlas_store_sqlite::Store;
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

    /// Copy the vendored tree-sitter-rust grammar C sources into a tempdir so
    /// the loader compiles it (same path a user grammar checkout would take).
    fn external_rust_grammar() -> (tempfile::TempDir, camino::Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("grammar").join("src");
        std::fs::create_dir_all(&src_dir).unwrap();

        let registry_dir = std::path::PathBuf::from(env!("CARGO_HOME")).join("registry/src");
        let mut found = None;
        for vendor_dir in std::fs::read_dir(&registry_dir).unwrap() {
            let vendor_dir = vendor_dir.unwrap().path();
            if !vendor_dir.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(&vendor_dir).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("tree-sitter-rust-")
                    && entry.path().join("src/parser.c").exists()
                {
                    found = Some(entry.path().join("src"));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let src = found.unwrap_or_else(|| {
            panic!(
                "vendored tree-sitter-rust grammar source not found under {}",
                registry_dir.display()
            )
        });
        for file in ["parser.c", "scanner.c", "grammar.json", "node-types.json"] {
            std::fs::copy(src.join(file), src_dir.join(file)).unwrap();
        }
        std::fs::create_dir_all(src_dir.join("tree_sitter")).unwrap();
        for entry in std::fs::read_dir(src.join("tree_sitter")).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(
                entry.path(),
                src_dir.join("tree_sitter").join(entry.file_name()),
            )
            .unwrap();
        }
        let root =
            camino::Utf8PathBuf::from(dir.path().join("grammar").to_string_lossy().into_owned());
        (dir, root)
    }

    #[test]
    fn build_graph_parses_external_language_from_config() {
        let (_grammar_dir, grammar_root) = external_rust_grammar();
        let lib_cache = tempfile::tempdir().unwrap();
        let external = ExternalParserConfig {
            language_name: "rust".to_owned(),
            extensions: vec!["myrs".to_owned()],
            grammar_dir: Some(grammar_root.to_string()),
            grammar_lib_dir: Some(lib_cache.path().to_string_lossy().into_owned()),
            symbols: vec![ExternalSymbolRule {
                tree_kind: "function_item".to_owned(),
                node_kind: NodeKind::Function,
                name_field: "name".to_owned(),
                params_field: None,
                return_type_field: None,
                modifier_node_kinds: Vec::new(),
            }],
            call_node_kinds: Vec::new(),
            ..Default::default()
        };

        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        git(repo_root, &["init", "--quiet"]);
        std::fs::write(
            repo_root.join("main.myrs"),
            "fn hello() -> i32 {\n    1\n}\n",
        )
        .unwrap();
        git(repo_root, &["add", "main.myrs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![external],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();
        assert_eq!(summary.parsed, 1, "external-language file must be parsed");

        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let sigs = store.node_signatures_by_file("main.myrs").unwrap();
        assert!(
            sigs.contains_key("main.myrs::function::hello"),
            "external-language symbol must be in the graph"
        );
    }

    #[test]
    fn build_graph_dispatches_extension_aliases_to_target_language() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        git(repo_root, &["init", "--quiet"]);
        std::fs::create_dir_all(repo_root.join("templates")).unwrap();
        std::fs::write(
            repo_root.join("templates/item.tmpl"),
            "fn item() -> i32 {\n    1\n}\n",
        )
        .unwrap();
        git(repo_root, &["add", "templates/item.tmpl"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: Vec::new(),
                extension_language: std::collections::BTreeMap::from([(
                    "tmpl".to_owned(),
                    "rust".to_owned(),
                )]),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        assert_eq!(summary.parsed, 1, "aliased extension must be parsed");
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let sigs = store
            .node_signatures_by_file("templates/item.tmpl")
            .unwrap();
        assert!(
            sigs.contains_key("templates/item.tmpl::fn::item"),
            "alias must dispatch through the rust handler: {sigs:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn build_graph_counts_plugin_failures_as_parse_errors() {
        let external = ExternalParserConfig {
            language_name: "custom".to_owned(),
            extensions: vec!["cust".to_owned()],
            command: Some("printf".to_owned()),
            args: vec!["not json".to_owned()],
            ..Default::default()
        };

        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("main.cust"), "fn hello() {}\n").unwrap();
        git(repo_root, &["add", "main.cust"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: false,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![external],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .expect("plugin failure is a per-file parse error, not a build abort");
        assert_eq!(
            summary.parsed, 0,
            "parsed={} parse_errors={} unsupported={}",
            summary.parsed, summary.parse_errors, summary.skipped_unsupported
        );
        assert_eq!(summary.parse_errors, 1);
    }

    #[test]
    fn build_graph_records_indexed_ref_after_clean_build() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
        git(repo_root, &["add", "a.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions::default(),
        )
        .unwrap();

        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let head = head_ref(Utf8Path::from_path(repo_root).unwrap()).unwrap();
        assert_eq!(
            store
                .last_indexed_ref(repo_root.to_str().unwrap())
                .unwrap()
                .as_deref(),
            Some(head.as_str()),
            "clean full build must record the synced HEAD ref"
        );
    }

    #[test]
    fn build_graph_replaces_same_hash_stale_file_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(
            repo_root.join("lib.rs"),
            "pub struct Greeter;\nimpl Greeter { pub fn greet(&self) {} }\n",
        )
        .unwrap();
        git(repo_root, &["add", "lib.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let lib_path = repo_root.join("lib.rs");
        let file_path = Utf8Path::from_path(&lib_path).unwrap();
        let file_hash = atlas_repo::hash_file(file_path).unwrap();
        let source_repo_id = atlas_repo::stable_repo_id(Utf8Path::from_path(repo_root).unwrap());

        let mut store = Store::open(db_path.to_str().unwrap()).unwrap();
        store
            .replace_file_graph_for_repo(
                &source_repo_id,
                "lib.rs",
                &file_hash,
                Some("rust"),
                None,
                &[Node {
                    id: NodeId::UNSET,
                    kind: NodeKind::Function,
                    name: "stale".to_owned(),
                    qualified_name: "lib.rs::fn::stale".to_owned(),
                    file_path: "lib.rs".to_owned(),
                    line_start: 1,
                    line_end: 1,
                    language: "rust".to_owned(),
                    parent_name: Some("lib.rs".to_owned()),
                    params: Some("()".to_owned()),
                    return_type: None,
                    modifiers: None,
                    is_test: false,
                    file_hash: file_hash.clone(),
                    extra_json: serde_json::Value::Null,
                    repo_provenance: None,
                }],
                &[],
            )
            .unwrap();

        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        assert_eq!(
            summary.skipped_unchanged, 0,
            "full build must not skip stored hashes"
        );
        assert_eq!(summary.parsed, 1, "full build must reparse tracked files");

        let refreshed = Store::open(db_path.to_str().unwrap()).unwrap();
        let qnames = refreshed.node_signatures_by_file("lib.rs").unwrap();
        assert!(!qnames.contains_key("lib.rs::fn::stale"));
        assert!(qnames.contains_key("lib.rs::struct::Greeter"));
        assert!(qnames.contains_key("lib.rs::method::Greeter::greet"));
        assert!(refreshed.dangling_edges(20).unwrap().is_empty());
        assert!(
            refreshed
                .find_repo_id(repo_root.to_str().unwrap())
                .unwrap()
                .is_some(),
            "full build must register repo root in repos table"
        );
    }

    #[test]
    fn parser_key_drift_reparses_only_affected_language() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo_root.join("b.go"), "package main\n\nfunc B() {}\n").unwrap();
        git(repo_root, &["add", "a.rs", "b.go"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let utf8_root = Utf8Path::from_path(repo_root).unwrap();
        let first = build_graph(
            utf8_root,
            db_path.to_str().unwrap(),
            &BuildOptions::default(),
        )
        .unwrap();
        assert_eq!(first.parsed, 2, "first build parses every tracked file");

        let source_repo_id = atlas_repo::stable_repo_id(utf8_root);
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        store
            .set_file_parser_key_for_repo(&source_repo_id, "a.rs", "rust:r0:a0")
            .unwrap();
        drop(store);

        // Dry-run keeps the full-build wipe out of the way so hash+parser_key
        // reuse is observable without changing full-build semantics.
        let opts = BuildOptions {
            dry_run: true,
            ..BuildOptions::default()
        };
        let second = build_graph(utf8_root, db_path.to_str().unwrap(), &opts).unwrap();
        assert_eq!(
            second.skipped_unchanged, 1,
            "untouched language must reuse its stored row"
        );
        assert_eq!(
            second.parsed, 1,
            "only the language whose extractor key drifted must re-extract"
        );
    }

    #[test]
    fn build_backup_failure_aborts_before_graph_write_and_no_backup_proceeds() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
        git(repo_root, &["add", "a.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let utf8_root = Utf8Path::from_path(repo_root).unwrap();
        build_graph(
            utf8_root,
            db_path.to_str().unwrap(),
            &BuildOptions::default(),
        )
        .unwrap();

        let backups = repo_root.join("backups");
        if backups.is_dir() {
            std::fs::remove_dir_all(&backups).unwrap();
        }
        std::fs::write(&backups, b"not a directory").unwrap();

        let error = build_graph(
            utf8_root,
            db_path.to_str().unwrap(),
            &BuildOptions::default(),
        )
        .expect_err("backup failure must abort the build");
        assert!(
            format!("{error:#}").to_ascii_lowercase().contains("backup"),
            "error must name the backup step: {error:#}"
        );
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        assert!(
            !store.node_signatures_by_file("a.rs").unwrap().is_empty(),
            "backup must run before the first graph write"
        );
        drop(store);

        std::fs::remove_file(&backups).unwrap();
        let opts = BuildOptions {
            backup: crate::backup::BackupPolicy::disabled(),
            ..BuildOptions::default()
        };
        build_graph(utf8_root, db_path.to_str().unwrap(), &opts)
            .expect("--no-backup must let the build proceed");
        assert!(
            !backups.exists(),
            "disabled backup policy must not create a backup directory"
        );
    }

    #[test]
    fn build_graph_marks_partial_when_max_files_per_run_hit() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo_root.join("b.rs"), "pub fn b() {}\n").unwrap();
        git(repo_root, &["add", "a.rs", "b.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let budget = BuildRunBudget {
            max_files_per_run: 1,
            max_parse_failure_ratio_bps: 10_000,
            ..BuildRunBudget::default()
        };
        let db_path = repo_root.join("worldtree.db");

        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget,
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        assert_eq!(summary.budget.budget_status, BudgetStatus::PartialResult);
        assert_eq!(summary.budget_counters.files_accepted, 1);
        assert_eq!(
            summary.budget_counters.budget_stop_reason.as_deref(),
            Some("max_files_per_run")
        );
        assert_eq!(summary.parsed, 1);
    }

    #[test]
    fn build_graph_marks_partial_when_total_byte_budget_hit() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn a() { let _x = 1; }\n").unwrap();
        std::fs::write(repo_root.join("b.rs"), "pub fn b() { let _y = 2; }\n").unwrap();
        git(repo_root, &["add", "a.rs", "b.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let first_size = std::fs::metadata(repo_root.join("a.rs")).unwrap().len();
        let budget = BuildRunBudget {
            max_total_bytes_per_run: first_size,
            max_parse_failure_ratio_bps: 10_000,
            ..BuildRunBudget::default()
        };
        let db_path = repo_root.join("worldtree.db");

        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget,
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        assert_eq!(summary.budget.budget_status, BudgetStatus::PartialResult);
        assert_eq!(summary.budget_counters.files_accepted, 1);
        assert_eq!(summary.budget_counters.files_skipped_by_byte_budget, 1);
        assert_eq!(summary.budget_counters.bytes_accepted, first_size);
        assert_eq!(
            summary.budget_counters.budget_stop_reason.as_deref(),
            Some("max_total_bytes_per_run")
        );
    }

    // --- parallel parse → sequential write boundary --------------------------
    //
    // Verifies that the full build pipeline collects all parallel parse results
    // before writing anything to the store.  A batch_size of 1 forces the
    // Rayon closure to run once per file; all resulting `ParsedFile` values are
    // collected into `results` before the sequential store write phase begins.
    // Every parsed function node must appear in the store after the build
    // completes, regardless of which Rayon thread produced it.
    #[test]
    fn build_parallel_parse_completes_before_store_write() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();

        git(repo_root, &["init", "--quiet"]);
        std::fs::write(repo_root.join("a.rs"), "pub fn alpha() {}\n").unwrap();
        std::fs::write(repo_root.join("b.rs"), "pub fn beta() {}\n").unwrap();
        std::fs::write(repo_root.join("c.rs"), "pub fn gamma() {}\n").unwrap();
        git(repo_root, &["add", "a.rs", "b.rs", "c.rs"]);
        git(repo_root, &["commit", "--quiet", "-m", "init"]);

        let db_path = repo_root.join("worldtree.db");
        let summary = build_graph(
            Utf8Path::from_path(repo_root).unwrap(),
            db_path.to_str().unwrap(),
            // batch_size=1 forces one file per Rayon batch; all results must
            // be collected before the sequential write phase processes them.
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 1,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        assert_eq!(summary.parsed, 3, "all three files must be parsed");

        // Every function from every parallel-parsed file must land in the store.
        // If any write phase ran before parse collection finished, nodes from
        // later batches would be missing.
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        assert!(
            store
                .node_signatures_by_file("a.rs")
                .unwrap()
                .contains_key("a.rs::fn::alpha"),
            "a.rs::fn::alpha must be in the store"
        );
        assert!(
            store
                .node_signatures_by_file("b.rs")
                .unwrap()
                .contains_key("b.rs::fn::beta"),
            "b.rs::fn::beta must be in the store"
        );
        assert!(
            store
                .node_signatures_by_file("c.rs")
                .unwrap()
                .contains_key("c.rs::fn::gamma"),
            "c.rs::fn::gamma must be in the store"
        );
    }

    #[test]
    fn build_summary_marks_degraded_for_chunk_failures() {
        let summary = BuildSummary {
            chunk_upsert_failures: 1,
            ..BuildSummary::default()
        };

        assert!(summary.is_degraded());
    }

    #[test]
    fn build_graph_namespaces_qualified_name_collisions_across_repos() {
        let root_a = tempfile::tempdir().unwrap();
        let root_b = tempfile::tempdir().unwrap();
        let repo_a = root_a.path();
        let repo_b = root_b.path();

        git(repo_a, &["init", "--quiet"]);
        git(repo_b, &["init", "--quiet"]);
        std::fs::create_dir_all(repo_a.join("src")).unwrap();
        std::fs::create_dir_all(repo_b.join("src")).unwrap();
        std::fs::write(repo_a.join("src/lib.rs"), "pub fn helper() {}\n").unwrap();
        std::fs::write(repo_b.join("src/lib.rs"), "pub fn helper() {}\n").unwrap();
        git(repo_a, &["add", "."]);
        git(repo_b, &["add", "."]);
        git(repo_a, &["commit", "--quiet", "-m", "repo a"]);
        git(repo_b, &["commit", "--quiet", "-m", "repo b"]);

        let db_dir = tempfile::tempdir().unwrap();
        let db_path = db_dir.path().join("worldtree.db");
        let repo_a_root =
            atlas_repo::canonical_filesystem_path(Utf8Path::from_path(repo_a).unwrap()).unwrap();
        let repo_b_root =
            atlas_repo::canonical_filesystem_path(Utf8Path::from_path(repo_b).unwrap()).unwrap();
        let repo_a_id = atlas_repo::stable_repo_id(repo_a_root.as_path());
        let repo_b_id = atlas_repo::stable_repo_id(repo_b_root.as_path());

        build_graph(
            Utf8Path::from_path(repo_a).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: Some(repo_a_id.clone()),
                namespace_qualified_names: true,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();
        build_graph(
            Utf8Path::from_path(repo_b).unwrap(),
            db_path.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: Some(repo_b_id.clone()),
                namespace_qualified_names: true,
                external_parsers: vec![],
                extension_language: std::collections::BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();

        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let node_a = store
            .node_by_qname(&format!("repo::{repo_a_id}::src/lib.rs::fn::helper"))
            .unwrap()
            .expect("repo a node");
        let node_b = store
            .node_by_qname(&format!("repo::{repo_b_id}::src/lib.rs::fn::helper"))
            .unwrap()
            .expect("repo b node");

        assert_eq!(node_a.file_path, "src/lib.rs");
        assert_eq!(node_b.file_path, "src/lib.rs");
        assert_eq!(node_a.extra_json["repo_id"], serde_json::json!(repo_a_id));
        assert_eq!(node_b.extra_json["repo_id"], serde_json::json!(repo_b_id));
        assert_ne!(node_a.qualified_name, node_b.qualified_name);
        assert!(
            store
                .file_hashes_for_repo(&repo_a_id)
                .unwrap()
                .contains_key("src/lib.rs"),
            "repo a file inventory must survive repo b build"
        );
        assert!(
            store
                .file_hashes_for_repo(&repo_b_id)
                .unwrap()
                .contains_key("src/lib.rs"),
            "repo b file inventory must coexist at same relative path"
        );
    }
}
