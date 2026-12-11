//! `atlas index migrate-identity`: rekey legacy path-seeded artifact ids.
//!
//! Durable truth files written before portable identities embed the absolute
//! repo root in `identity_value` (and, historically, in `repo_roots` and
//! `repo_root` payload fields). This command:
//!
//! 1. rewrites artifact `identity_value`/`id` to the artifact's portable repo
//!    fingerprint and removes absolute roots from stored payloads;
//! 2. rebuilds the derived content index from the rewritten truth files;
//! 3. rewrites source-id references in the session store and in durable
//!    markdown (excluding artifact payloads, whose ids are content-addressed);
//! 4. reports any historical references left inside artifact payloads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use atlas_adapters::{ArtifactIdentity, generate_source_id};
use atlas_contentstore::{ArtifactRecord, ContentStore};
use atlas_repo::{RepoRegistry, stable_repo_fingerprint};
use atlas_session::SessionStore;
use camino::Utf8Path;
use serde::Serialize;
use serde_json::Value;

use crate::cli::Cli;

use super::{db_path, print_json, resolve_repo};

/// Options for one identity migration run.
#[derive(Debug, Clone, Copy)]
pub struct MigrateIdentityOptions {
    pub dry_run: bool,
    pub keep_payload_paths: bool,
}

#[derive(Debug, Serialize)]
struct IdentityMapping {
    old_source_id: String,
    new_source_id: String,
    old_identity_value: String,
    new_identity_value: String,
}

#[derive(Debug, Serialize)]
struct SkippedArtifact {
    source_id: String,
    reason: String,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct MigrateIdentityReport {
    repo_root: String,
    dry_run: bool,
    artifacts_scanned: usize,
    artifacts_rekeyed: usize,
    payload_paths_scrubbed: usize,
    mappings: Vec<IdentityMapping>,
    skipped: Vec<SkippedArtifact>,
    reference_rows_updated: usize,
    session_ledgers_rewritten: usize,
    markdown_files_updated: usize,
    markdown_references_replaced: usize,
    historical_payload_references: usize,
    indexed_artifacts: usize,
    indexed_chunks: i64,
}

struct PlannedRekey {
    record: ArtifactRecord,
    new_source_id: String,
    new_identity_value: String,
    new_body: String,
    scrubbed_paths: usize,
}

pub fn run_migrate_identity(cli: &Cli, options: MigrateIdentityOptions) -> Result<()> {
    let repo = resolve_repo(cli)?;
    let graph_db = db_path(cli, &repo);
    let report = migrate_identities(&repo, &graph_db, options)?;
    emit_report(cli, &report)
}

pub(crate) fn migrate_identities(
    repo: &str,
    graph_db: &str,
    options: MigrateIdentityOptions,
) -> Result<MigrateIdentityReport> {
    let content_db = atlas_engine::paths::content_db_path(graph_db);
    let session_db = atlas_engine::paths::session_db_path(graph_db);
    let atlas_root = atlas_engine::paths::atlas_dir(repo);

    let mut store = ContentStore::open(&content_db)
        .with_context(|| format!("cannot open content store at {content_db}"))?;
    let artifacts = store.read_artifacts()?;
    let registry = RepoRegistry::load(Utf8Path::new(repo)).ok();
    let candidate_roots = candidate_roots(repo, registry.as_ref(), &artifacts);

    let mut report = MigrateIdentityReport {
        repo_root: repo.to_owned(),
        dry_run: options.dry_run,
        artifacts_scanned: artifacts.len(),
        ..MigrateIdentityReport::default()
    };
    let mut planned = plan_rekeys(
        artifacts,
        &candidate_roots,
        registry.as_ref(),
        options,
        &mut report,
    );
    let planned_scrubbed = planned
        .iter()
        .map(|plan| plan.scrubbed_paths)
        .sum::<usize>();

    if options.dry_run {
        report.artifacts_rekeyed = planned.len();
        report.payload_paths_scrubbed = planned_scrubbed;
        return Ok(report);
    }

    for artifact in &planned {
        store
            .rekey_artifact_truth(
                &artifact.record,
                &artifact.new_source_id,
                &artifact.new_identity_value,
                &artifact.new_body,
            )
            .with_context(|| format!("cannot rekey artifact {}", artifact.record.source_id))?;
        report.artifacts_rekeyed += 1;
        report.payload_paths_scrubbed += artifact.scrubbed_paths;
        report.mappings.push(IdentityMapping {
            old_source_id: artifact.record.source_id.clone(),
            new_source_id: artifact.new_source_id.clone(),
            old_identity_value: artifact.record.identity_value.clone(),
            new_identity_value: artifact.new_identity_value.clone(),
        });
    }
    planned.clear();

    // Derived rows follow truth files. Skip the rebuild when no artifact changed.
    if report.artifacts_rekeyed > 0 {
        let discovered = store.count_artifacts()? as i64;
        store.begin_indexing(repo, discovered)?;
        let (indexed, stats) = match store.rebuild_from_markdown_with_stats(true) {
            Ok(result) => result,
            Err(error) => {
                let _ = store.fail_indexing(repo, &error.to_string());
                return Err(error.into());
            }
        };
        store.finish_indexing(repo, &stats)?;
        report.indexed_artifacts = indexed;
        report.indexed_chunks = stats.chunks_written;
    }

    let replacements = report
        .mappings
        .iter()
        .map(|mapping| (mapping.old_source_id.clone(), mapping.new_source_id.clone()))
        .collect::<Vec<_>>();

    let mut sessions = SessionStore::open(&session_db)
        .with_context(|| format!("cannot open session store at {session_db}"))?;
    if !replacements.is_empty() {
        report.reference_rows_updated = sessions.replace_text_references(&replacements)?;
    }
    report.session_ledgers_rewritten = sessions.rewrite_session_markdown()?;
    drop(sessions);

    if !replacements.is_empty() {
        let (files, occurrences) = rewrite_markdown_references(&atlas_root, &replacements, true)?;
        report.markdown_files_updated = files;
        report.markdown_references_replaced = occurrences;
        report.historical_payload_references =
            count_payload_references(&atlas_root.join("artifacts"), &replacements)?
                + count_payload_references(&atlas_root.join("session_artifacts"), &replacements)?;
    }

    Ok(report)
}

fn plan_rekeys(
    artifacts: Vec<ArtifactRecord>,
    candidate_roots: &[String],
    registry: Option<&RepoRegistry>,
    options: MigrateIdentityOptions,
    report: &mut MigrateIdentityReport,
) -> Vec<PlannedRekey> {
    let mut planned = Vec::new();
    let mut allocated_ids: BTreeMap<String, String> = BTreeMap::new();
    for record in artifacts {
        if record.identity_kind != "artifact_label" {
            report.skipped.push(SkippedArtifact {
                source_id: record.source_id,
                reason: format!("unsupported identity kind '{}'", record.identity_kind),
            });
            continue;
        }

        let split = split_path_identity(&record.identity_value, candidate_roots);
        let new_identity_value = match &split {
            Some((old_root, suffix)) => {
                let Some(seed) = resolve_seed(registry, old_root, &record.repo_fingerprints) else {
                    report.skipped.push(SkippedArtifact {
                        source_id: record.source_id,
                        reason: "no portable seed could be derived".to_owned(),
                    });
                    continue;
                };
                format!("{seed}:{suffix}")
            }
            None => record.identity_value.clone(),
        };

        let (new_body, scrubbed_paths) = if options.keep_payload_paths {
            (record.body.clone(), 0)
        } else {
            scrub_repo_root_paths(&record.body)
        };

        if new_identity_value == record.identity_value && new_body == record.body {
            continue;
        }

        let identity = ArtifactIdentity::artifact_label(new_identity_value.clone());
        let new_source_id = generate_source_id(&identity, &new_body);
        if new_source_id == record.source_id {
            continue;
        }
        if let Some(existing) = allocated_ids.get(&new_source_id) {
            report.skipped.push(SkippedArtifact {
                source_id: record.source_id.clone(),
                reason: format!("duplicate identity already produced by {existing}"),
            });
            continue;
        }
        allocated_ids.insert(new_source_id.clone(), record.source_id.clone());
        planned.push(PlannedRekey {
            record,
            new_source_id,
            new_identity_value,
            new_body,
            scrubbed_paths,
        });
    }
    planned
}

fn candidate_roots(
    repo: &str,
    registry: Option<&RepoRegistry>,
    artifacts: &[ArtifactRecord],
) -> Vec<String> {
    let mut roots = BTreeSet::new();
    roots.insert(repo.to_owned());
    if let Some(registry) = registry {
        for registration in &registry.registrations {
            roots.insert(registration.root.as_str().to_owned());
        }
    }
    for artifact in artifacts {
        roots.extend(artifact.repo_roots.iter().cloned());
    }
    roots.into_iter().collect()
}

/// Resolve the portable seed for an old absolute root.
///
/// A registered remote always wins; otherwise the path-derived fingerprint is
/// used. If the artifact already carries fingerprints, prefer the one that
/// matches the old root, then fall back to the first.
fn resolve_seed(
    registry: Option<&RepoRegistry>,
    old_root: &str,
    fingerprints: &[String],
) -> Option<String> {
    if let Some(registry) = registry
        && let Some(registration) = registry
            .registrations
            .iter()
            .find(|registration| registration.root.as_str() == old_root)
    {
        return Some(stable_repo_fingerprint(
            registration.root.as_path(),
            registration.vcs.remote_url.as_deref(),
        ));
    }
    if let Some(fingerprint) = fingerprints.first() {
        return Some(fingerprint.clone());
    }
    Some(stable_repo_fingerprint(Utf8Path::new(old_root), None))
}

/// Split a legacy `{absolute_root}:{label}` identity into its root and suffix.
fn split_path_identity(identity: &str, candidate_roots: &[String]) -> Option<(String, String)> {
    for root in candidate_roots {
        if let Some(rest) = identity.strip_prefix(root.as_str())
            && let Some(suffix) = rest.strip_prefix(':')
            && !suffix.is_empty()
        {
            return Some((root.clone(), suffix.to_owned()));
        }
    }
    if identity.starts_with('/')
        && let Some((root, suffix)) = identity.split_once(':')
        && !root.is_empty()
        && !suffix.is_empty()
    {
        return Some((root.to_owned(), suffix.to_owned()));
    }
    let bytes = identity.as_bytes();
    if identity.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
        && let Some(index) = identity[2..].find(':')
    {
        let split = 2 + index;
        let suffix = &identity[split + 1..];
        if !suffix.is_empty() {
            return Some((identity[..split].to_owned(), suffix.to_owned()));
        }
    }
    None
}

/// Replace absolute `repo_root` payload values with `null`, preserving the rest
/// of the JSON bytes so the rewrite stays minimal.
fn scrub_repo_root_paths(body: &str) -> (String, usize) {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return (body.to_owned(), 0);
    };
    let mut paths = BTreeSet::new();
    collect_repo_root_paths(&value, &mut paths);
    let mut out = body.to_owned();
    let mut scrubbed = 0;
    for path in paths {
        let Ok(encoded) = serde_json::to_string(&path) else {
            continue;
        };
        for (token, replacement) in [
            (
                format!("\"repo_root\":{encoded}"),
                "\"repo_root\":null".to_owned(),
            ),
            (
                format!("\"repo_root\": {encoded}"),
                "\"repo_root\": null".to_owned(),
            ),
        ] {
            while let Some(index) = out.find(&token) {
                out.replace_range(index..index + token.len(), &replacement);
                scrubbed += 1;
            }
        }
    }
    (out, scrubbed)
}

fn collect_repo_root_paths(value: &Value, paths: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(path)) = map.get("repo_root")
                && is_absolute_path(path)
            {
                paths.insert(path.clone());
            }
            for nested in map.values() {
                collect_repo_root_paths(nested, paths);
            }
        }
        Value::Array(items) => {
            for nested in items {
                collect_repo_root_paths(nested, paths);
            }
        }
        _ => {}
    }
}

fn is_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with('/')
        || (value.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// Rewrite exact source-id tokens in `.atlas/**/*.md`.
///
/// Artifact payloads are excluded when `skip_artifact_payloads` is set: their
/// ids are content-addressed, so rewriting a payload would invalidate the id it
/// was just rekeyed to. Those references are reported separately.
fn rewrite_markdown_references(
    atlas_root: &Path,
    replacements: &[(String, String)],
    skip_artifact_payloads: bool,
) -> Result<(usize, usize)> {
    let mut files = Vec::new();
    collect_markdown_files(atlas_root, &mut files)?;
    let artifacts_dir = atlas_root.join("artifacts");
    let session_artifacts_dir = atlas_root.join("session_artifacts");
    let mut changed_files = 0usize;
    let mut replaced = 0usize;
    for file in files {
        if skip_artifact_payloads
            && (file.starts_with(&artifacts_dir) || file.starts_with(&session_artifacts_dir))
        {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&file) else {
            continue;
        };
        if metadata.len() > 8 * 1024 * 1024 {
            continue;
        }
        let Ok(mut content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mut changed = false;
        for (old, new) in replacements {
            if content.contains(old) {
                replaced += content.matches(old).count();
                content = content.replace(old, new);
                changed = true;
            }
        }
        if changed {
            std::fs::write(&file, content)
                .with_context(|| format!("cannot rewrite {}", file.display()))?;
            changed_files += 1;
        }
    }
    Ok((changed_files, replaced))
}

fn count_payload_references(
    artifacts_dir: &Path,
    replacements: &[(String, String)],
) -> Result<usize> {
    let mut files = Vec::new();
    collect_markdown_files(artifacts_dir, &mut files)?;
    let mut remaining = 0usize;
    for file in files {
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        for (old, _) in replacements {
            remaining += content.matches(old).count();
        }
    }
    Ok(remaining)
}

fn collect_markdown_files(root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", root.display()));
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read {}", root.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("cannot stat {}", path.display()))?;
        if file_type.is_dir() {
            collect_markdown_files(&path, out)?;
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
    Ok(())
}

fn emit_report(cli: &Cli, report: &MigrateIdentityReport) -> Result<()> {
    if cli.json {
        print_json("index.migrate_identity", serde_json::to_value(report)?)?;
        return Ok(());
    }
    if report.dry_run {
        println!(
            "Identity migration plan for {}: {} artifact(s) scanned, {} would be rekeyed, {} payload path(s) would be scrubbed",
            report.repo_root,
            report.artifacts_scanned,
            report.artifacts_rekeyed,
            report.payload_paths_scrubbed,
        );
        println!(
            "Skipped: {}; run without --dry-run to apply",
            report.skipped.len()
        );
        return Ok(());
    }
    println!(
        "Rekeyed {} artifact(s) under {} ({} payload path(s) scrubbed)",
        report.artifacts_rekeyed, report.repo_root, report.payload_paths_scrubbed
    );
    if report.artifacts_rekeyed > 0 {
        println!(
            "Rebuilt retrieval index: {} artifact(s), {} chunk(s)",
            report.indexed_artifacts, report.indexed_chunks
        );
        println!(
            "Rewrote references: {} session row(s), {} markdown file(s) ({} occurrence(s))",
            report.reference_rows_updated,
            report.markdown_files_updated,
            report.markdown_references_replaced
        );
        if report.historical_payload_references > 0 {
            println!(
                "Historical references inside artifact payloads were preserved: {} occurrence(s)",
                report.historical_payload_references
            );
        }
    }
    if report.session_ledgers_rewritten > 0 {
        println!(
            "Rewrote {} session ledger(s) without absolute roots",
            report.session_ledgers_rewritten
        );
    }
    for skipped in &report.skipped {
        println!("Skipped {}: {}", skipped.source_id, skipped.reason);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_contentstore::{ContentStore, SourceMeta};
    use atlas_repo::{
        RepoRegistration, RepoRegistry, RepoRelationship, RepoRelationshipKind, TrustState,
        VcsMetadata, stable_repo_id,
    };
    use atlas_session::{NewSessionEvent, SessionEventType, SessionId, SessionStore};
    use camino::Utf8PathBuf;
    use tempfile::TempDir;

    const REMOTE: &str = "git@example.com:acme/privacy.git";
    const OLD_ROOT: &str = "/home/u/old-repo";

    fn write_registry(repo_root: &str) -> RepoRegistry {
        let root = Utf8PathBuf::from(repo_root);
        let mut registry = RepoRegistry::new(stable_repo_id(root.as_path()));
        registry.upsert(RepoRegistration {
            repo_id: stable_repo_id(root.as_path()),
            root: root.clone(),
            display_alias: ".".to_owned(),
            vcs: VcsMetadata {
                head: None,
                default_branch: None,
                remote_url: Some(REMOTE.to_owned()),
            },
            relationship: RepoRelationship {
                kind: RepoRelationshipKind::Root,
                parent_repo_id: None,
                parent_path: None,
            },
            trust_state: TrustState::Trusted,
            enabled: true,
            include_globs: None,
            exclude_globs: None,
            dependencies: Vec::new(),
        });
        std::fs::create_dir_all(root.join(".atlas")).unwrap();
        registry.save(root.as_path()).unwrap();
        registry
    }

    fn seed_legacy(graph_db: &str) -> (String, String) {
        let body = format!(
            "{{\"hook_event\":\"stop\",\"resume_snapshot\":{{\"repo_root\":\"{OLD_ROOT}\",\"n\":1}}}}"
        );
        let old_identity = format!("{OLD_ROOT}:mcp:stop:handoff");
        let identity = ArtifactIdentity::artifact_label(old_identity.clone());
        let old_id = generate_source_id(&identity, &body);
        let mut store =
            ContentStore::open(&atlas_engine::paths::content_db_path(graph_db)).unwrap();
        store
            .index_artifact(
                SourceMeta {
                    id: old_id.clone(),
                    session_id: None,
                    agent_id: None,
                    source_type: "hook_handoff".to_owned(),
                    label: "hook:mcp:stop:handoff".to_owned(),
                    repo_root: Some(OLD_ROOT.to_owned()),
                    repo_roots: vec![OLD_ROOT.to_owned()],
                    repo_id: None,
                    repo_ids: Vec::new(),
                    identity_kind: identity.kind_str().to_owned(),
                    identity_value: old_identity,
                },
                &body,
                "application/json",
            )
            .unwrap();
        (old_id, body)
    }

    fn seed_session_reference(repo_root: &str, graph_db: &str, old_id: &str) -> SessionId {
        let session_db = atlas_engine::paths::session_db_path(graph_db);
        let session_id = SessionId::derive(repo_root, "main", "cli");
        let mut sessions = SessionStore::open(&session_db).unwrap();
        sessions
            .upsert_session_meta(session_id.clone(), repo_root, "cli", None)
            .unwrap();
        sessions
            .append_event(NewSessionEvent {
                session_id: session_id.clone(),
                event_type: SessionEventType::SessionStart,
                priority: 0,
                payload: serde_json::json!({ "source_id": old_id }),
                created_at: Some("2020-01-01T00:00:00Z".to_owned()),
            })
            .unwrap();
        session_id
    }

    fn seed_markdown_reference(atlas_root: &Path, old_id: &str) {
        std::fs::create_dir_all(atlas_root.join("decisions")).unwrap();
        std::fs::write(
            atlas_root.join("decisions").join("reference.md"),
            format!("---\ndecision_id: reference\n---\nsee {old_id}\n"),
        )
        .unwrap();
    }

    #[test]
    fn rekeys_legacy_identity_scrubs_payload_and_rewrites_references() {
        let dir = TempDir::new().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        write_registry(&repo);
        let graph_db = Path::new(&repo).join(".atlas").join("worldtree.db");
        let graph_db = graph_db.to_string_lossy().into_owned();
        let (old_id, _) = seed_legacy(&graph_db);
        let session_id = seed_session_reference(&repo, &graph_db, &old_id);
        let atlas_root = Path::new(&repo).join(".atlas");
        seed_markdown_reference(&atlas_root, &old_id);

        let report = migrate_identities(
            &repo,
            &graph_db,
            MigrateIdentityOptions {
                dry_run: false,
                keep_payload_paths: false,
            },
        )
        .unwrap();

        assert_eq!(report.artifacts_rekeyed, 1);
        assert_eq!(report.payload_paths_scrubbed, 1);
        assert_eq!(report.mappings.len(), 1);
        assert_eq!(report.mappings[0].old_source_id, old_id);
        let new_id = report.mappings[0].new_source_id.clone();
        assert_ne!(new_id, old_id);
        assert!(!report.mappings[0].new_identity_value.contains(OLD_ROOT));

        let store = ContentStore::open(&atlas_engine::paths::content_db_path(&graph_db)).unwrap();
        let artifacts = store.read_artifacts().unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].source_id, new_id);
        assert!(!artifacts[0].identity_value.contains(OLD_ROOT));
        assert!(!artifacts[0].body.contains(OLD_ROOT));
        assert!(artifacts[0].body.contains("\"repo_root\":null"));
        assert!(store.get_source(&old_id).unwrap().is_none());
        assert!(store.get_source(&new_id).unwrap().is_some());

        let session_db = atlas_engine::paths::session_db_path(&graph_db);
        let sessions = SessionStore::open(&session_db).unwrap();
        let events = sessions.list_events(&session_id).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.payload_json.contains(&new_id))
        );
        assert!(
            events
                .iter()
                .all(|event| !event.payload_json.contains(&old_id))
        );

        let decision =
            std::fs::read_to_string(atlas_root.join("decisions").join("reference.md")).unwrap();
        assert!(decision.contains(&new_id));
        assert!(!decision.contains(&old_id));
    }

    #[test]
    fn dry_run_reports_without_writing() {
        let dir = TempDir::new().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        write_registry(&repo);
        let graph_db = Path::new(&repo).join(".atlas").join("worldtree.db");
        let graph_db = graph_db.to_string_lossy().into_owned();
        let (old_id, _) = seed_legacy(&graph_db);

        let report = migrate_identities(
            &repo,
            &graph_db,
            MigrateIdentityOptions {
                dry_run: true,
                keep_payload_paths: false,
            },
        )
        .unwrap();
        assert_eq!(report.artifacts_rekeyed, 1);
        assert_eq!(report.payload_paths_scrubbed, 1);
        assert!(report.mappings.is_empty());

        let store = ContentStore::open(&atlas_engine::paths::content_db_path(&graph_db)).unwrap();
        let artifacts = store.read_artifacts().unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].source_id, old_id);
        assert!(artifacts[0].body.contains(OLD_ROOT));
    }

    #[test]
    fn splits_posix_and_windows_path_identities() {
        assert_eq!(
            split_path_identity("/home/u/repo:mcp:stop:handoff", &[]),
            Some(("/home/u/repo".to_owned(), "mcp:stop:handoff".to_owned()))
        );
        assert_eq!(
            split_path_identity("C:\\Users\\u\\repo:label:with:colons", &[]),
            Some((
                "C:\\Users\\u\\repo".to_owned(),
                "label:with:colons".to_owned()
            ))
        );
        assert_eq!(split_path_identity("plain-label", &[]), None);
    }

    #[test]
    fn candidate_root_match_wins_over_first_colon_split() {
        let roots = vec!["/repo:name".to_owned()];
        assert_eq!(
            split_path_identity("/repo:name:label", &roots),
            Some(("/repo:name".to_owned(), "label".to_owned()))
        );
    }

    #[test]
    fn scrubs_repo_root_payload_values_without_reformatting() {
        let body = r#"{"a":1,"snapshot":{"repo_root":"/home/u/repo","x":true},"list":[{"repo_root":"/home/u/repo"}]}"#;
        let (out, count) = scrub_repo_root_paths(body);
        assert_eq!(count, 2);
        assert!(!out.contains("/home/u/repo"));
        assert!(out.contains("\"repo_root\":null"));
        assert!(out.contains("\"x\":true"));
        assert!(out.contains("\"a\":1"));
    }

    #[test]
    fn non_json_payloads_are_left_alone() {
        let body = "kind: review\nnot json";
        let (out, count) = scrub_repo_root_paths(body);
        assert_eq!(out, body);
        assert_eq!(count, 0);
    }
}
