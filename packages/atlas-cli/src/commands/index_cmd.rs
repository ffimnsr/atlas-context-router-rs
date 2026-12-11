//! `atlas index` subcommands: retrieval rebuild and artifact identity migration.

use anyhow::{Context, Result};

use atlas_contentstore::ContentStore;

use crate::cli::{Cli, Command, IndexCommand};

use super::index_identity::{MigrateIdentityOptions, run_migrate_identity};
use super::{db_path, print_json, resolve_repo};

pub fn run_index(cli: &Cli) -> Result<()> {
    let repo = resolve_repo(cli)?;
    let sub = match &cli.command {
        Command::Index { subcommand } => subcommand,
        _ => return Ok(()),
    };
    match sub {
        IndexCommand::Rebuild { full, embeddings } => run_rebuild(cli, &repo, *full, *embeddings),
        IndexCommand::MigrateIdentity {
            dry_run,
            keep_payload_paths,
        } => run_migrate_identity(
            cli,
            MigrateIdentityOptions {
                dry_run: *dry_run,
                keep_payload_paths: *keep_payload_paths,
            },
        ),
    }
}

fn run_rebuild(cli: &Cli, repo: &str, full: bool, embeddings: bool) -> Result<()> {
    let graph_db = db_path(cli, repo);
    let content_db = atlas_engine::paths::content_db_path(&graph_db);
    let mut store = ContentStore::open(&content_db)
        .with_context(|| format!("cannot open content store at {content_db}"))?;
    // Record the run against the repo the command was invoked for. Artifact
    // metadata alone is not enough: truth files written on another machine
    // carry a stale root, and a repo with no artifacts would never be recorded.
    let discovered = store.count_artifacts()? as i64;
    store.begin_indexing(repo, discovered)?;
    let (indexed, stats) = match store.rebuild_from_markdown_with_stats(full) {
        Ok(result) => result,
        Err(error) => {
            let _ = store.fail_indexing(repo, &error.to_string());
            return Err(error.into());
        }
    };
    store.finish_indexing(repo, &stats)?;

    if cli.json {
        print_json(
            "index.rebuild",
            serde_json::json!({
                "repo_root": repo,
                "full": full,
                "indexed_artifacts": indexed,
                "files_discovered": discovered,
                "chunks_written": stats.chunks_written,
                "chunks_reused": stats.chunks_reused,
                "embeddings": if embeddings { "deferred" } else { "skipped" },
            }),
        )?;
        return Ok(());
    }
    println!(
        "Rebuilt retrieval index for {repo}: {indexed} artifact(s) {}, {} chunk(s) written, {} reused",
        if full { "(full rebuild)" } else { "" },
        stats.chunks_written,
        stats.chunks_reused,
    );
    if embeddings {
        println!("Embeddings are regenerated lazily by the embedding-enabled search path.");
    }
    Ok(())
}
