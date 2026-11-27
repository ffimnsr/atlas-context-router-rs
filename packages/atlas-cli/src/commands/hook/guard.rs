//! Advisory search guard for `pre-tool-use` hooks.
//!
//! Every failure path returns `None`: a guard error must never block the host
//! agent. `strict` mode is explicit opt-in and only denies the first Read/Grep
//! of indexed, fresh code once per session. Suggested commands quote only when
//! `is_safe_command_arg` accepts the term.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use atlas_core::{GraphExecutionState, is_safe_command_arg, sanitize_model_text};
use atlas_store_sqlite::Store;
use serde_json::{Value, json};

const MAX_TERMS: usize = 3;
const MAX_HINTS: usize = 5;
const MAX_SEEN: usize = 500;

pub(crate) struct GuardDecision {
    pub text: String,
    pub deny: bool,
}

pub(crate) fn evaluate(repo: &str, db_path: &str, payload: &Value) -> Option<GuardDecision> {
    let config = atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo)).ok()?;
    let mode = config.hooks.search_guard;
    if mode == atlas_engine::SearchGuardMode::Off {
        return None;
    }

    let tool_name = payload
        .get("tool_name")
        .or_else(|| payload.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let input = payload
        .get("tool_input")
        .or_else(|| payload.get("input"))
        .and_then(Value::as_object);

    let target = classify_target(&tool_name, input, repo)?;
    if target.skip {
        return None;
    }

    let store = Store::open(db_path).ok()?;
    let readiness = atlas_agent_events::derive_graph_readiness(&store, repo, db_path);
    if readiness.execution_state == GraphExecutionState::Missing {
        return None;
    }
    let fresh = readiness.execution_state == GraphExecutionState::Fresh;

    let (terms, hints) = match &target.kind {
        TargetKind::Search(terms) => {
            let candidates =
                atlas_store_sqlite::ask_candidates(&store, terms, None, MAX_HINTS).ok()?;
            if candidates.is_empty() {
                return None;
            }
            let hints: Vec<String> = candidates
                .iter()
                .take(MAX_HINTS)
                .map(|node| {
                    format!(
                        "- {} {} [{}] {}:{}",
                        node.kind.as_str(),
                        sanitize_model_text(&node.name, 120),
                        sanitize_model_text(&node.qualified_name, 240),
                        sanitize_model_text(&node.file_path, 200),
                        node.line_start
                    )
                })
                .collect();
            (terms.clone(), hints)
        }
        TargetKind::Read(path) => {
            let nodes = store.nodes_by_file(path).ok()?;
            if nodes.is_empty() {
                return None;
            }
            let hints: Vec<String> = nodes
                .iter()
                .take(MAX_HINTS)
                .map(|node| {
                    format!(
                        "- {} {} [{}] {}:{}",
                        node.kind.as_str(),
                        sanitize_model_text(&node.name, 120),
                        sanitize_model_text(&node.qualified_name, 240),
                        sanitize_model_text(&node.file_path, 200),
                        node.line_start
                    )
                })
                .collect();
            (Vec::new(), hints)
        }
    };

    let session = payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let seen_key = format!("{session}|{}", target.key);
    let prior = stage_for(repo, &seen_key);
    let (deny, stage) = plan_decision(mode, fresh, prior)?;
    record_stage(repo, &seen_key, stage);

    let mut text = String::new();
    if let Some(reason) = &target.reason {
        text.push_str(reason);
        text.push('\n');
    }
    if target.kind.is_search() {
        let term_text = terms.join(" ");
        let command_term = if is_safe_command_arg(&terms.join("_")) {
            term_text.clone()
        } else {
            String::new()
        };
        text.push_str(&format!(
            "Atlas graph hint: query the graph before raw reads.\nSuggested: atlas ask \"{}\"\n",
            sanitize_model_text(&command_term, 200)
        ));
    } else {
        text.push_str("Atlas graph hint: this file is indexed; use `atlas context <symbol>` for a bounded view.\n");
    }
    for hint in &hints {
        text.push_str(hint);
        text.push('\n');
    }
    if let Some(note) = stale_note(fresh) {
        text.push_str(note);
    }
    let text = sanitize_model_text(&text, 1_500);

    Some(GuardDecision { text, deny })
}

/// Print or attach the guard decision to hook output.
pub(crate) fn emit(cli_json: bool, decision: &GuardDecision, result_json: &mut Value) {
    if cli_json {
        result_json["guard"] = json!({
            "deny": decision.deny,
            "text": decision.text,
        });
        return;
    }
    if decision.deny {
        let output = json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": decision.text,
            }
        });
        println!("{output}");
    } else {
        println!("{}", decision.text);
    }
}

enum TargetKind {
    Search(Vec<String>),
    Read(String),
}

impl TargetKind {
    fn is_search(&self) -> bool {
        matches!(self, Self::Search(_))
    }
}

struct GuardTarget {
    kind: TargetKind,
    key: String,
    reason: Option<String>,
    skip: bool,
}

fn classify_target(
    tool_name: &str,
    input: Option<&serde_json::Map<String, Value>>,
    repo: &str,
) -> Option<GuardTarget> {
    let tool_lower = tool_name.to_ascii_lowercase();
    if tool_lower == "grep" {
        let pattern = input
            .and_then(|input| input.get("pattern"))
            .and_then(Value::as_str)?;
        let terms = identifier_terms(pattern);
        if terms.is_empty() {
            return None;
        }
        return Some(GuardTarget {
            key: format!("grep:{}", terms.join(",")),
            kind: TargetKind::Search(terms),
            reason: None,
            skip: false,
        });
    }
    if tool_lower == "read" {
        let path = input
            .and_then(|input| input.get("file_path").or_else(|| input.get("path")))
            .and_then(Value::as_str)?;
        return read_target(path, repo);
    }

    // Bash: inspect the command string for grep/rg or file-read commands.
    let command = input
        .and_then(|input| input.get("command"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let command_name = tokens
        .first()
        .map(|token| token.rsplit('/').next().unwrap_or(token))
        .unwrap_or_default();
    if matches!(command_name, "grep" | "rg" | "egrep" | "fgrep") {
        let patterns: Vec<&str> = tokens
            .iter()
            .skip(1)
            .filter(|token| !token.starts_with('-'))
            .copied()
            .collect();
        let terms = patterns
            .iter()
            .flat_map(|pattern| identifier_terms(pattern))
            .take(MAX_TERMS)
            .collect::<Vec<_>>();
        if terms.is_empty() {
            return None;
        }
        return Some(GuardTarget {
            key: format!("bash-grep:{}", terms.join(",")),
            kind: TargetKind::Search(terms),
            reason: None,
            skip: false,
        });
    }
    if matches!(
        command_name,
        "cat" | "head" | "tail" | "sed" | "less" | "more"
    ) {
        for token in tokens.iter().skip(1) {
            if token.starts_with('-') || token.starts_with('+') {
                continue;
            }
            if let Some(target) = read_target(token, repo) {
                return Some(target);
            }
        }
    }
    None
}

fn read_target(path: &str, repo: &str) -> Option<GuardTarget> {
    let path = path.trim().trim_matches(['"', '\'']);
    if path.is_empty() {
        return None;
    }
    let normalized = path.replace('\\', "/");
    if is_atlas_output(&normalized) {
        return Some(skipped_read(normalized));
    }

    let repo_normalized = Path::new(repo).to_string_lossy().replace('\\', "/");
    let repo_normalized = repo_normalized.trim_end_matches('/');
    let rel = if Path::new(&normalized).is_absolute() {
        let Some(stripped) = normalized.strip_prefix(repo_normalized) else {
            return Some(skipped_read(normalized));
        };
        stripped.trim_start_matches('/').to_owned()
    } else {
        if normalized == ".." || normalized.starts_with("../") {
            return Some(skipped_read(normalized));
        }
        normalized
            .strip_prefix("./")
            .unwrap_or(&normalized)
            .to_owned()
    };
    Some(GuardTarget {
        kind: TargetKind::Read(rel.clone()),
        key: rel,
        reason: None,
        skip: false,
    })
}

fn is_atlas_output(normalized: &str) -> bool {
    normalized.contains("/.atlas/") || normalized.starts_with(".atlas/")
}

fn skipped_read(normalized: String) -> GuardTarget {
    GuardTarget {
        kind: TargetKind::Read(normalized.clone()),
        key: normalized,
        reason: None,
        skip: true,
    }
}

fn identifier_terms(input: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = BTreeSet::new();
    let mut current = String::new();
    for ch in input.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            push_term(&mut terms, &mut seen, &current);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_term(&mut terms, &mut seen, &current);
    }
    terms.truncate(MAX_TERMS);
    terms
}

fn push_term(terms: &mut Vec<String>, seen: &mut BTreeSet<String>, term: &str) {
    const SKIP: &[&str] = &[
        "def", "fn", "func", "function", "class", "struct", "impl", "return", "let", "var",
        "const", "pub", "async", "await", "self", "this", "true", "false", "null", "nil",
    ];
    let lower = term.to_ascii_lowercase();
    if lower.len() < 2 || SKIP.contains(&lower.as_str()) || !seen.insert(lower.clone()) {
        return;
    }
    terms.push(lower);
}

fn stale_note(fresh: bool) -> Option<&'static str> {
    (!fresh).then_some("(graph is stale; refresh with `atlas update` before trusting the hint)\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Deny,
    Nudge,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Nudge => "nudge",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "deny" => Some(Self::Deny),
            "nudge" => Some(Self::Nudge),
            _ => None,
        }
    }
}

/// Decide the next guard action for one session/target pair.
///
/// - strict, first sighting of indexed fresh code: deny once (Read or Grep)
/// - after a deny, restate exactly one nudge
/// - otherwise nudge once per session/target, then stay silent
fn plan_decision(
    mode: atlas_engine::SearchGuardMode,
    fresh: bool,
    prior: Option<Stage>,
) -> Option<(bool, Stage)> {
    match prior {
        Some(Stage::Nudge) => None,
        Some(Stage::Deny) => Some((false, Stage::Nudge)),
        None => {
            if mode == atlas_engine::SearchGuardMode::Strict && fresh {
                Some((true, Stage::Deny))
            } else {
                Some((false, Stage::Nudge))
            }
        }
    }
}

/// Clear remembered guard state for one session so post-compact nudges restate.
pub(crate) fn reset_session(repo: &str, session: &str) {
    let path = stages_path(repo);
    let mut stages = load_stages(&path);
    let prefix = format!("{session}|");
    stages.retain(|key, _| !key.starts_with(&prefix));
    write_stages(&path, &stages);
}

fn stages_path(repo: &str) -> std::path::PathBuf {
    Path::new(repo).join(".atlas/hooks/guard-seen.json")
}

fn load_stages(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
        .unwrap_or_default()
}

fn write_stages(path: &Path, stages: &BTreeMap<String, String>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string(stages) {
        let _ = std::fs::write(path, raw);
    }
}

fn stage_for(repo: &str, key: &str) -> Option<Stage> {
    load_stages(&stages_path(repo))
        .get(key)
        .and_then(|value| Stage::parse(value))
}

fn record_stage(repo: &str, key: &str, stage: Stage) {
    let path = stages_path(repo);
    let mut stages = load_stages(&path);
    stages.insert(key.to_owned(), stage.as_str().to_owned());
    while stages.len() > MAX_SEEN {
        let Some(first) = stages.keys().next().cloned() else {
            break;
        };
        stages.remove(&first);
    }
    write_stages(&path, &stages);
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_engine::SearchGuardMode;

    fn input(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn malformed_payloads_fail_open() {
        assert!(classify_target("", None, "/repo").is_none());
        assert!(classify_target("grep", None, "/repo").is_none());
        let grep = input(json!({ "pattern": "!!!" }));
        assert!(classify_target("grep", Some(&grep), "/repo").is_none());
        let read = input(json!({ "file_path": 42 }));
        assert!(classify_target("read", Some(&read), "/repo").is_none());
        assert!(
            evaluate(
                "/nonexistent-atlas-repo",
                "/nonexistent-atlas-repo/worldtree.db",
                &json!({ "tool_name": "grep", "tool_input": { "pattern": "needle" } })
            )
            .is_none(),
            "missing repo/config must fail open"
        );
    }

    #[test]
    fn out_of_project_and_atlas_reads_are_skipped() {
        let outside = input(json!({ "file_path": "/etc/passwd" }));
        let target = classify_target("read", Some(&outside), "/repo").unwrap();
        assert!(target.skip);

        let escape = input(json!({ "file_path": "../outside.rs" }));
        let target = classify_target("read", Some(&escape), "/repo").unwrap();
        assert!(target.skip);

        let atlas = input(json!({ "file_path": ".atlas/worldtree.db" }));
        let target = classify_target("read", Some(&atlas), "/repo").unwrap();
        assert!(target.skip);

        let inside = input(json!({ "file_path": "/repo/src/lib.rs" }));
        let target = classify_target("read", Some(&inside), "/repo").unwrap();
        assert!(!target.skip);
        assert_eq!(target.key, "src/lib.rs");

        let relative = input(json!({ "file_path": "./src/lib.rs" }));
        let target = classify_target("read", Some(&relative), "/repo").unwrap();
        assert!(!target.skip);
        assert_eq!(target.key, "src/lib.rs");
    }

    #[test]
    fn strict_denies_once_then_nudges_then_stays_silent() {
        assert_eq!(
            plan_decision(SearchGuardMode::Strict, true, None),
            Some((true, Stage::Deny))
        );
        assert_eq!(
            plan_decision(SearchGuardMode::Strict, true, Some(Stage::Deny)),
            Some((false, Stage::Nudge))
        );
        assert_eq!(
            plan_decision(SearchGuardMode::Strict, true, Some(Stage::Nudge)),
            None
        );
    }

    #[test]
    fn strict_never_denies_stale_targets_and_nudge_mode_never_denies() {
        assert_eq!(
            plan_decision(SearchGuardMode::Strict, false, None),
            Some((false, Stage::Nudge))
        );
        assert_eq!(
            plan_decision(SearchGuardMode::Nudge, true, None),
            Some((false, Stage::Nudge))
        );
    }

    #[test]
    fn stale_graphs_are_softened_never_hidden() {
        assert!(stale_note(false).unwrap().contains("graph is stale"));
        assert!(stale_note(true).is_none());
    }

    #[test]
    fn nudge_budget_is_one_per_session_target_and_resets_on_compact() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        let key = "session-a|grep:needle";
        assert_eq!(stage_for(repo, key), None);
        record_stage(repo, key, Stage::Nudge);
        assert_eq!(stage_for(repo, key), Some(Stage::Nudge));
        assert_eq!(stage_for(repo, "session-b|grep:needle"), None);

        reset_session(repo, "session-a");
        assert_eq!(stage_for(repo, key), None);
    }

    #[test]
    fn budget_eviction_keeps_state_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        for index in 0..MAX_SEEN + 10 {
            record_stage(repo, &format!("session|key{index}"), Stage::Nudge);
        }
        let stages = load_stages(&stages_path(repo));
        assert_eq!(stages.len(), MAX_SEEN);
    }
}
