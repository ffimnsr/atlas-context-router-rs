use crate::cli::{Cli, Command};
use anyhow::{Context, Result};
use atlas_adapters::{AdapterHooks, CliAdapter};
use atlas_engine::{BuildOptions, build_graph, build_graph_with_store};
use atlas_repo::{
    RepoRegistration, RepoRegistry, RepoRelationshipKind, phase1_multi_repo_supported,
    stable_repo_id,
};
use atlas_store_sqlite::{BuildFinishStats, GraphRecoveryMode, GraphStoreRecovery, Store};
use camino::Utf8Path;

use super::super::{db_path, print_json, resolve_repo};
use super::update::{auto_embed_enabled, auto_embed_report, print_embed_report};
use super::{MultiRepoBudgetAggregate, print_summary_value};

pub(super) const MAX_MULTI_REPO_SELECTION: usize = 32;

pub(super) fn graph_recovery_mode(dry_run: bool) -> GraphRecoveryMode {
    if dry_run {
        GraphRecoveryMode::BlockOnly
    } else {
        GraphRecoveryMode::AutoQuarantineAndRebuild
    }
}

pub(super) fn rebuild_strategy_label(full_rebuild: bool) -> &'static str {
    if full_rebuild {
        "full_rebuild_from_source"
    } else {
        "incremental_update"
    }
}

pub(super) fn rebuild_result_label(
    recovery: Option<&GraphStoreRecovery>,
    failure_reason: Option<&str>,
) -> &'static str {
    if failure_reason.is_some() {
        if recovery.is_some_and(|recovery| recovery.quarantine_path.is_some()) {
            "rebuild_failed"
        } else {
            "failed"
        }
    } else if recovery.is_some_and(|recovery| recovery.quarantine_path.is_some()) {
        "rebuilt_fresh"
    } else {
        "not_needed"
    }
}

pub(super) fn persist_build_recovery_metadata_with_store(
    store: &Store,
    source_repo_id: &str,
    repo_root: &str,
    recovery: Option<&GraphStoreRecovery>,
) {
    if let Some(recovery) = recovery {
        let _ = store.set_build_recovery_metadata_for_repo(
            source_repo_id,
            repo_root,
            Some(recovery.recovery_mode.as_str()),
            recovery.quarantine_path.as_deref(),
        );
    }
}
fn excluded_manual_repo_count(registry: &RepoRegistry) -> usize {
    registry
        .registrations
        .iter()
        .filter(|entry| entry.enabled)
        .filter(|entry| entry.relationship.kind == RepoRelationshipKind::Manual)
        .count()
}
pub fn run_build(cli: &Cli) -> Result<()> {
    let (fail_fast, dry_run, selected_repo_id, all_repos) = match &cli.command {
        Command::Build {
            fail_fast,
            dry_run,
            repo_id,
            all_repos,
            ..
        } => (*fail_fast, *dry_run, repo_id.clone(), *all_repos),
        _ => unreachable!(),
    };
    let no_backup = matches!(
        &cli.command,
        Command::Build {
            no_backup: true,
            ..
        }
    );
    if no_backup {
        eprintln!("Backup skipped (--no-backup)");
    }
    let repo = resolve_repo(cli)?;
    let mut adapter = CliAdapter::open(&repo);
    if let Some(ref mut a) = adapter {
        a.before_command("build");
    }

    let result = (|| -> Result<()> {
        let repo_root_path = Utf8Path::new(&repo).to_owned();
        let db_path = db_path(cli, &repo);

        if !dry_run {
            super::bootstrap::ensure_initialized_for_build(&repo, &db_path)?;
        }

        let config = atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(&repo))?;
        let build_budget = config.build_run_budget()?;
        let auto_embed = !dry_run && auto_embed_enabled(&config);

        if all_repos || selected_repo_id.is_some() {
            run_registered_builds(
                cli,
                Utf8Path::new(&repo),
                &db_path,
                &config,
                fail_fast,
                dry_run,
                selected_repo_id.as_deref(),
                all_repos,
            )?;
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

        let source_repo_id = stable_repo_id(repo_root_path.as_path());
        let prepared = Store::prepare_graph_store_rebuild_with_store(
            &db_path,
            graph_recovery_mode(dry_run),
            !dry_run,
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if cli.json {
                    print_json(
                        "build",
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
        let recovery = prepared.recovery;
        let verified_in_command = prepared.verified_in_command;
        let mut store = match prepared.store {
            Some(store) => store,
            None => Store::open(&db_path)
                .with_context(|| format!("cannot open database at {db_path}"))?,
        };

        if !dry_run {
            let _ = store.begin_build_for_repo(&source_repo_id, repo_root_path.as_str());
        }

        let progress = super::GraphBuildProgress::new(!cli.json);
        let build_result = build_graph_with_store(
            repo_root_path.as_path(),
            &db_path,
            &mut store,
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
                progress: Some(progress.callback()),
            },
            verified_in_command,
        );
        progress.finish();

        if !dry_run {
            match &build_result {
                Ok(s) => {
                    let _ = store.finish_build_for_repo(
                        &source_repo_id,
                        repo_root_path.as_str(),
                        BuildFinishStats {
                            state: build_state_for_summary(s),
                            files_discovered: s.scanned as i64,
                            files_processed: s.parsed as i64,
                            files_accepted: s.budget_counters.files_accepted as i64,
                            files_skipped_by_byte_budget: s
                                .budget_counters
                                .files_skipped_by_byte_budget
                                as i64,
                            files_failed: s.parse_errors as i64,
                            bytes_accepted: s.budget_counters.bytes_accepted as i64,
                            bytes_skipped: s.budget_counters.bytes_skipped as i64,
                            nodes_written: s.nodes_inserted as i64,
                            edges_written: s.edges_inserted as i64,
                            budget_stop_reason: s.budget_counters.budget_stop_reason.clone(),
                        },
                    );
                    persist_build_recovery_metadata_with_store(
                        &store,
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
                    persist_build_recovery_metadata_with_store(
                        &store,
                        &source_repo_id,
                        repo_root_path.as_str(),
                        Some(&recovery),
                    );
                }
            }
        }
        drop(store);

        let summary = match build_result {
            Ok(summary) => summary,
            Err(error) => {
                if cli.json {
                    print_json(
                        "build",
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
                            "rebuild_strategy": "full_rebuild_from_source",
                        }),
                    )?;
                    return Ok(());
                }
                return Err(error);
            }
        };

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
                    "rebuild_strategy": "full_rebuild_from_source",
                    "scanned": summary.scanned,
                    "skipped_unsupported": summary.skipped_unsupported,
                    "skipped_unchanged": summary.skipped_unchanged,
                    "parsed": summary.parsed,
                    "parse_errors": summary.parse_errors,
                    "chunk_upsert_failures": summary.chunk_upsert_failures,
                    "call_target_reconcile_failures": summary.call_target_reconcile_failures,
                    "nodes_inserted": summary.nodes_inserted,
                    "edges_inserted": summary.edges_inserted,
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
                        (summary.nodes_inserted as f64 / summary.elapsed_ms as f64 * 1000.0).round() as u64
                    } else { summary.nodes_inserted as u64 },
            });
            // Dry-run output stays deterministic for golden snapshots; metrics
            // carry wall-clock durations and are only reported for real runs.
            if !dry_run {
                payload["metrics"] = serde_json::to_value(atlas_metrics::snapshot())?;
            }
            if let Some(report) = &embedding {
                payload["embedding"] = serde_json::to_value(report)?;
            }
            print_json("build", payload)?;
        } else {
            let nodes_per_sec = if summary.elapsed_ms > 0 {
                format!(
                    "{:.0} nodes/s",
                    summary.nodes_inserted as f64 / summary.elapsed_ms as f64 * 1000.0
                )
            } else {
                String::from("—")
            };
            println!(
                "{} ({:.2}s, {nodes_per_sec})",
                if dry_run {
                    "Build dry run complete"
                } else {
                    "Build complete"
                },
                summary.elapsed_ms as f64 / 1000.0
            );
            print_summary_value("Scanned", summary.scanned);
            print_summary_value("Unsupported skipped", summary.skipped_unsupported);
            print_summary_value("Unchanged skipped", summary.skipped_unchanged);
            print_summary_value("Parsed", summary.parsed);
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
            print_summary_value("Files accepted", summary.budget_counters.files_accepted);
            if summary.budget_counters.files_skipped_by_byte_budget > 0 {
                print_summary_value(
                    "Byte-budget skipped",
                    summary.budget_counters.files_skipped_by_byte_budget,
                );
            }
            print_summary_value("Nodes inserted", summary.nodes_inserted);
            print_summary_value("Edges inserted", summary.edges_inserted);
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
        a.after_command("build", result.is_ok());
    }
    result
}

pub(super) fn enabled_registration_targets(
    registry_root: &Utf8Path,
    selected_repo_id: Option<&str>,
    all_repos: bool,
) -> Result<(Vec<RepoRegistration>, usize)> {
    let registry = RepoRegistry::load(registry_root)
        .with_context(|| "repo registry missing; run `atlas init` or `atlas repo sync` first")?;
    let excluded_manual = if all_repos {
        excluded_manual_repo_count(&registry)
    } else {
        0
    };
    let mut registrations: Vec<RepoRegistration> = registry
        .registrations
        .into_iter()
        .filter(|entry| entry.enabled)
        .collect();
    if let Some(repo_id) = selected_repo_id {
        registrations.retain(|entry| entry.repo_id == repo_id);
        anyhow::ensure!(
            !registrations.is_empty(),
            "enabled repo id '{repo_id}' is not registered"
        );
    } else if all_repos {
        registrations.retain(|entry| phase1_multi_repo_supported(entry.relationship.kind));
        anyhow::ensure!(
            registrations.len() <= MAX_MULTI_REPO_SELECTION,
            "all_repos scope exceeds max supported repo fan-out ({MAX_MULTI_REPO_SELECTION})"
        );
    } else {
        registrations.retain(|entry| entry.relationship.kind == RepoRelationshipKind::Root);
    }
    Ok((registrations, excluded_manual))
}

fn build_state_for_summary(
    summary: &atlas_engine::BuildSummary,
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

#[allow(clippy::too_many_arguments)]
fn run_registered_builds(
    cli: &Cli,
    registry_root: &Utf8Path,
    db_path: &str,
    config: &atlas_engine::Config,
    fail_fast: bool,
    dry_run: bool,
    selected_repo_id: Option<&str>,
    all_repos: bool,
) -> Result<()> {
    let (registrations, excluded_manual) =
        enabled_registration_targets(registry_root, selected_repo_id, all_repos)?;
    let build_budget = config.build_run_budget()?;
    let mut results = Vec::new();
    let mut aggregate = MultiRepoBudgetAggregate {
        selected_repo_count: registrations.len(),
        excluded_manual_repo_count: excluded_manual,
        ..MultiRepoBudgetAggregate::default()
    };

    let no_backup = matches!(
        &cli.command,
        Command::Build {
            no_backup: true,
            ..
        }
    );
    if no_backup {
        eprintln!("Backup skipped (--no-backup)");
    }
    let mut shared_store = Store::open(db_path).ok();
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
        if !dry_run && let Some(store) = shared_store.as_ref() {
            let _ = store.begin_build_for_repo(&registration.repo_id, registration.root.as_str());
        }
        let progress = super::GraphBuildProgress::new(!cli.json);
        let build_opts = BuildOptions {
            fail_fast,
            dry_run,
            batch_size: config.parse_batch_size(),
            budget: build_budget,
            source_repo_id: Some(registration.repo_id.clone()),
            namespace_qualified_names: registration.relationship.kind != RepoRelationshipKind::Root,
            external_parsers: config.parsers.external.clone(),
            extension_language: config.parsers.extension_language.clone(),
            backup: super::backup_policy(config, no_backup),
            progress: Some(progress.callback()),
        };
        let result = match shared_store.as_mut() {
            Some(store) => build_graph_with_store(
                registration.root.as_path(),
                db_path,
                store,
                &build_opts,
                false,
            ),
            None => build_graph(registration.root.as_path(), db_path, &build_opts),
        };
        progress.finish();
        match result {
            Ok(summary) => {
                if !dry_run && let Some(store) = shared_store.as_ref() {
                    let _ = store.finish_build_for_repo(
                        &registration.repo_id,
                        registration.root.as_str(),
                        BuildFinishStats {
                            state: build_state_for_summary(&summary),
                            files_discovered: summary.scanned as i64,
                            files_processed: summary.parsed as i64,
                            files_accepted: summary.budget_counters.files_accepted as i64,
                            files_skipped_by_byte_budget: summary
                                .budget_counters
                                .files_skipped_by_byte_budget
                                as i64,
                            files_failed: summary.parse_errors as i64,
                            bytes_accepted: summary.budget_counters.bytes_accepted as i64,
                            bytes_skipped: summary.budget_counters.bytes_skipped as i64,
                            nodes_written: summary.nodes_inserted as i64,
                            edges_written: summary.edges_inserted as i64,
                            budget_stop_reason: summary.budget_counters.budget_stop_reason.clone(),
                        },
                    );
                }
                aggregate.processed_repo_count += 1;
                if summary.budget.budget_hit {
                    aggregate.budget_hit_repo_count += 1;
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
                    "nodes_inserted": summary.nodes_inserted,
                    "edges_inserted": summary.edges_inserted,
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
                if !dry_run && let Some(store) = shared_store.as_ref() {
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
        print_json("build", payload)
    } else {
        println!(
            "Build complete for {} repo(s); processed={} failures={} skipped={}",
            aggregate.selected_repo_count,
            aggregate.processed_repo_count,
            aggregate.failed_repo_count,
            aggregate.skipped_repo_count,
        );
        if aggregate.excluded_manual_repo_count > 0 {
            println!(
                "Phase-1 rollout: excluded {} manual repo(s) from --all-repos. Use --repo-id to target them explicitly.",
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
