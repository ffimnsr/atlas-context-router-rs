//! `atlas backup`: verified online snapshots of Atlas SQLite stores.

use anyhow::{Context, Result};
use atlas_store_sqlite::{
    backup_sqlite_database, list_backups, prune_backups, worldtree_backup_path,
};
use camino::{Utf8Path, Utf8PathBuf};

use crate::cli::{Cli, Command};

use super::resolve_repo;

pub fn run_backup(cli: &Cli) -> Result<()> {
    let (which, keep) = match &cli.command {
        Command::Backup { db, keep } => (db.as_str(), (*keep).clamp(1, 2)),
        _ => unreachable!(),
    };
    let repo = resolve_repo(cli)?;
    // `--db` is the global database-path flag; the backup subcommand's `--db`
    // selects which store to copy. Always derive the live store from the repo.
    let worldtree = match cli.db.as_deref() {
        Some(path) if path.ends_with(".db") => path.to_owned(),
        _ => atlas_engine::paths::default_db_path(&repo),
    };
    let db = Utf8Path::new(&worldtree);
    let Some(atlas_dir) = db.parent() else {
        anyhow::bail!("cannot derive .atlas directory from {worldtree}");
    };
    let backup_dir = atlas_dir.join("backups");
    std::fs::create_dir_all(backup_dir.as_std_path())
        .with_context(|| format!("cannot create {}", backup_dir))?;

    let mut sources: Vec<(&str, Utf8PathBuf)> = Vec::new();
    if matches!(which, "worldtree" | "all") {
        sources.push(("worldtree", db.to_owned()));
    }
    if matches!(which, "context" | "all") {
        sources.push(("context", atlas_dir.join("context.db")));
    }
    if matches!(which, "session" | "all") {
        sources.push(("session", atlas_dir.join("session.db")));
    }

    let mut made = Vec::new();
    for (label, source) in sources {
        if !source.exists() {
            println!("Skipping {label}: {} does not exist", source);
            continue;
        }
        let destination = if label == "worldtree" {
            worldtree_backup_path(backup_dir.as_std_path())
                .to_string_lossy()
                .into_owned()
        } else {
            backup_dir
                .join(format!(
                    "{label}-{}.db",
                    atlas_store_sqlite::backup_timestamp()
                ))
                .to_string()
        };
        let info = backup_sqlite_database(source.as_str(), &destination)
            .with_context(|| format!("cannot back up {label} database at {source}"))?;
        println!(
            "Backed up {label}: {} ({} bytes, {} ms, quick_check={})",
            info.path, info.bytes, info.duration_ms, info.quick_check_ok
        );
        made.push(info);
    }

    if matches!(which, "worldtree" | "all") {
        prune_backups(backup_dir.as_std_path(), keep)?;
        let kept = list_backups(backup_dir.as_std_path());
        println!("Worldtree backups kept: {} (limit {keep})", kept.len());
    }

    if cli.json {
        super::print_json(
            "backup",
            serde_json::json!({
                "backups": made,
                "keep": keep,
            }),
        )?;
    }
    Ok(())
}
