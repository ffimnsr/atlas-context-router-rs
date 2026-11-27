use crate::cli::{Cli, Command};
use anyhow::{Context, Result};
use atlas_repo::find_repo_root;
use camino::Utf8Path;

use super::super::{db_path, resolve_repo};

pub fn run_watch(cli: &Cli) -> Result<()> {
    use atlas_engine::{WatchRunner, config};
    use std::time::Duration;

    let repo = resolve_repo(cli)?;
    let repo_root_path =
        find_repo_root(Utf8Path::new(&repo)).context("cannot find git repo root")?;
    let db_path = db_path(cli, &repo);

    let engine_config = config::Config::load(&atlas_engine::paths::atlas_dir(&repo))?;

    let (debounce_ms, watch_json) = match &cli.command {
        Command::Watch { debounce_ms, json } => (*debounce_ms, *json),
        _ => (200, false),
    };
    let json_output = cli.json || watch_json;
    let debounce = Duration::from_millis(debounce_ms);

    let mut runner = WatchRunner::new(
        repo_root_path.as_path(),
        db_path.clone(),
        debounce,
        engine_config.parse_batch_size(),
    )
    .context("cannot start watch runner")?
    .with_external_parsers(engine_config.parsers.external.clone())
    .with_extension_language(engine_config.parsers.extension_language.clone())
    .with_backup_policy(batch_backup_policy(&engine_config));

    // One backup at watch start, after the watcher is subscribed so a file
    // edit that lands during the snapshot is still observed.
    if start_backup_enabled(&engine_config) {
        let store = atlas_store_sqlite::Store::open(&db_path)
            .context("cannot open database for watch backup")?;
        atlas_engine::pre_write_backup(
            &store,
            &db_path,
            &atlas_engine::BackupPolicy {
                enabled: true,
                keep: engine_config.maintenance.backup_keep.clamp(1, 2),
            },
            false,
        )?;
    }

    if !json_output {
        println!(
            "Watching '{}' (debounce {}ms) — press Ctrl+C to stop",
            repo_root_path, debounce_ms
        );
    }

    runner.run(|result| {
        if json_output {
            let obj = serde_json::json!({
                "schema_version": "atlas_cli.v1",
                "command": "watch",
                "data": {
                    "files_updated": result.files_updated,
                    "observed_events": result.observed_events,
                    "coalesced_events": result.coalesced_events,
                    "dropped_events": result.dropped_events,
                    "recovery_mode": result.recovery_mode,
                    "nodes_updated": result.nodes_updated,
                    "errors": result.errors,
                    "elapsed_ms": result.elapsed_ms,
                    "error_messages": result.error_messages,
                }
            });
            println!("{}", serde_json::to_string(&obj).unwrap_or_default());
        } else if result.errors > 0 {
            if result.dropped_events > 0 {
                eprintln!(
                    "watch: backlog overflowed; recovered via {} after dropping {} raw event(s)",
                    result.recovery_mode, result.dropped_events,
                );
            }
            eprintln!(
                "watch: {} file(s) — {} event(s) observed — {} coalesced — {} node(s) updated — {} error(s) [{} ms]",
                result.files_updated,
                result.observed_events,
                result.coalesced_events,
                result.nodes_updated,
                result.errors,
                result.elapsed_ms,
            );
            for msg in &result.error_messages {
                eprintln!("  {msg}");
            }
        } else {
            if result.dropped_events > 0 {
                println!(
                    "watch: backlog overflowed; recovered via {} after dropping {} raw event(s)",
                    result.recovery_mode, result.dropped_events,
                );
            }
            println!(
                "watch: {} file(s) — {} event(s) observed — {} coalesced — {} node(s) updated [{} ms]",
                result.files_updated,
                result.observed_events,
                result.coalesced_events,
                result.nodes_updated,
                result.elapsed_ms,
            );
        }
    })
}

/// Batch backups stay off unless `backup_watch_batches` is explicitly enabled;
/// watch takes one start-of-session backup regardless.
fn batch_backup_policy(config: &atlas_engine::config::Config) -> atlas_engine::BackupPolicy {
    if config.maintenance.backup_watch_batches {
        atlas_engine::BackupPolicy {
            enabled: config.maintenance.backup_before_write,
            keep: config.maintenance.backup_keep.clamp(1, 2),
        }
    } else {
        atlas_engine::BackupPolicy::disabled()
    }
}

fn start_backup_enabled(config: &atlas_engine::config::Config) -> bool {
    config.maintenance.backup_before_write
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_takes_one_start_backup_and_skips_batches_by_default() {
        let mut config = atlas_engine::config::Config::default();
        assert!(start_backup_enabled(&config));
        assert!(
            !batch_backup_policy(&config).enabled,
            "per-batch backups must stay off by default"
        );

        config.maintenance.backup_watch_batches = true;
        assert!(batch_backup_policy(&config).enabled);

        config.maintenance.backup_before_write = false;
        assert!(!start_backup_enabled(&config));
        assert!(!batch_backup_policy(&config).enabled);
    }
}
