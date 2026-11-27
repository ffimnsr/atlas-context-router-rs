//! Advisory search guard for `pre-tool-use` hooks.
//!
//! Every failure path returns `None`: a guard error must never block the host
//! agent. `strict` mode is explicit opt-in and only denies the first Read/Grep
//! of indexed, fresh code once per session. Suggested commands quote only when
//! `is_safe_command_arg` accepts the term.

use std::collections::BTreeSet;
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

    let target = classify_target(&tool_name, input)?;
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
    let already_seen = mark_seen(repo, &seen_key);
    if already_seen && mode != atlas_engine::SearchGuardMode::Strict {
        return None;
    }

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
    if !fresh {
        text.push_str("(graph is stale; refresh with `atlas update` before trusting the hint)\n");
    }
    let text = sanitize_model_text(&text, 1_500);

    let deny = mode == atlas_engine::SearchGuardMode::Strict
        && fresh
        && !already_seen
        && target.kind.is_search();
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
        return read_target(path);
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
            if let Some(target) = read_target(token) {
                return Some(target);
            }
        }
    }
    None
}

fn read_target(path: &str) -> Option<GuardTarget> {
    let path = path.trim().trim_matches(['"', '\'']);
    if path.is_empty() {
        return None;
    }
    let normalized = path.replace('\\', "/");
    if normalized.contains("/.atlas/") || normalized.starts_with(".atlas/") {
        return Some(GuardTarget {
            kind: TargetKind::Read(normalized.clone()),
            key: normalized,
            reason: None,
            skip: true,
        });
    }
    let rel = normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_owned();
    Some(GuardTarget {
        kind: TargetKind::Read(rel.clone()),
        key: rel,
        reason: None,
        skip: false,
    })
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

/// Record the nudge target; returns true when it was already present.
fn mark_seen(repo: &str, key: &str) -> bool {
    let path = Path::new(repo).join(".atlas/hooks/guard-seen.json");
    let mut seen: BTreeSet<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .map(|entries| entries.into_iter().collect())
        .unwrap_or_default();
    let present = !seen.insert(key.to_owned());
    while seen.len() > MAX_SEEN {
        let Some(first) = seen.iter().next().cloned() else {
            break;
        };
        seen.remove(&first);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string(&seen.into_iter().collect::<Vec<_>>()) {
        let _ = std::fs::write(&path, raw);
    }
    present
}
