mod ask;
mod backup_cmd;
mod benchmark;
mod changes;
mod content;
mod context_cmd;
mod docs;
mod docs_gen;
mod doctor_offloaded;
mod experience;
mod feedback;
mod feedback_adjust;
mod graph;
mod graph_objects;
mod health;
mod history;
mod hook;
mod index_cmd;
mod init_wizard;
mod insights;
mod maintenance;
mod memoir;
mod memory;
mod memory_embed;
mod memory_tui;
mod migrate_markdown;
mod overview;
mod platform;
mod postprocess;
mod query;
mod reasoning;
mod repo;
mod session;
mod shell_symbols;
mod skills;
mod symbols;
mod trace;
mod uri;
mod wake_up;

pub use ask::run_ask;
pub use backup_cmd::run_backup;
pub use benchmark::run_benchmark;
pub use changes::{run_detect_changes, run_explain_change, run_impact, run_review_context};
pub use content::run_content;
pub use context_cmd::{run_context, run_shell};
pub use docs::{run_docs_section, run_man};
pub use docs_gen::run_docs;
pub use experience::run_experience;
pub use feedback::run_feedback;
pub use graph::{run_build, run_init, run_status, run_update, run_watch};
pub use graph_objects::{run_communities, run_flows};
pub use health::{run_db_check, run_doctor};
pub use history::run_history;
pub use hook::run_hook;
pub use index_cmd::run_index;
pub use insights::run_insights;
pub use maintenance::{
    run_debug_config, run_debug_graph, run_embedding_config, run_migrate, run_purge_noncanonical,
    run_selfupdate,
};
pub use memoir::run_memoir;
pub use memory::run_memory;
pub use overview::run_overview;
pub use platform::{run_completions, run_install, run_serve, run_serve_daemon, run_serve_http};
pub use postprocess::run_postprocess;
pub use query::{run_embed, run_explain_query, run_query};
pub use reasoning::{run_analyze, run_refactor};
pub use repo::run_repo;
pub use session::run_session;
pub use skills::run_skills;
pub use symbols::run_symbols;
pub use trace::run_trace;
pub use uri::run_uri;
pub use wake_up::run_wake_up;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const GIT_HASH: &str = env!("GIT_HASH");
pub(crate) const GIT_COMMIT_DATE: &str = env!("GIT_COMMIT_DATE");
pub(crate) const GIT_DIRTY: &str = env!("GIT_DIRTY");
pub(crate) const CARGO_PROFILE: &str = env!("CARGO_PROFILE");
pub(crate) const RUSTC_VERSION: &str = env!("RUSTC_VERSION");
pub(crate) const BUILD_DATE: &str = env!("BUILD_DATE");
pub(crate) const LONG_VERSION: &str = env!("ATLAS_LONG_VERSION");

pub fn run_version(cli: &Cli) -> Result<()> {
    if cli.json {
        print_json(
            "version",
            serde_json::json!({
                "version": VERSION,
                "git_hash": GIT_HASH,
                "git_commit_date": GIT_COMMIT_DATE,
                "git_dirty": GIT_DIRTY == "true",
                "cargo_profile": CARGO_PROFILE,
                "rustc_version": RUSTC_VERSION,
                "build_date": BUILD_DATE,
                "long_version": LONG_VERSION
            }),
        )
    } else {
        println!("atlas {LONG_VERSION}");
        Ok(())
    }
}

use std::io;
use std::io::IsTerminal;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use atlas_core::model::{ChangeType, PayloadTruncationMeta};
use atlas_core::{
    BudgetPolicy, GraphReadiness, GraphStats, GraphToolRequirement, ReadinessOverride,
    ReadinessVerdict,
};
use atlas_parser::ParserRegistry;
use atlas_repo::{DiffTarget, canonical_filesystem_path, find_repo_root};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::cli::Cli;

/// One-line payload token-accounting summary for text output.
///
/// JSON output carries the full structured metadata; text stays concise.
pub(crate) fn payload_accounting_text(payload: &PayloadTruncationMeta) -> String {
    let mut detail = Vec::new();
    if let Some(meta) = &payload.token_accounting {
        detail.push(format!("provider: {}", meta.provider));
        if let Some(encoding) = &meta.encoding {
            detail.push(format!("encoding: {encoding}"));
        }
        if let Some(model) = &meta.model {
            detail.push(format!("model: {model}"));
        }
        if meta.fallback_used {
            detail.push("heuristic fallback".to_owned());
        }
    }
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({})", detail.join(", "))
    };
    format!(
        "[payload: {} bytes, {} tokens{}]",
        payload.bytes_emitted, payload.tokens_estimated, suffix
    )
}

/// Unwrap the structured payload of a tool response, turning `isError` results
/// into command errors so the CLI exit code reflects the failure.
pub(crate) fn tool_payload(response: serde_json::Value) -> Result<serde_json::Value> {
    if response.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
        let message = response
            .pointer("/structuredContent/message")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                response
                    .pointer("/content/0/text")
                    .and_then(serde_json::Value::as_str)
            })
            .unwrap_or("tool call failed");
        anyhow::bail!("{message}");
    }
    Ok(response
        .get("structuredContent")
        .cloned()
        .unwrap_or(response))
}

pub(crate) const MACHINE_SCHEMA_VERSION: &str = "atlas_cli.v1";

pub(crate) fn json_envelope(command: &str, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "schema_version": MACHINE_SCHEMA_VERSION,
        "command": command,
        "data": data,
    })
}

pub(crate) fn print_json(command: &str, data: serde_json::Value) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&json_envelope(command, data))?
    );
    Ok(())
}

/// Canonical JSON for tool-backed CLI surfaces.
///
/// Calls the MCP dispatch layer and prints its `structuredContent`, so CLI and
/// MCP cannot drift in field names or nesting.
pub(crate) fn print_tool_json(
    command: &str,
    tool: &str,
    args: serde_json::Value,
    repo_root: &str,
    db_path: &str,
) -> Result<()> {
    let data = tool_json_value(tool, args, repo_root, db_path)?;
    print_json(command, data)
}

/// Execute an MCP tool and return its `structuredContent` payload.
pub(crate) fn tool_json_value(
    tool: &str,
    args: serde_json::Value,
    repo_root: &str,
    db_path: &str,
) -> Result<serde_json::Value> {
    let response = atlas_mcp::call_tool(tool, Some(&args), repo_root, db_path)?;
    Ok(response
        .get("structuredContent")
        .cloned()
        .unwrap_or(response))
}

const CLI_JSON_PAYLOAD_LIMIT_BYTES: usize = 32 * 1024;

/// Print JSON while enforcing the same 32 KB ceiling MCP applies.
///
/// Oversized arrays are halved repeatedly and the payload is marked
/// `payload_truncated` so callers can detect degradation.
pub(crate) fn print_json_bounded(command: &str, data: serde_json::Value) -> Result<()> {
    let mut value = data;
    let mut bytes = serde_json::to_vec(&value)?.len();
    while bytes > CLI_JSON_PAYLOAD_LIMIT_BYTES && shrink_largest_array(&mut value) {
        bytes = serde_json::to_vec(&value)?.len();
    }
    if bytes > CLI_JSON_PAYLOAD_LIMIT_BYTES
        && let Some(object) = value.as_object_mut()
    {
        object.insert("payload_truncated".to_owned(), serde_json::json!(true));
        object.insert(
            "payload_byte_limit".to_owned(),
            serde_json::json!(CLI_JSON_PAYLOAD_LIMIT_BYTES),
        );
    }
    print_json(command, value)
}

fn shrink_largest_array(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => {
            if items.len() > 1 {
                let keep = items.len().div_ceil(2);
                items.truncate(keep);
                return true;
            }
            items.iter_mut().any(shrink_largest_array)
        }
        serde_json::Value::Object(map) => {
            let mut largest: Option<usize> = None;
            let mut largest_size = 0usize;
            for (index, child) in map.values().enumerate() {
                let size = serde_json::to_vec(child)
                    .map(|bytes| bytes.len())
                    .unwrap_or(0);
                if size > largest_size {
                    largest_size = size;
                    largest = Some(index);
                }
            }
            largest
                .and_then(|index| map.values_mut().nth(index))
                .is_some_and(shrink_largest_array)
        }
        _ => false,
    }
}

pub(crate) fn public_graph_stats(store: &Store, _source_repo_id: &str) -> Result<GraphStats> {
    // One counting source for every surface. `status`, `doctor`,
    // `list_graph_stats`, and `debug_graph` all report counts from
    // `Store::graph_stats()`, which excludes `.atlas/synthetic/` metadata rows.
    // Previously this CLI helper re-summed per-file rows while MCP tools used
    // raw `Store::stats()`, producing a 28-node/26-edge/26-file delta.
    Ok(store.graph_stats()?)
}

pub(crate) fn load_budget_policy(repo_root: &str) -> Result<BudgetPolicy> {
    let config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo_root)).unwrap_or_default();
    config.budget_policy()
}

/// Load the configured runtime token counter for context payload budgets.
///
/// A missing/invalid config file yields the default heuristic counter
/// (safe-to-answer); a `fail_closed` tokenizer config propagates its load
/// error so payload truncation never runs without the required tokenizer.
/// Returns the full load result so callers can surface fallback metadata.
pub(crate) fn load_token_counter(
    repo_root: &str,
) -> Result<atlas_engine::config::TokenCounterLoadResult> {
    let atlas_dir = atlas_engine::paths::atlas_dir(repo_root);
    let config = atlas_engine::Config::load(&atlas_dir).unwrap_or_default();
    let atlas_dir_utf8 = camino::Utf8Path::from_path(&atlas_dir)
        .ok_or_else(|| anyhow::anyhow!("atlas dir is not valid UTF-8: {}", atlas_dir.display()))?;
    config.token_counter(atlas_dir_utf8)
}

pub(crate) fn load_embedding_config(
    repo_root: &str,
) -> Result<Option<atlas_search::embed::EmbeddingConfig>> {
    let config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo_root)).unwrap_or_default();
    Ok(config.embedding_backend()?.map(|backend| {
        atlas_search::embed::EmbeddingConfig::new(
            backend.url,
            backend.model,
            backend.timeout_secs,
            backend.max_retries,
            backend.retry_backoff_ms,
        )
    }))
}

pub(crate) fn detect_changes_target(base: &Option<String>, staged: bool) -> DiffTarget {
    if staged {
        DiffTarget::Staged
    } else if let Some(base_ref) = base {
        DiffTarget::BaseRef(base_ref.clone())
    } else {
        DiffTarget::WorkingTree
    }
}

/// Build the parser registry including `[parsers.external]` languages from
/// `<repo_root>/.atlas/config.toml`.
///
/// Best-effort: a misconfigured external parser is reported as a warning here
/// (build/update surface it as a hard error) so read-only surfaces such as
/// `status` and `doctor` can keep answering.
pub(crate) fn parser_registry_from_config(repo_root: &str) -> ParserRegistry {
    let config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo_root)).unwrap_or_default();
    let mut registry = ParserRegistry::with_defaults();
    if let Err(error) = registry.register_externals(&config.parsers.external) {
        tracing::warn!("external parsers unavailable for status checks: {error:#}");
    }
    if let Err(error) = registry.register_extension_aliases(&config.parsers.extension_language) {
        tracing::warn!("parser extension aliases unavailable for status checks: {error:#}");
    }
    registry
}

pub(crate) fn change_tag(change_type: ChangeType) -> &'static str {
    match change_type {
        ChangeType::Added => "A",
        ChangeType::Modified => "M",
        ChangeType::Deleted => "D",
        ChangeType::Renamed => "R",
        ChangeType::Copied => "C",
    }
}

pub(crate) fn augment_changes_with_node_counts(
    changes: &[atlas_core::model::ChangedFile],
    store: Option<&Store>,
) -> Vec<serde_json::Value> {
    changes
        .iter()
        .map(|cf| {
            let node_count = store
                .and_then(|s| s.nodes_by_file(&cf.path).ok())
                .map(|ns| ns.len());
            let mut value = serde_json::to_value(cf).unwrap_or_default();
            if let Some(count) = node_count {
                value["node_count"] = serde_json::json!(count);
            }
            value
        })
        .collect()
}

pub(crate) fn colorize(text: &str, ansi: &str) -> String {
    if io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("\x1b[{ansi}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub(crate) fn query_display_path(node: &atlas_core::Node) -> String {
    node.extra_json
        .as_object()
        .and_then(|extra| {
            extra
                .get("owner_manifest_path")
                .or_else(|| extra.get("workspace_manifest_path"))
        })
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| node.file_path.clone())
}

pub(crate) fn resolve_repo(cli: &Cli) -> Result<String> {
    let cwd = std::env::current_dir().context("cannot determine cwd")?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_repo_with_context(cli, &cwd, home.as_deref())
}

fn resolve_repo_with_context(cli: &Cli, cwd: &Path, home: Option<&Path>) -> Result<String> {
    let (raw, candidate) = if let Some(raw) = cli.repo.as_deref() {
        if raw.is_empty() {
            anyhow::bail!("repository path supplied via --repo must not be empty");
        }
        let expanded = expand_repo_home_prefix(raw, home)?;
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        };
        (raw, candidate)
    } else {
        let cwd_utf8 = Utf8Path::from_path(cwd)
            .ok_or_else(|| anyhow::anyhow!("cwd '{}' is not valid UTF-8", cwd.display()))?;
        let candidate = find_repo_root(cwd_utf8)
            .map(|root| root.into_std_path_buf())
            .unwrap_or_else(|_| cwd.to_path_buf());
        ("startup working directory", candidate)
    };

    canonicalize_repo_directory(raw, &candidate)
}

fn expand_repo_home_prefix(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let path = Path::new(raw);
    let mut components = path.components();
    let Some(Component::Normal(first)) = components.next() else {
        return Ok(path.to_path_buf());
    };
    let Some(first) = first.to_str() else {
        return Ok(path.to_path_buf());
    };

    if matches!(first, "~" | "$HOME" | "${HOME}") {
        let home = home.ok_or_else(|| {
            anyhow::anyhow!(
                "HOME is not set; cannot expand repository path '{raw}' (supported prefixes: ~, $HOME, ${{HOME}})"
            )
        })?;
        if !home.is_absolute() {
            anyhow::bail!(
                "HOME must be an absolute path to expand repository path '{raw}': {}",
                home.display()
            );
        }
        return Ok(home.join(components.as_path()));
    }

    if first.starts_with('~') || first.starts_with('$') {
        anyhow::bail!(
            "unsupported home or environment-variable prefix '{first}' in repository path '{raw}'; supported prefixes: ~, $HOME, ${{HOME}}"
        );
    }

    Ok(path.to_path_buf())
}

fn canonicalize_repo_directory(raw: &str, path: &Path) -> Result<String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| {
                format!(
                    "repository path does not exist: '{raw}' resolved as '{}'",
                    path.display()
                )
            });
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "cannot inspect repository path '{raw}' resolved as '{}'",
                    path.display()
                )
            });
        }
    };
    if !metadata.is_dir() {
        anyhow::bail!(
            "repository path is not a directory: '{raw}' resolved as '{}'",
            path.display()
        );
    }

    let utf8 = Utf8Path::from_path(path).ok_or_else(|| {
        anyhow::anyhow!(
            "repository path '{raw}' resolved as '{}' is not valid UTF-8",
            path.display()
        )
    })?;
    canonical_filesystem_path(utf8)
        .map(|path| path.into_string())
        .with_context(|| {
            format!(
                "failed to canonicalize repository path '{raw}' resolved as '{}'",
                path.display()
            )
        })
}

pub(crate) fn db_path(cli: &Cli, repo: &str) -> String {
    if let Some(p) = &cli.db {
        return p.clone();
    }
    atlas_engine::paths::default_db_path(repo)
}

// ── Canonical graph readiness helpers ────────────────────────────────────────

/// Derive canonical [`GraphReadiness`] from an already-opened store.
///
/// Delegates to the shared derivation in `atlas-agent-events` so the CLI and
/// MCP tools compute identical `stale_index`, `retrieval_unavailable`, and
/// health classes from the same predicate.
pub(crate) fn derive_graph_readiness(
    store: &Store,
    repo_root: &str,
    db_path: &str,
) -> GraphReadiness {
    atlas_agent_events::graph_readiness::derive_graph_readiness(store, repo_root, db_path)
}

/// Derive [`GraphReadiness`] when the store could not be opened.
///
/// Used by command entry points that fail at `Store::open`; the open error is
/// included in the readiness record so blocked messages are consistent.
pub(crate) fn derive_graph_readiness_open_failed(
    repo_root: &str,
    db_path: &str,
    open_error: &str,
) -> GraphReadiness {
    atlas_agent_events::graph_readiness::derive_graph_readiness_open_failed(
        repo_root, db_path, open_error,
    )
}

/// Build [`ReadinessOverride`] from `--allow-stale` / `--allow-partial` flags.
pub(crate) fn readiness_overrides(allow_stale: bool, allow_partial: bool) -> ReadinessOverride {
    ReadinessOverride {
        allow_stale,
        allow_partial,
    }
}

/// Check graph readiness before a graph-backed operation.
///
/// Returns `Ok(Option<warning>)` when the tool is allowed to proceed.
/// When blocked, prints an appropriate error (JSON or text) and returns `Err`.
///
/// Callers should `eprintln!` the returned warning when it is `Some`.
pub(crate) fn check_graph_readiness(
    readiness: &GraphReadiness,
    requirement: GraphToolRequirement,
    overrides: ReadinessOverride,
    command: &str,
    cli: &Cli,
) -> Result<Option<String>> {
    fn blocked_error_code(
        readiness: &GraphReadiness,
        execution_state: atlas_core::GraphExecutionState,
    ) -> &str {
        if readiness.error_code != "none" {
            return &readiness.error_code;
        }
        match execution_state {
            atlas_core::GraphExecutionState::Missing => "missing_graph_db",
            atlas_core::GraphExecutionState::Partial => "degraded_build",
            atlas_core::GraphExecutionState::Corrupt => match readiness.health_class {
                Some(class) => class.as_str(),
                None => "sqlite_corrupt",
            },
            atlas_core::GraphExecutionState::Stale => "stale_index",
            atlas_core::GraphExecutionState::Fresh => "none",
        }
    }

    let verdict = readiness.check_tool(requirement, overrides);
    match verdict {
        ReadinessVerdict::Allowed { warning, .. } => Ok(warning),
        ReadinessVerdict::Blocked {
            execution_state,
            reason,
            suggestions,
        } => {
            let error_code = blocked_error_code(readiness, execution_state);
            let message = atlas_core::graph_health_error_message(error_code);
            if cli.json {
                print_json(
                    command,
                    serde_json::json!({
                        "ok": false,
                        "error_code": error_code,
                        "health_class": readiness.health_class.map(|class| class.as_str()),
                        "message": message,
                        "error": &reason,
                        "reason": &reason,
                        "execution_state": execution_state.as_str(),
                        "suggestions": &suggestions,
                        "blocked": true,
                        "db_path": &readiness.db_path,
                        "repo_root": &readiness.repo_root,
                        "quarantine_path": &readiness.quarantine_path,
                        "recommended_rebuild_command": readiness.recommended_rebuild_command(),
                    }),
                )?;
            } else {
                eprintln!("Error: {reason}");
                for s in &suggestions {
                    eprintln!("  → {s}");
                }
            }
            anyhow::bail!("{reason}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};
    use camino::Utf8Path;
    use std::process::Command as ProcessCommand;

    const GIT_TEST_NAME: &str = "Atlas Test";
    const GIT_TEST_EMAIL: &str = "test@atlas";

    fn cli_with_repo(repo: &str) -> Cli {
        Cli {
            repo: Some(repo.to_owned()),
            db: None,
            verbose: false,
            json: false,
            command: Command::Doctor,
        }
    }

    fn cli_no_repo() -> Cli {
        Cli {
            repo: None,
            db: None,
            verbose: false,
            json: false,
            command: Command::Doctor,
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = ProcessCommand::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", GIT_TEST_NAME)
            .env("GIT_AUTHOR_EMAIL", GIT_TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", GIT_TEST_NAME)
            .env("GIT_COMMITTER_EMAIL", GIT_TEST_EMAIL)
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    }

    fn canonical(path: &Path) -> String {
        canonical_filesystem_path(Utf8Path::from_path(path).unwrap())
            .unwrap()
            .into_string()
    }

    #[test]
    fn resolve_repo_canonicalizes_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        let raw = repo.join("nested").join("..");
        let cli = cli_with_repo(raw.to_str().unwrap());

        assert_eq!(
            resolve_repo_with_context(&cli, dir.path(), None).unwrap(),
            canonical(&repo)
        );
    }

    #[test]
    fn resolve_repo_resolves_relative_path_against_startup_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let cli = cli_with_repo("../repo");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();

        assert_eq!(
            resolve_repo_with_context(&cli, &cwd, None).unwrap(),
            canonical(&repo)
        );
    }

    #[test]
    fn resolve_repo_expands_supported_home_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = home.join("projects").join("foo");
        std::fs::create_dir_all(&repo).unwrap();

        for raw in [
            "~/projects/foo",
            "$HOME/projects/foo",
            "${HOME}/projects/foo",
        ] {
            let cli = cli_with_repo(raw);
            assert_eq!(
                resolve_repo_with_context(&cli, dir.path(), Some(&home)).unwrap(),
                canonical(&repo),
                "failed to resolve {raw}"
            );
        }

        for raw in ["~", "$HOME", "${HOME}"] {
            let cli = cli_with_repo(raw);
            assert_eq!(
                resolve_repo_with_context(&cli, dir.path(), Some(&home)).unwrap(),
                canonical(&home),
                "failed to resolve {raw}"
            );
        }
    }

    #[test]
    fn resolve_repo_requires_home_for_home_prefixes() {
        for raw in ["~", "~/repo", "$HOME/repo", "${HOME}/repo"] {
            let error = resolve_repo_with_context(
                &cli_with_repo(raw),
                Path::new("/unused-startup-cwd"),
                None,
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("HOME is not set"),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn resolve_repo_rejects_unsupported_leading_expansion_syntax() {
        let dir = tempfile::tempdir().unwrap();
        for raw in [
            "$PROJECT_ROOT/repo",
            "${PROJECT_ROOT}/repo",
            "$HOMEfoo/repo",
            "${HOME/repo",
            "~other/repo",
        ] {
            let error =
                resolve_repo_with_context(&cli_with_repo(raw), dir.path(), Some(dir.path()))
                    .unwrap_err()
                    .to_string();
            assert!(
                error.contains("unsupported home or environment-variable prefix"),
                "unexpected error for {raw}: {error}"
            );
        }
    }

    #[test]
    fn resolve_repo_rejects_missing_path_and_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = cli_with_repo("missing");
        let missing_error = resolve_repo_with_context(&missing, dir.path(), None)
            .unwrap_err()
            .to_string();
        assert!(missing_error.contains("repository path does not exist"));

        let file = dir.path().join("file.txt");
        std::fs::write(&file, "not a repository directory").unwrap();
        let file_cli = cli_with_repo(file.to_str().unwrap());
        let file_error = resolve_repo_with_context(&file_cli, dir.path(), None)
            .unwrap_err()
            .to_string();
        assert!(file_error.contains("repository path is not a directory"));
    }

    #[test]
    fn resolve_repo_rejects_empty_path_and_relative_home() {
        let dir = tempfile::tempdir().unwrap();
        let empty_error = resolve_repo_with_context(&cli_with_repo(""), dir.path(), None)
            .unwrap_err()
            .to_string();
        assert!(empty_error.contains("must not be empty"));

        let home_error = resolve_repo_with_context(
            &cli_with_repo("$HOME/repo"),
            dir.path(),
            Some(Path::new("relative-home")),
        )
        .unwrap_err()
        .to_string();
        assert!(home_error.contains("HOME must be an absolute path"));
    }

    #[test]
    fn resolve_repo_no_repo_prefers_git_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        let nested = repo_root.join("packages").join("app");
        std::fs::create_dir_all(&nested).unwrap();
        git(repo_root, &["init", "--quiet"]);

        let cli = cli_no_repo();
        assert_eq!(
            resolve_repo_with_context(&cli, &nested, None).unwrap(),
            canonical(repo_root)
        );
    }

    #[test]
    fn resolve_repo_no_repo_falls_back_to_canonical_cwd_outside_git() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("scratch");
        std::fs::create_dir_all(&nested).unwrap();

        let cli = cli_no_repo();
        assert_eq!(
            resolve_repo_with_context(&cli, &nested, None).unwrap(),
            canonical(&nested)
        );
    }

    #[test]
    fn resolve_repo_does_not_expand_home_syntax_in_middle_of_path() {
        let dir = tempfile::tempdir().unwrap();
        for raw in ["literal/$HOME", "literal/~repo"] {
            let path = dir.path().join(raw);
            std::fs::create_dir_all(&path).unwrap();
            let cli = cli_with_repo(raw);
            assert_eq!(
                resolve_repo_with_context(&cli, dir.path(), Some(dir.path())).unwrap(),
                canonical(&path)
            );
        }
    }

    #[test]
    fn equivalent_repo_forms_produce_same_mcp_instance_identity() {
        use crate::mcp_instance::McpInstance;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = home.join("projects").join("foo");
        std::fs::create_dir_all(&repo).unwrap();

        let absolute = resolve_repo_with_context(
            &cli_with_repo(repo.to_str().unwrap()),
            dir.path(),
            Some(&home),
        )
        .unwrap();
        let from_home = resolve_repo_with_context(
            &cli_with_repo("$HOME/projects/foo"),
            dir.path(),
            Some(&home),
        )
        .unwrap();
        let absolute_instance = McpInstance::for_repo_and_db(
            &absolute,
            &atlas_engine::paths::default_db_path(&absolute),
        )
        .unwrap();
        let home_instance = McpInstance::for_repo_and_db(
            &from_home,
            &atlas_engine::paths::default_db_path(&from_home),
        )
        .unwrap();

        assert_eq!(absolute, from_home);
        assert_eq!(absolute_instance.instance_id, home_instance.instance_id);
        assert_eq!(absolute_instance.db_path, home_instance.db_path);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_repo_canonicalizes_symlinked_repo_path() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let link = dir.path().join("repo-link");
        std::fs::create_dir_all(&repo).unwrap();
        symlink(&repo, &link).unwrap();

        let resolved_repo =
            resolve_repo_with_context(&cli_with_repo(repo.to_str().unwrap()), dir.path(), None)
                .unwrap();
        let resolved_link =
            resolve_repo_with_context(&cli_with_repo(link.to_str().unwrap()), dir.path(), None)
                .unwrap();
        assert_eq!(resolved_repo, resolved_link);
    }
}
