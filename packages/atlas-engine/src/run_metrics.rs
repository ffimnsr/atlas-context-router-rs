//! Run-level metric wrappers around the build and update pipelines.
//!
//! Wrapping here (rather than inside `build.rs`/`update.rs`) keeps the large
//! pipeline files unchanged and guarantees every production caller records
//! end-to-end duration and parsed-file metrics for both success and failure.

use std::time::Instant;

use anyhow::{Context, Result};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::build::{BuildOptions, BuildSummary};
use crate::update::{UpdateOptions, UpdateSummary};

/// Metric label for full graph builds.
pub const BUILD_RUN_KIND: &str = "build";
/// Metric label for incremental graph updates.
pub const UPDATE_RUN_KIND: &str = "update";

/// Minimum parsed-file count in an incremental update that triggers a full
/// `ANALYZE`; smaller updates run `PRAGMA optimize` when `sqlite_stat1` exists.
const INCREMENTAL_ANALYZE_THRESHOLD: usize = 50;

/// Run a full build, recording duration and parsed-file metrics.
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

/// Run a full build using an already-open [`Store`] handle, recording duration
/// and parsed-file metrics and refreshing planner statistics on the same handle.
pub fn build_graph_with_store(
    repo_root: &Utf8Path,
    db_path: &str,
    store: &mut Store,
    opts: &BuildOptions,
    source_verified_in_command: bool,
) -> Result<BuildSummary> {
    let started = Instant::now();
    let result = crate::build::build_graph_with_store(
        repo_root,
        db_path,
        store,
        opts,
        source_verified_in_command,
    );
    record_run(
        BUILD_RUN_KIND,
        started.elapsed().as_millis() as u64,
        result.as_ref().ok().map(|summary| summary.parsed as u64),
        result.is_ok(),
    );
    if result.is_ok() && !opts.dry_run {
        refresh_planner_statistics_on_store(store, false);
    }
    result
}

/// Run an incremental update, recording duration and parsed-file metrics.
pub fn update_graph(
    repo_root: &Utf8Path,
    db_path: &str,
    opts: &UpdateOptions,
) -> Result<UpdateSummary> {
    let mut store =
        Store::open(db_path).with_context(|| format!("cannot open database at {db_path}"))?;
    update_graph_with_store(repo_root, db_path, &mut store, opts, false)
}

/// Run an incremental update using an already-open [`Store`] handle, recording
/// duration and parsed-file metrics and refreshing planner statistics on the
/// same handle.
pub fn update_graph_with_store(
    repo_root: &Utf8Path,
    db_path: &str,
    store: &mut Store,
    opts: &UpdateOptions,
    source_verified_in_command: bool,
) -> Result<UpdateSummary> {
    let started = Instant::now();
    let result = crate::update::update_graph_with_store(
        repo_root,
        db_path,
        store,
        opts,
        source_verified_in_command,
    );
    record_run(
        UPDATE_RUN_KIND,
        started.elapsed().as_millis() as u64,
        result.as_ref().ok().map(|summary| summary.parsed as u64),
        result.is_ok(),
    );
    // Skip statistics refresh when the update was a no-op, and use incremental
    // `PRAGMA optimize` on small updates so a 1-file edit avoids a ~250 ms
    // full-DB `ANALYZE`.
    if let Ok(summary) = &result
        && !opts.dry_run
        && summary.parsed > 0
    {
        refresh_planner_statistics_on_store(store, summary.parsed >= INCREMENTAL_ANALYZE_THRESHOLD);
    }
    result
}

/// Recompute `sqlite_stat1` / `PRAGMA optimize` on an open `Store`.
///
/// Failures are logged and never fail the build/update: stale planner
/// statistics only cost a suboptimal plan, while a hard error here would
/// discard an otherwise successful run.
fn refresh_planner_statistics_on_store(store: &Store, force_analyze: bool) {
    if let Err(error) = store.optimize_incremental(force_analyze) {
        tracing::warn!("cannot refresh graph planner statistics: {error:#}");
    }
}

fn record_run(kind: &str, elapsed_ms: u64, parsed_files: Option<u64>, ok: bool) {
    atlas_metrics::record_build_run(kind, elapsed_ms, parsed_files, ok);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_run_records_failures_without_parsed_observations() {
        let before = atlas_metrics::snapshot();
        record_run("unit_test_failure_kind", 7, None, false);
        let after = atlas_metrics::snapshot();

        let runs_before = before
            .build_runs
            .get("unit_test_failure_kind")
            .copied()
            .unwrap_or(0);
        assert!(after.build_runs["unit_test_failure_kind"] > runs_before);
        assert!(after.build_failures["unit_test_failure_kind"] >= 1);
        assert_eq!(
            after.build_parsed_files.get("unit_test_failure_kind"),
            before.build_parsed_files.get("unit_test_failure_kind"),
            "failed runs must not observe parsed-file counts"
        );
    }

    #[test]
    fn record_run_records_success_with_parsed_observations() {
        let before = atlas_metrics::snapshot();
        record_run("unit_test_success_kind", 12, Some(5), true);
        let after = atlas_metrics::snapshot();

        assert!(after.build_runs["unit_test_success_kind"] >= 1);
        assert_eq!(
            after
                .build_failures
                .get("unit_test_success_kind")
                .copied()
                .unwrap_or(0),
            0,
            "successful runs must not count as failures"
        );
        let files_before = before
            .build_parsed_files
            .get("unit_test_success_kind")
            .map(|histogram| histogram.count)
            .unwrap_or(0);
        assert!(after.build_parsed_files["unit_test_success_kind"].count > files_before);
        assert_eq!(
            after.build_parsed_files["unit_test_success_kind"].max,
            Some(5)
        );
    }
}
