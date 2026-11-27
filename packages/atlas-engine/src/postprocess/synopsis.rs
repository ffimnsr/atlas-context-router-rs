//! `file_synopsis` postprocess stage: deterministic one-sentence file summary.

use std::collections::BTreeSet;
use std::time::Instant;

use anyhow::{Context, Result};
use atlas_core::{
    GraphStats, NodeKind, PostprocessExecutionMode, PostprocessStageStatus,
    PostprocessStageSummary, is_structural_node, sanitize_model_text,
};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use super::{POSTPROCESS_STAGE_FILE_SYNOPSIS, scope_file_count};

const MAX_NAMES: usize = 5;
const MAX_IMPORTS: usize = 3;
const MAX_SYNOPSIS_CHARS: usize = 300;

/// Rewrite `extra_json.synopsis` for every File node in scope.
pub(crate) fn build_file_synopsis_stage(
    store: &Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    mode: PostprocessExecutionMode,
    stats: &GraphStats,
    changed_files: &[String],
) -> Result<PostprocessStageSummary> {
    let started = Instant::now();
    let scope: Option<BTreeSet<&str>> = (mode == PostprocessExecutionMode::ChangedOnly)
        .then(|| changed_files.iter().map(String::as_str).collect());
    let nodes = store.list_all_nodes().context("cannot list graph nodes")?;
    let mut updated = 0usize;
    for file_node in nodes.iter().filter(|node| node.kind == NodeKind::File) {
        if let Some(scope) = &scope
            && !scope.contains(file_node.file_path.as_str())
        {
            continue;
        }
        let members = store
            .nodes_by_file_for_repo(source_repo_id, &file_node.file_path)
            .unwrap_or_default();
        let names: Vec<&str> = members
            .iter()
            .filter(|node| !is_structural_node(node))
            .map(|node| node.name.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_NAMES)
            .collect();
        let imports: Vec<&str> = members
            .iter()
            .filter(|node| node.kind == NodeKind::Import)
            .map(|node| node.name.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_IMPORTS)
            .collect();
        let community = store
            .communities_for_node(&file_node.qualified_name)
            .ok()
            .and_then(|communities| communities.into_iter().next())
            .map(|community| community.name);
        let leading = leading_comment(repo_root, &file_node.file_path);

        let mut sentence = String::new();
        if let Some(leading) = leading {
            sentence.push_str(&leading);
            sentence.push(' ');
        }
        sentence.push_str(&format!("`{}`", file_node.file_path));
        if names.is_empty() {
            sentence.push_str(" defines no indexed symbols");
        } else {
            sentence.push_str(&format!(" defines {}", names.join(", ")));
        }
        if !imports.is_empty() {
            sentence.push_str(&format!("; imports {}", imports.join(", ")));
        }
        if let Some(community) = community {
            sentence.push_str(&format!("; part of {community}"));
        }
        sentence.push('.');
        let text = sanitize_model_text(&sentence, MAX_SYNOPSIS_CHARS);

        let mut extra = file_node
            .extra_json
            .as_object()
            .cloned()
            .unwrap_or_default();
        extra.insert(
            "synopsis".to_owned(),
            serde_json::json!({ "text": text, "synopsis_version": 1 }),
        );
        store
            .set_node_extra_json_for_repo(
                source_repo_id,
                &file_node.qualified_name,
                &serde_json::Value::Object(extra),
            )
            .context("cannot persist file synopsis")?;
        updated += 1;
    }

    Ok(PostprocessStageSummary {
        stage: POSTPROCESS_STAGE_FILE_SYNOPSIS.to_string(),
        status: PostprocessStageStatus::Completed,
        mode,
        affected_file_count: scope_file_count(mode, stats, changed_files),
        item_count: updated,
        elapsed_ms: started.elapsed().as_millis() as u64,
        error_code: None,
        message: Some("file synopses refreshed".to_string()),
        details: serde_json::json!({ "synopsis_version": 1 }),
    })
}

fn leading_comment(repo_root: &Utf8Path, file_path: &str) -> Option<String> {
    let content = std::fs::read_to_string(repo_root.join(file_path)).ok()?;
    for line in content.lines().take(10) {
        let trimmed = line.trim();
        let body = trimmed
            .strip_prefix("//!")
            .or_else(|| trimmed.strip_prefix("///"))
            .or_else(|| trimmed.strip_prefix("//"))
            .or_else(|| trimmed.strip_prefix('#'))
            .map(str::trim)
            .filter(|body| !body.is_empty() && !body.starts_with('!'));
        if let Some(body) = body {
            return Some(body.to_owned());
        }
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{Edge, NodeId, ParsedFile};

    fn node(kind: NodeKind, name: &str, qn: &str, file: &str) -> atlas_core::Node {
        atlas_core::Node {
            id: NodeId::UNSET,
            kind,
            name: name.to_owned(),
            qualified_name: qn.to_owned(),
            file_path: file.to_owned(),
            line_start: 1,
            line_end: 2,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "h".to_owned(),
            extra_json: serde_json::Value::Null,
            repo_provenance: None,
        }
    }

    #[test]
    fn synopsis_is_deterministic_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "//! Module purpose.\npub fn build() {}\n",
        )
        .unwrap();
        let mut store = Store::open(":memory:").unwrap();
        store.migrate().unwrap();
        let nodes = vec![
            node(NodeKind::File, "lib.rs", "src/lib.rs", "src/lib.rs"),
            node(
                NodeKind::Function,
                "build",
                "src/lib.rs::fn::build",
                "src/lib.rs",
            ),
        ];
        store
            .replace_files_transactional_for_repo(
                "repo_a",
                &[ParsedFile {
                    path: "src/lib.rs".to_owned(),
                    language: Some("rust".to_owned()),
                    hash: "h".to_owned(),
                    size: None,
                    nodes,
                    edges: Vec::<Edge>::new(),
                }],
            )
            .unwrap();
        let stats = GraphStats {
            file_count: 1,
            node_count: 2,
            edge_count: 0,
            nodes_by_kind: Vec::new(),
            languages: Vec::new(),
            last_indexed_at: None,
        };
        let first = build_file_synopsis_stage(
            &store,
            repo_root,
            "repo_a",
            PostprocessExecutionMode::Full,
            &stats,
            &[],
        )
        .unwrap();
        assert_eq!(first.item_count, 1);
        let node = store
            .node_by_qname("src/lib.rs")
            .unwrap()
            .expect("file node");
        let synopsis = &node.extra_json["synopsis"];
        assert_eq!(synopsis["synopsis_version"], 1);
        let text = synopsis["text"].as_str().unwrap();
        assert!(text.contains("Module purpose"));
        assert!(text.contains("build"));
        assert!(text.chars().count() <= MAX_SYNOPSIS_CHARS);

        build_file_synopsis_stage(
            &store,
            repo_root,
            "repo_a",
            PostprocessExecutionMode::Full,
            &stats,
            &[],
        )
        .unwrap();
        let again = store.node_by_qname("src/lib.rs").unwrap().unwrap();
        assert_eq!(again.extra_json["synopsis"], synopsis.clone());
    }
}
