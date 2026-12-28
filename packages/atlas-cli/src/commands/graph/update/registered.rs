use anyhow::{Context, Result};
use atlas_engine::{UpdateOptions, UpdateTarget, update_graph, update_graph_with_store};
use atlas_repo::{RepoRelationshipKind, changed_files};
use atlas_store_sqlite::{BuildFinishStats, Store};
use camino::Utf8Path;

use super::super::super::print_json;
use super::super::MultiRepoBudgetAggregate;
use super::super::backup_policy;
use super::super::build::enabled_registration_targets;
use super::{invalidate_experience_edges_for_target, update_state_for_summary};
use crate::cli::{Cli, Command};
use crate::commands::graph::GraphBuildProgress;

#[allow(clippy::too_many_arguments)]
pub(super) fn run_registered_updates(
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

        if !dry_run && let Some(store) = shared_store.as_ref() {
            let _ = store.begin_build_for_repo(&registration.repo_id, registration.root.as_str());
        }
        let invalidation_target = target.clone();
        let progress = GraphBuildProgress::new(!cli.json);
        let update_opts = UpdateOptions {
            fail_fast,
            dry_run,
            batch_size: config.parse_batch_size(),
            target,
            budget: build_budget,
            source_repo_id: Some(registration.repo_id.clone()),
            namespace_qualified_names: registration.relationship.kind != RepoRelationshipKind::Root,
            external_parsers: config.parsers.external.clone(),
            extension_language: config.parsers.extension_language.clone(),
            backup: backup_policy(config, no_backup),
            progress: Some(progress.callback()),
        };
        let result = match shared_store.as_mut() {
            Some(store) => update_graph_with_store(
                registration.root.as_path(),
                db_path,
                store,
                &update_opts,
                false,
            ),
            None => update_graph(registration.root.as_path(), db_path, &update_opts),
        };
        progress.finish();
        match result {
            Ok(summary) => {
                if !dry_run && let Some(store) = shared_store.as_ref() {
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
                let has_changes = summary.parsed > 0
                    || summary.deleted > 0
                    || summary.renamed > 0
                    || summary.skipped_unsupported > 0
                    || summary.parse_errors > 0
                    || matches!(invalidation_target, UpdateTarget::Files(_));
                if !dry_run && has_changes {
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
