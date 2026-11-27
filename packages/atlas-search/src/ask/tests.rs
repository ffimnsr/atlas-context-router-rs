use super::*;
use atlas_core::{EdgeKind, Node, NodeId, NodeKind, ParsedFile, provenance_label};
use serde_json::json;
use std::collections::BTreeMap;

fn node(qn: &str, name: &str, path: &str) -> Node {
    Node {
        id: NodeId::UNSET,
        kind: NodeKind::Function,
        name: name.to_owned(),
        qualified_name: qn.to_owned(),
        file_path: path.to_owned(),
        line_start: 1,
        line_end: 5,
        language: "rust".to_owned(),
        parent_name: None,
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: "hash".to_owned(),
        extra_json: json!({}),
        repo_provenance: None,
    }
}

fn test_node(qn: &str, name: &str, path: &str) -> Node {
    let mut node = node(qn, name, path);
    node.kind = NodeKind::Test;
    node.is_test = true;
    node
}

fn edge(source: &str, target: &str) -> Edge {
    Edge {
        id: 0,
        kind: EdgeKind::Calls,
        source_qn: source.to_owned(),
        target_qn: target.to_owned(),
        file_path: "src/a.rs".to_owned(),
        line: Some(1),
        confidence: 1.0,
        confidence_tier: Some("definite".to_owned()),
        extra_json: json!({}),
        repo_provenance: None,
    }
}

fn store_with(nodes: Vec<Node>, edges: Vec<Edge>) -> Store {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let mut files: BTreeMap<String, Vec<Node>> = BTreeMap::new();
    for node in nodes {
        files.entry(node.file_path.clone()).or_default().push(node);
    }
    for edge in &edges {
        files.entry(edge.file_path.clone()).or_default();
    }
    let parsed: Vec<ParsedFile> = files
        .into_iter()
        .map(|(path, nodes)| ParsedFile {
            path: path.clone(),
            language: Some("rust".to_owned()),
            hash: "hash".to_owned(),
            size: None,
            nodes,
            edges: edges
                .iter()
                .filter(|edge| edge.file_path == path)
                .cloned()
                .collect(),
        })
        .collect();
    store
        .replace_files_transactional_for_repo("repo_a", &parsed)
        .unwrap();
    store
}

fn options(question: &str) -> AskOptions {
    AskOptions {
        question: question.to_owned(),
        ..AskOptions::default()
    }
}

#[test]
fn exact_name_scores_above_substring_and_seeds_first() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::render", "render", "src/a.rs"),
            node("src/a.rs::fn::render_widget", "render_widget", "src/a.rs"),
        ],
        vec![],
    );
    let result = ask(&store, &options("render")).unwrap();
    assert!(!result.no_match);
    assert_eq!(result.seeds[0].name, "render");
    assert_eq!(result.rendered.lines().next().unwrap(), "Question: render");
    assert!(result.rendered.contains("[seed] function render"));
}

#[test]
fn per_term_guarantee_seeds_every_matched_term() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::render_widget", "render_widget", "src/a.rs"),
            node("src/b.rs::struct::Widget", "Widget", "src/b.rs"),
        ],
        vec![],
    );
    let result = ask(&store, &options("render widget")).unwrap();
    let names: Vec<&str> = result.seeds.iter().map(|seed| seed.name.as_str()).collect();
    assert!(names.contains(&"render_widget"), "names: {names:?}");
    assert!(names.contains(&"Widget"), "names: {names:?}");
}

#[test]
fn docs_and_test_nodes_are_demoted() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::render", "render", "src/a.rs"),
            test_node("tests/a.rs::test::render", "render", "tests/a.rs"),
            node(
                "docs/render.md::heading::render",
                "render",
                "docs/render.md",
            ),
        ],
        vec![],
    );
    let result = ask(&store, &options("render pipeline")).unwrap();
    assert_eq!(result.seeds[0].qualified_name, "src/a.rs::fn::render");
}

#[test]
fn ambiguous_exact_question_refuses_with_candidates() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::render", "render", "src/a.rs"),
            node("src/b.rs::fn::render", "render", "src/b.rs"),
        ],
        vec![],
    );
    let result = ask(&store, &options("render")).unwrap();
    let ambiguity = result.ambiguity.expect("must refuse");
    assert_eq!(ambiguity.candidates.len(), 2);
    assert!(result.seeds.is_empty());
}

#[test]
fn no_match_reports_no_match() {
    let store = store_with(
        vec![node("src/a.rs::fn::render", "render", "src/a.rs")],
        vec![],
    );
    let result = ask(&store, &options("nonexistent_zzz")).unwrap();
    assert!(result.no_match);
    assert!(result.seeds.is_empty());
    assert!(!result.warnings.is_empty());
}

#[test]
fn near_tie_warns_for_equal_scoring_seeds() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::alpha", "alpha", "src/a.rs"),
            node("src/b.rs::fn::beta", "beta", "src/b.rs"),
        ],
        vec![],
    );
    let result = ask(&store, &options("alpha beta")).unwrap();
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("near-tie")),
        "warnings: {:?}",
        result.warnings
    );
}

#[test]
fn traversal_collects_connected_edges_by_mode() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::alpha", "alpha", "src/a.rs"),
            node("src/b.rs::fn::beta", "beta", "src/b.rs"),
            node("src/c.rs::fn::gamma", "gamma", "src/c.rs"),
        ],
        vec![
            edge("src/a.rs::fn::alpha", "src/b.rs::fn::beta"),
            edge("src/b.rs::fn::beta", "src/c.rs::fn::gamma"),
        ],
    );
    let mut opts = options("alpha");
    opts.depth = 2;
    let bfs = ask(&store, &opts).unwrap();
    assert_eq!(bfs.nodes.len(), 3, "two hops must reach gamma");
    assert_eq!(bfs.edges.len(), 2);

    let mut dfs_opts = options("alpha");
    dfs_opts.mode = AskMode::Dfs;
    dfs_opts.depth = 2;
    let dfs = ask(&store, &dfs_opts).unwrap();
    assert_eq!(dfs.nodes.len(), 3);
}

#[test]
fn explicit_seed_resolution_reports_unresolved() {
    let store = store_with(
        vec![node("src/a.rs::fn::alpha", "alpha", "src/a.rs")],
        vec![],
    );
    let mut opts = options("anything");
    opts.seeds = vec!["alpha".to_owned(), "missing::fn::nope".to_owned()];
    let result = ask(&store, &opts).unwrap();
    assert!(!result.no_match);
    assert_eq!(result.seeds.len(), 1);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("unresolved explicit seed"))
    );
}

#[test]
fn render_keeps_seeds_and_is_byte_stable() {
    let store = store_with(
        vec![
            node("src/a.rs::fn::alpha", "alpha", "src/a.rs"),
            node("src/b.rs::fn::beta", "beta", "src/b.rs"),
        ],
        vec![edge("src/a.rs::fn::alpha", "src/b.rs::fn::beta")],
    );
    let opts = options("alpha");
    let first = ask(&store, &opts).unwrap();
    let second = ask(&store, &opts).unwrap();
    assert_eq!(first.rendered, second.rendered);
    assert!(first.rendered.contains("[seed] function alpha"));
    assert!(
        first.rendered.contains("calls:extracted:1.00"),
        "edge line must carry provenance: {}",
        first.rendered
    );
}

#[test]
fn provenance_label_for_ask_edges_is_extracted() {
    assert_eq!(
        provenance_label(1.0, Some("definite")),
        atlas_core::ProvenanceLabel::Extracted
    );
}
