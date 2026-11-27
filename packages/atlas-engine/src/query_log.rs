//! Opt-in JSONL query ledger for `ask` and `query_graph`.
//!
//! Disabled unless `[search] query_log_path` is set. Records only metadata —
//! timestamps, kind, question text, seed names, counts, duration, and the
//! truncation flag — never node bodies, payloads, or source snippets.

use std::io::Write;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::config::Config;

/// One ledger record.
#[derive(Debug, Serialize)]
pub struct QueryLogEntry<'a> {
    pub ts: String,
    pub kind: &'a str,
    pub question: &'a str,
    pub seeds: &'a [String],
    pub nodes_returned: usize,
    pub duration_ms: u128,
    pub truncated: bool,
}

/// Append one record when the ledger is configured. Best-effort: logging must
/// never fail the query.
pub fn record(config: &Config, entry: &QueryLogEntry<'_>) {
    let Some(path) = config.search.query_log_path.as_deref() else {
        return;
    };
    let _ = append(path, entry).with_context(|| format!("cannot append query log at {path}"));
}

fn append(path: &str, entry: &QueryLogEntry<'_>) -> Result<()> {
    let path = std::path::Path::new(path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create query log directory {}", parent.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("cannot open query log {}", path.display()))?;
    let line = serde_json::to_string(entry).context("cannot serialize query log entry")?;
    writeln!(file, "{line}").context("cannot write query log entry")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_path_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default();
        record(
            &config,
            &QueryLogEntry {
                ts: "2026-01-01T00:00:00Z".to_owned(),
                kind: "ask",
                question: "where is build",
                seeds: &["a.rs::fn::build".to_owned()],
                nodes_returned: 1,
                duration_ms: 1,
                truncated: false,
            },
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn configured_path_records_metadata_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.jsonl");
        let mut config = Config::default();
        config.search.query_log_path = Some(path.to_string_lossy().into_owned());
        record(
            &config,
            &QueryLogEntry {
                ts: "2026-01-01T00:00:00Z".to_owned(),
                kind: "ask",
                question: "where is build",
                seeds: &["a.rs::fn::build".to_owned()],
                nodes_returned: 3,
                duration_ms: 2,
                truncated: false,
            },
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"kind\":\"ask\""));
        assert!(raw.contains("\"nodes_returned\":3"));
        assert!(!raw.contains("source_lines"));
        assert!(!raw.contains("payload"));
    }
}
