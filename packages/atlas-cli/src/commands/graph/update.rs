use crate::cli::{Cli, Command};
use anyhow::{Context, Result};
use atlas_adapters::{AdapterHooks, CliAdapter};
use atlas_engine::{BuildOptions, UpdateOptions, UpdateTarget, build_graph, update_graph};
use atlas_repo::{RepoRelationshipKind, changed_files, hash_file, stable_repo_id};
use atlas_store_sqlite::{BuildFinishStats, Store};
use camino::Utf8Path;

use super::super::{db_path, print_json, resolve_repo};
use super::build::{
    enabled_registration_targets, graph_recovery_mode, persist_build_recovery_metadata,
    rebuild_result_label, rebuild_strategy_label,
};
use super::{MultiRepoBudgetAggregate, print_summary_value};

/// Map an update target to `(canonical path, current hash)` entries and
/// invalidate experience edges that depend on them (VR4).
///
/// Deleted and old rename endpoints carry `None`, which marks dependent edges
/// `invalid`; modified and added endpoints carry the new hash, which marks
/// them `possibly_stale` until a later validation refreshes them.
fn invalidate_experience_edges_for_target(
    repo_root: &Utf8Path,
    db_path: &str,
    target: &UpdateTarget,
) -> Result<usize> {
    let hash_or_none = |path: &str| -> Option<String> { hash_file(&repo_root.join(path)).ok() };

    let changed: Vec<(String, Option<String>)> = match target {
        UpdateTarget::Files(paths) => paths
            .iter()
            .map(|path| (path.clone(), hash_or_none(path)))
            .collect(),
        UpdateTarget::Batch(changes) => changes
            .iter()
            .flat_map(|change| {
                let mut entries = Vec::new();
                if let Some(old_path) = change.old_path.as_ref() {
                    entries.push((old_path.clone(), None));
                }
                let hash = if change.change_type == atlas_core::model::ChangeType::Deleted {
                    None
                } else {
                    hash_or_none(&change.path)
                };
                entries.push((change.path.clone(), hash));
                entries
            })
            .collect(),
        other => {
            let diff_target = match other {
                UpdateTarget::Staged => atlas_repo::DiffTarget::Staged,
                UpdateTarget::BaseRef(base) => atlas_repo::DiffTarget::BaseRef(base.clone()),
                _ => atlas_repo::DiffTarget::WorkingTree,
            };
            let changes = changed_files(repo_root, &diff_target)?;
            changes
                .into_iter()
                .flat_map(|change| {
                    let mut entries = Vec::new();
                    if let Some(old_path) = change.old_path.as_ref() {
                        entries.push((old_path.clone(), None));
                    }
                    let hash = if change.change_type == atlas_core::model::ChangeType::Deleted {
                        None
                    } else {
                        hash_or_none(&change.path)
                    };
                    entries.push((change.path, hash));
                    entries
                })
                .collect()
        }
    };

    if changed.is_empty() {
        return Ok(0);
    }

    let session_db = atlas_engine::paths::session_db_path(db_path);
    let mut store = match atlas_session::SessionStore::open(&session_db) {
        Ok(store) => store,
        Err(_) => return Ok(0),
    };
    store
        .invalidate_experience_paths(repo_root.as_str(), &changed)
        .context("cannot invalidate experience edges")
}

fn update_state_for_summary(
    summary: &atlas_engine::UpdateSummary,
) -> atlas_store_sqlite::GraphBuildState {
    if matches!(
        summary.budget.budget_status,
        atlas_core::BudgetStatus::Blocked
    ) {
        atlas_store_sqlite::GraphBuildState::BuildFailed
    } else if summary.is_degraded() {
        atlas_store_sqlite::GraphBuildState::Degraded
    } else {
        atlas_store_sqlite::GraphBuildState::Built
    }
}

/// Embed every pending chunk after a successful update.
///
/// Runs in bounded batches so a large backlog does not load every chunk text
/// into memory at once. Stops when the backlog is drained or a batch makes no
/// progress (all remaining chunks failed).
fn embed_after_update(repo_root: &str, db_path: &str) -> Result<atlas_engine::EmbedChunkReport> {
    let mut combined = atlas_engine::EmbedChunkReport {
        provider: String::new(),
        model: String::new(),
        pending_chunks: 0,
        pending_chunks_selected: 0,
        embedded_chunks: 0,
        failed_chunks: 0,
        dimension: None,
        model_pulled: false,
        dry_run: false,
    };

    loop {
        let report = atlas_engine::embed_pending_chunks(
            repo_root,
            db_path,
            atlas_engine::EmbedChunkOptions {
                limit: atlas_engine::DEFAULT_EMBED_CHUNK_LIMIT,
                dry_run: false,
            },
        )
        .context("graph update succeeded, but embedding pending chunks failed")?;

        if combined.provider.is_empty() {
            combined.provider = report.provider.clone();
            combined.model = report.model.clone();
        }
        combined.pending_chunks = report.pending_chunks;
        combined.pending_chunks_selected += report.pending_chunks_selected;
        combined.embedded_chunks += report.embedded_chunks;
        combined.failed_chunks += report.failed_chunks;
        combined.model_pulled |= report.model_pulled;
        if report.dimension.is_some() {
            combined.dimension = report.dimension;
        }

        // Stop when drained, when the batch was partial, or when a chunk failed
        // after the client's own retries so failures are not counted twice.
        let processed = report.embedded_chunks + report.failed_chunks;
        if report.pending_chunks_selected < atlas_engine::DEFAULT_EMBED_CHUNK_LIMIT
            || processed == 0
            || report.failed_chunks > 0
        {
            break;
        }
    }

    Ok(combined)
}

/// Embedding is automatic when `[search.embedding] url` is configured.
///
/// A missing backend keeps build/update purely lexical. An invalid backend
/// config warns and disables the pass instead of failing the graph update,
/// because embeddings are optional retrieval data.
pub(super) fn auto_embed_enabled(config: &atlas_engine::Config) -> bool {
    match config.embedding_backend() {
        Ok(backend) => backend.is_some(),
        Err(error) => {
            eprintln!("warning: invalid embedding backend config; skipping auto-embed: {error:#}");
            false
        }
    }
}

pub(super) fn auto_embed_report(
    repo_root: &str,
    db_path: &str,
) -> Option<atlas_engine::EmbedChunkReport> {
    match embed_after_update(repo_root, db_path) {
        Ok(report) => Some(report),
        Err(error) => {
            eprintln!("warning: embeddings were not updated: {error:#}");
            None
        }
    }
}

pub(super) fn print_embed_report(report: &atlas_engine::EmbedChunkReport) {
    if report.model_pulled {
        println!("Downloaded embedding model {}.", report.model);
    }
    if report.pending_chunks_selected == 0 {
        println!("All chunks already have embeddings.");
        return;
    }
    println!(
        "Embedded {}/{} chunks ({} errors).",
        report.embedded_chunks, report.pending_chunks_selected, report.failed_chunks
    );
}

#[allow(clippy::too_many_arguments)]
fn run_registered_updates(
    cli: &Cli,
    registry_root: &Utf8Path,
    db_path: &str,
    config: &atlas_engine::Config,
    fail_fast: bool,
    dry_run: bool,
    selected_repo_id: Option<&str>,
    all_repos: bool,
    affected_repos: bool,
) -> Result<()> {
    let (registrations, excluded_manual) =
        enabled_registration_targets(registry_root, selected_repo_id, all_repos || affected_repos)?;
    let build_budget = config.build_run_budget()?;
    let mut results = Vec::new();
    let mut aggregate = MultiRepoBudgetAggregate {
        selected_repo_count: registrations.len(),
        excluded_manual_repo_count: excluded_manual,
        ..MultiRepoBudgetAggregate::default()
    };

    let no_backup = matches!(
        &cli.command,
        Command::Update {
            no_backup: true,
            ..
        }
    );
    if no_backup {
        eprintln!("Backup skipped (--no-backup)");
    }
    for registration in registrations {
        if !registration.root.exists() {
            aggregate.failed_repo_count += 1;
            aggregate.skipped_repo_count += 1;
            results.push(serde_json::json!({
                "repo_id": registration.repo_id,
                "display_alias": registration.display_alias,
                "status": "skipped",
                "ok": false,
                "error": "repo root missing",
            }));
            continue;
        }
        let target = match &cli.command {
            Command::Update {
                base,
                staged,
                files,
                ..
            } => {
                if !files.is_empty() && selected_repo_id.is_some() {
                    let normalized = files
                        .iter()
                        .map(|path| {
                            atlas_repo::normalize_repo_change_path(
                                registration.root.as_path(),
                                path,
                            )
                            .map(|resolved| resolved.canonical)
                            .with_context(|| format!("invalid explicit update path '{path}'"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    UpdateTarget::Files(normalized)
                } else if *staged {
                    UpdateTarget::Staged
                } else if let Some(base_ref) = base {
                    UpdateTarget::BaseRef(base_ref.clone())
                } else {
                    UpdateTarget::WorkingTree
                }
            }
            _ => UpdateTarget::WorkingTree,
        };

        if affected_repos {
            let diff_target = match &target {
                UpdateTarget::Staged => atlas_repo::DiffTarget::Staged,
                UpdateTarget::BaseRef(base) => atlas_repo::DiffTarget::BaseRef(base.clone()),
                _ => atlas_repo::DiffTarget::WorkingTree,
            };
            let changes = match changed_files(registration.root.as_path(), &diff_target) {
                Ok(changes) => changes,
                Err(error) => {
                    aggregate.failed_repo_count += 1;
                    aggregate.skipped_repo_count += 1;
                    results.push(serde_json::json!({
                        "repo_id": registration.repo_id,
                        "display_alias": registration.display_alias,
                        "status": "skipped",
                        "ok": false,
                        "error": error.to_string(),
                    }));
                    continue;
                }
            };
            if changes.is_empty() {
                aggregate.skipped_repo_count += 1;
                results.push(serde_json::json!({
                    "repo_id": registration.repo_id,
                    "display_alias": registration.display_alias,
                    "status": "skipped",
                    "ok": true,
                    "skipped": "no_changes",
                }));
                continue;
            }
        }

        if !dry_run && let Ok(store) = Store::open(db_path) {
            let _ = store.begin_build_for_repo(&registration.repo_id, registration.root.as_str());
        }
        let invalidation_target = target.clone();
        let result = update_graph(
            registration.root.as_path(),
            db_path,
            &UpdateOptions {
                fail_fast,
                dry_run,
                batch_size: config.parse_batch_size(),
                target,
                budget: build_budget,
                source_repo_id: Some(registration.repo_id.clone()),
                namespace_qualified_names: registration.relationship.kind
                    != RepoRelationshipKind::Root,
                external_parsers: config.parsers.external.clone(),
                extension_language: config.parsers.extension_language.clone(),
                backup: super::backup_policy(config, no_backup),
            },
        );
        match result {
            Ok(summary) => {
                if !dry_run && let Ok(store) = Store::open(db_path) {
                    let _ = store.finish_build_for_repo(
                        &registration.repo_id,
                        registration.root.as_str(),
                        BuildFinishStats {
                            state: update_state_for_summary(&summary),
                            files_discovered: (summary.parsed + summary.deleted + summary.renamed)
                                as i64,
                            files_processed: summary.parsed as i64,
                            files_accepted: summary.budget_counters.files_accepted as i64,
                            files_skipped_by_byte_budget: summary
                                .budget_counters
                                .files_skipped_by_byte_budget
                                as i64,
                            files_failed: summary.parse_errors as i64,
                            bytes_accepted: summary.budget_counters.bytes_accepted as i64,
                            bytes_skipped: summary.budget_counters.bytes_skipped as i64,
                            nodes_written: summary.nodes_updated as i64,
                            edges_written: summary.edges_updated as i64,
                            budget_stop_reason: summary.budget_counters.budget_stop_reason.clone(),
                        },
                    );
                }
                aggregate.processed_repo_count += 1;
                if summary.budget.budget_hit {
                    aggregate.budget_hit_repo_count += 1;
                }
                if !dry_run {
                    let _ = invalidate_experience_edges_for_target(
                        registration.root.as_path(),
                        db_path,
                        &invalidation_target,
                    );
                }
                aggregate.files_accepted += summary.budget_counters.files_accepted;
                aggregate.files_skipped_by_byte_budget +=
                    summary.budget_counters.files_skipped_by_byte_budget;
                aggregate.bytes_accepted += summary.budget_counters.bytes_accepted;
                aggregate.bytes_skipped += summary.budget_counters.bytes_skipped;
                results.push(serde_json::json!({
                    "repo_id": registration.repo_id,
                    "display_alias": registration.display_alias,
                    "status": if summary.is_degraded() { "degraded" } else { "ok" },
                    "ok": true,
                    "parsed": summary.parsed,
                    "deleted": summary.deleted,
                    "renamed": summary.renamed,
                    "nodes_updated": summary.nodes_updated,
                    "edges_updated": summary.edges_updated,
                    "budget_status": summary.budget.budget_status,
                    "budget_hit": summary.budget.budget_hit,
                    "files_accepted": summary.budget_counters.files_accepted,
                    "files_skipped_by_byte_budget": summary.budget_counters.files_skipped_by_byte_budget,
                    "bytes_accepted": summary.budget_counters.bytes_accepted,
                    "bytes_skipped": summary.budget_counters.bytes_skipped,
                    "budget_stop_reason": summary.budget_counters.budget_stop_reason,
                    "warnings": summary.warnings,
                    "reachability": summary.reachability,
                }));
            }
            Err(error) => {
                aggregate.failed_repo_count += 1;
                if !dry_run && let Ok(store) = Store::open(db_path) {
                    let _ = store.fail_build_for_repo(
                        &registration.repo_id,
                        registration.root.as_str(),
                        &error.to_string(),
                    );
                }
                results.push(serde_json::json!({
                    "repo_id": registration.repo_id,
                    "display_alias": registration.display_alias,
                    "status": "error",
                    "ok": false,
                    "error": error.to_string(),
                }));
            }
        }
    }

    if cli.json {
        let mut payload = serde_json::json!({
                "dry_run": dry_run,
                "partial_success": aggregate.failed_repo_count > 0,
                "repo_scope": {
                    "selected_repo_count": aggregate.selected_repo_count,
                    "processed_repo_count": aggregate.processed_repo_count,
                    "failed_repo_count": aggregate.failed_repo_count,
                    "skipped_repo_count": aggregate.skipped_repo_count,
                    "excluded_manual_repo_count": aggregate.excluded_manual_repo_count,
                },
                "budget_summary": {
                    "budget_hit_repo_count": aggregate.budget_hit_repo_count,
                    "files_accepted": aggregate.files_accepted,
                    "files_skipped_by_byte_budget": aggregate.files_skipped_by_byte_budget,
                    "bytes_accepted": aggregate.bytes_accepted,
                    "bytes_skipped": aggregate.bytes_skipped,
                },
                "repos": results,
        });
        if !dry_run {
            payload["metrics"] = serde_json::to_value(atlas_metrics::snapshot())?;
        }
        print_json("update", payload)
    } else {
        println!(
            "Update complete for {} repo(s); processed={} failures={} skipped={}",
            aggregate.selected_repo_count,
            aggregate.processed_repo_count,
            aggregate.failed_repo_count,
            aggregate.skipped_repo_count,
        );
        if aggregate.excluded_manual_repo_count > 0 {
            println!(
                "Phase-1 rollout: excluded {} manual repo(s) from broad multi-repo update. Use --repo-id to target them explicitly.",
                aggregate.excluded_manual_repo_count
            );
        }
        println!(
            "Budget summary: accepted_files={} skipped_files={} accepted_bytes={} skipped_bytes={} budget_hit_repos={}",
            aggregate.files_accepted,
            aggregate.files_skipped_by_byte_budget,
            aggregate.bytes_accepted,
            aggregate.bytes_skipped,
            aggregate.budget_hit_repo_count,
        );
        for result in results {
            println!("  {}", result);
        }
        Ok(())
    }
}

pub fn run_update(cli: &Cli) -> Result<()> {
    let (fail_fast, dry_run, selected_repo_id, all_repos, affected_repos) = match &cli.command {
        Command::Update {
            fail_fast,
            dry_run,
            repo_id,
            all_repos,
            affected_repos,
            ..
        } => (
            *fail_fast,
            *dry_run,
            repo_id.clone(),
            *all_repos,
            *affected_repos,
        ),
        _ => unreachable!(),
    };
    let repo = resolve_repo(cli)?;
    let no_backup = matches!(
        &cli.command,
        Command::Update {
            no_backup: true,
            ..
        }
    );
    if no_backup {
        eprintln!("Backup skipped (--no-backup)");
    }
    let mut adapter = CliAdapter::open(&repo);
    if let Some(ref mut a) = adapter {
        a.before_command("update");
    }

    let result = (|| -> Result<()> {
        let repo_root_path = Utf8Path::new(&repo).to_owned();
        let db_path = db_path(cli, &repo);

        let config = atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(&repo))?;
        let build_budget = config.build_run_budget()?;
        let auto_embed = !dry_run && auto_embed_enabled(&config);

        if all_repos || affected_repos || selected_repo_id.is_some() {
            run_registered_updates(
                cli,
                Utf8Path::new(&repo),
                &db_path,
                &config,
                fail_fast,
                dry_run,
                selected_repo_id.as_deref(),
                all_repos,
                affected_repos,
            )?;
            // Registered updates write into one shared content store, so one
            // embedding pass covers every repo that changed.
            if auto_embed && let Some(report) = auto_embed_report(&repo, &db_path) {
                if cli.json {
                    eprintln!(
                        "Embedded {}/{} chunks ({} errors).",
                        report.embedded_chunks,
                        report.pending_chunks_selected,
                        report.failed_chunks
                    );
                } else {
                    print_embed_report(&report);
                }
            }
            return Ok(());
        }

        let explicit_files: Vec<String> = match &cli.command {
            Command::Update { files, .. } => files.clone(),
            _ => vec![],
        };

        let target = if !explicit_files.is_empty() {
            // Accept repo-relative, repo-dir-prefixed, and absolute-under-root
            // forms, then hand canonical repo-relative paths to the engine.
            let normalized = explicit_files
                .iter()
                .map(|path| {
                    atlas_repo::normalize_repo_change_path(repo_root_path.as_path(), path)
                        .map(|resolved| resolved.canonical)
                        .with_context(|| format!("invalid explicit update path '{path}'"))
                })
                .collect::<Result<Vec<_>>>()?;
            UpdateTarget::Files(normalized)
        } else {
            match &cli.command {
                Command::Update { base, staged, .. } => {
                    if *staged {
                        UpdateTarget::Staged
                    } else if let Some(base_ref) = base {
                        UpdateTarget::BaseRef(base_ref.clone())
                    } else {
                        UpdateTarget::WorkingTree
                    }
                }
                _ => UpdateTarget::WorkingTree,
            }
        };

        let source_repo_id = stable_repo_id(repo_root_path.as_path());
        let recovery =
            Store::prepare_graph_store_rebuild(&db_path, graph_recovery_mode(dry_run), !dry_run);
        let recovery = match recovery {
            Ok(recovery) => recovery,
            Err(error) => {
                if cli.json {
                    print_json(
                        "update",
                        serde_json::json!({
                            "ok": false,
                            "dry_run": dry_run,
                            "error_code": error.error_code,
                            "health_class": error.health_class.as_str(),
                            "recovery_mode": error.recovery_mode.as_str(),
                            "quarantine_path": error.quarantine_path,
                            "rebuild_result": rebuild_result_label(None, error.failure_reason.as_deref()),
                            "failure_reason": error.failure_reason,
                            "message": error.message,
                            "suggestions": error.suggestions,
                            "rebuild_strategy": "full_rebuild_from_source",
                        }),
                    )?;
                    return Ok(());
                }
                anyhow::bail!(error);
            }
        };
        let full_rebuild = recovery.full_rebuild_required;

        if !dry_run && let Ok(store) = Store::open(&db_path) {
            let _ = store.begin_build_for_repo(&source_repo_id, repo_root_path.as_str());
        }

        let invalidation_target = target.clone();
        let update_result = if full_rebuild {
            build_graph(
                repo_root_path.as_path(),
                &db_path,
                &BuildOptions {
                    fail_fast,
                    dry_run,
                    batch_size: config.parse_batch_size(),
                    budget: build_budget,
                    source_repo_id: Some(source_repo_id.clone()),
                    namespace_qualified_names: false,
                    external_parsers: config.parsers.external.clone(),
                    extension_language: config.parsers.extension_language.clone(),
                    backup: super::backup_policy(&config, no_backup),
                    progress: None,
                },
            )
            .map(|summary| atlas_engine::UpdateSummary {
                deleted: 0,
                renamed: 0,
                parsed: summary.parsed,
                skipped_unsupported: summary.skipped_unsupported,
                parse_errors: summary.parse_errors,
                chunk_upsert_failures: summary.chunk_upsert_failures,
                call_target_reconcile_failures: summary.call_target_reconcile_failures,
                mention_resolved: summary.mention_resolved,
                mention_ambiguous: summary.mention_ambiguous,
                imports: summary.imports,
                heritage: summary.heritage,
                files_scanned: summary.files_scanned,
                files_represented: summary.files_represented,
                unclassified_top_extensions: summary.unclassified_top_extensions,
                nodes_updated: summary.nodes_inserted,
                edges_updated: summary.edges_inserted,
                warnings: summary.warnings,
                budget_counters: summary.budget_counters,
                budget: summary.budget,
                reachability: summary.reachability,
                backup: summary.backup,
                elapsed_ms: summary.elapsed_ms,
            })
        } else {
            update_graph(
                repo_root_path.as_path(),
                &db_path,
                &UpdateOptions {
                    fail_fast,
                    dry_run,
                    batch_size: config.parse_batch_size(),
                    target,
                    budget: build_budget,
                    source_repo_id: Some(source_repo_id.clone()),
                    namespace_qualified_names: false,
                    external_parsers: config.parsers.external.clone(),
                    extension_language: config.parsers.extension_language.clone(),
                    backup: super::backup_policy(&config, no_backup),
                },
            )
        };

        if !dry_run && let Ok(store) = Store::open(&db_path) {
            match &update_result {
                Ok(s) => {
                    let _ = store.finish_build_for_repo(
                        &source_repo_id,
                        repo_root_path.as_str(),
                        BuildFinishStats {
                            state: update_state_for_summary(s),
                            files_discovered: (s.parsed + s.deleted + s.renamed) as i64,
                            files_processed: s.parsed as i64,
                            files_accepted: s.budget_counters.files_accepted as i64,
                            files_skipped_by_byte_budget: s
                                .budget_counters
                                .files_skipped_by_byte_budget
                                as i64,
                            files_failed: s.parse_errors as i64,
                            bytes_accepted: s.budget_counters.bytes_accepted as i64,
                            bytes_skipped: s.budget_counters.bytes_skipped as i64,
                            nodes_written: s.nodes_updated as i64,
                            edges_written: s.edges_updated as i64,
                            budget_stop_reason: s.budget_counters.budget_stop_reason.clone(),
                        },
                    );
                    persist_build_recovery_metadata(
                        &db_path,
                        &source_repo_id,
                        repo_root_path.as_str(),
                        Some(&recovery),
                    );
                }
                Err(e) => {
                    let _ = store.fail_build_for_repo(
                        &source_repo_id,
                        repo_root_path.as_str(),
                        &e.to_string(),
                    );
                    persist_build_recovery_metadata(
                        &db_path,
                        &source_repo_id,
                        repo_root_path.as_str(),
                        Some(&recovery),
                    );
                }
            }
        }

        let summary = match update_result {
            Ok(summary) => summary,
            Err(error) => {
                if cli.json {
                    print_json(
                        "update",
                        serde_json::json!({
                            "ok": false,
                            "dry_run": dry_run,
                            "error_code": "failed_build",
                            "health_class": recovery.health_class.map(|class| class.as_str()),
                            "recovery_mode": recovery.recovery_mode.as_str(),
                            "quarantine_path": recovery.quarantine_path,
                            "rebuild_result": rebuild_result_label(Some(&recovery), Some(&error.to_string())),
                            "failure_reason": error.to_string(),
                            "message": atlas_core::graph_health_error_message("failed_build"),
                            "suggestions": atlas_core::graph_health_error_suggestions("failed_build"),
                            "rebuild_strategy": rebuild_strategy_label(full_rebuild),
                        }),
                    )?;
                    return Ok(());
                }
                return Err(error);
            }
        };

        if !dry_run {
            let _ = invalidate_experience_edges_for_target(
                repo_root_path.as_path(),
                &db_path,
                &invalidation_target,
            );
        }

        let embedding = if auto_embed {
            auto_embed_report(&repo, &db_path)
        } else {
            None
        };

        if cli.json {
            let mut payload = serde_json::json!({
                    "ok": true,
                    "dry_run": dry_run,
                    "health_class": recovery.health_class.map(|class| class.as_str()),
                    "recovery_mode": recovery.recovery_mode.as_str(),
                    "quarantine_path": recovery.quarantine_path,
                    "rebuild_result": rebuild_result_label(Some(&recovery), None),
                    "failure_reason": serde_json::Value::Null,
                    "rebuild_strategy": rebuild_strategy_label(full_rebuild),
                    "deleted": summary.deleted,
                    "renamed": summary.renamed,
                    "parsed": summary.parsed,
                    "skipped_unsupported": summary.skipped_unsupported,
                    "parse_errors": summary.parse_errors,
                    "chunk_upsert_failures": summary.chunk_upsert_failures,
                    "call_target_reconcile_failures": summary.call_target_reconcile_failures,
                    "nodes_updated": summary.nodes_updated,
                    "edges_updated": summary.edges_updated,
                    "mention_resolved": summary.mention_resolved,
                    "mention_ambiguous": summary.mention_ambiguous,
                    "import_files_resolved": summary.imports.resolved_files,
                    "import_symbols_resolved": summary.imports.resolved_symbols,
                    "import_bindings_unresolved": summary.imports.unresolved_bindings,
                    "import_scaffolds_replaced": summary.imports.scaffolds_replaced,
                    "heritage_same_file": summary.heritage.same_file,
                    "heritage_imported": summary.heritage.imported,
                    "heritage_same_package": summary.heritage.same_package,
                    "heritage_unresolved": summary.heritage.unresolved,
                    "files_scanned": summary.files_scanned,
                    "files_represented": summary.files_represented,
                    "unclassified_top_extensions": summary.unclassified_top_extensions,
                    "backup": summary.backup,
                    "warnings": summary.warnings,
                    "budget": summary.budget,
                    "budget_counters": summary.budget_counters,
                    "reachability": summary.reachability,
                    "elapsed_ms": summary.elapsed_ms,
                    "nodes_per_sec": if summary.elapsed_ms > 0 {
                        (summary.nodes_updated as f64 / summary.elapsed_ms as f64 * 1000.0).round() as u64
                    } else { summary.nodes_updated as u64 },
            });
            // Dry-run output stays deterministic for golden snapshots; metrics
            // carry wall-clock durations and are only reported for real runs.
            if !dry_run {
                payload["metrics"] = serde_json::to_value(atlas_metrics::snapshot())?;
            }
            if let Some(report) = &embedding {
                payload["embedding"] = serde_json::to_value(report)?;
            }
            print_json("update", payload)?;
        } else {
            let nodes_per_sec = if summary.elapsed_ms > 0 {
                format!(
                    "{:.0} nodes/s",
                    summary.nodes_updated as f64 / summary.elapsed_ms as f64 * 1000.0
                )
            } else {
                String::from("—")
            };
            println!(
                "{} ({:.2}s, {nodes_per_sec})",
                if dry_run {
                    "Update dry run complete"
                } else {
                    "Update complete"
                },
                summary.elapsed_ms as f64 / 1000.0
            );
            print_summary_value("Deleted", summary.deleted);
            if summary.renamed > 0 {
                print_summary_value("Renamed", summary.renamed);
            }
            print_summary_value("Parsed", summary.parsed);
            if summary.skipped_unsupported > 0 {
                print_summary_value("Unsupported skipped", summary.skipped_unsupported);
            }
            print_summary_value("Files accepted", summary.budget_counters.files_accepted);
            if summary.budget_counters.files_skipped_by_byte_budget > 0 {
                print_summary_value(
                    "Byte-budget skipped",
                    summary.budget_counters.files_skipped_by_byte_budget,
                );
            }
            if summary.parse_errors > 0 {
                print_summary_value("Errors", summary.parse_errors);
            }
            if summary.chunk_upsert_failures > 0 {
                print_summary_value("Chunk indexing failures", summary.chunk_upsert_failures);
            }
            if summary.call_target_reconcile_failures > 0 {
                print_summary_value(
                    "Call-target reconcile failures",
                    summary.call_target_reconcile_failures,
                );
            }
            print_summary_value("Nodes", summary.nodes_updated);
            print_summary_value("Edges", summary.edges_updated);
            print_summary_value("Doc mentions", summary.mention_resolved);
            print_summary_value("Mention ambiguity", summary.mention_ambiguous);
            print_summary_value("Import files resolved", summary.imports.resolved_files);
            print_summary_value("Import symbols resolved", summary.imports.resolved_symbols);
            print_summary_value(
                "Unresolved import bindings",
                summary.imports.unresolved_bindings,
            );
            print_summary_value("Heritage edges", summary.heritage.emitted());
            print_summary_value("Heritage unresolved", summary.heritage.unresolved);
            print_summary_value(
                "Coverage",
                format!(
                    "{}/{} tracked files represented; unparsed: {}",
                    summary.files_represented,
                    summary.files_scanned,
                    summary
                        .unclassified_top_extensions
                        .iter()
                        .map(|(extension, count)| format!("{extension}={count}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
            if let Some(backup) = &summary.backup {
                print_summary_value("Backup", &backup.path);
            }
            if let Some(reason) = &summary.budget_counters.budget_stop_reason {
                print_summary_value("Budget stop reason", reason);
            }
            for warning in &summary.warnings {
                print_summary_value("Warning", warning);
            }
            if let Some(report) = &embedding {
                print_embed_report(report);
            }
        }

        Ok(())
    })();

    if let Some(ref mut a) = adapter {
        a.after_command("update", result.is_ok());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::auto_embed_enabled;
    use atlas_engine::Config;

    #[test]
    fn auto_embed_is_disabled_without_configured_backend() {
        assert!(!auto_embed_enabled(&Config::default()));
    }

    #[test]
    fn auto_embed_is_enabled_when_embedding_url_is_configured() {
        let mut config = Config::default();
        config.search.embedding.url = Some("http://127.0.0.1:11434".to_owned());

        assert!(auto_embed_enabled(&config));
    }
}
