//! First-build repository bootstrap for repos without `.atlas/config.toml`.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use atlas_contentstore::ContentStore;
use atlas_session::SessionStore;
use camino::Utf8Path;
use tracing::debug;

use crate::cli::InitMode;
use crate::install::apply_init_mode;

/// Initialize `.atlas/` state before a non-dry-run build when the repo has no
/// `.atlas/config.toml` yet.
///
/// Mirrors the baseline artifacts `atlas init` prepares: the state directory,
/// auto-tuned config, derived content/session stores, repo registry, and the
/// default `mcp` init-mode assets (`.atlas/.gitignore` and `.atlas/agent/mcp.json`).
/// Existing config is never overwritten.
pub(super) fn ensure_initialized_for_build(repo: &str, db_path: &str) -> Result<bool> {
    let repo_root = Path::new(repo);
    let atlas_dir = atlas_engine::paths::atlas_dir(repo);
    let config_path = atlas_engine::paths::config_path(repo);
    if config_path.exists() {
        return Ok(false);
    }

    fs::create_dir_all(&atlas_dir)
        .with_context(|| format!("cannot create {}", atlas_dir.display()))?;

    write_initial_config(&atlas_dir, repo_root)?;

    let content_db_path = atlas_engine::paths::content_db_path(db_path);
    let mut content_store = ContentStore::open(&content_db_path)
        .with_context(|| format!("cannot open content store at {content_db_path}"))?;
    content_store
        .migrate()
        .with_context(|| format!("cannot migrate content store at {content_db_path}"))?;

    let session_db_path = atlas_engine::paths::session_db_path(db_path);
    SessionStore::open(&session_db_path)
        .with_context(|| format!("cannot open session store at {session_db_path}"))?;

    let repo_registry = super::super::repo::bootstrap_and_save_registry(Utf8Path::new(repo))
        .context("cannot bootstrap repo registry")?;

    // The default init mode is `mcp`, which writes `.atlas/.gitignore` and the
    // copyable `.atlas/agent/mcp.json` asset without touching tracked files.
    apply_init_mode(repo_root, InitMode::Mcp, false, false)
        .context("cannot apply the default init mode")?;

    debug!(
        atlas_dir = %atlas_dir.display(),
        registrations = repo_registry.registrations.len(),
        "build: bootstrapped missing .atlas state"
    );
    Ok(true)
}

fn write_initial_config(atlas_dir: &Path, repo_root: &Path) -> Result<()> {
    let config_path = atlas_dir.join(atlas_engine::paths::ATLAS_CONFIG);
    let system = atlas_engine::config::probe_system();
    match atlas_engine::config::probe_repo(repo_root) {
        Ok(repo_estimate) => {
            atlas_engine::Config::write_auto_template(atlas_dir, &system, &repo_estimate)
                .with_context(|| format!("cannot write config to {}", config_path.display()))?;
        }
        Err(error) => {
            debug!(
                %error,
                "build: repo probe failed; writing standard config template"
            );
            atlas_engine::Config::write_template(
                atlas_dir,
                atlas_engine::config::ConfigTemplateProfile::Standard,
            )
            .with_context(|| format!("cannot write config to {}", config_path.display()))?;
        }
    }
    Ok(())
}
