use super::*;
use atlas_core::{NodeId, ParsedFile};
use serde_json::json;

fn node(kind: NodeKind, name: &str, qn: &str, path: &str, parent: Option<&str>) -> Node {
    Node {
        id: NodeId::UNSET,
        kind,
        name: name.to_owned(),
        qualified_name: qn.to_owned(),
        file_path: path.to_owned(),
        line_start: 1,
        line_end: 5,
        language: "rust".to_owned(),
        parent_name: parent.map(str::to_owned),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: "hash".to_owned(),
        extra_json: json!({}),
        repo_provenance: None,
    }
}

fn heading(path: &str, qn: &str, line_start: u32, line_end: u32, mentions: &[(&str, u32)]) -> Node {
    let mut node = node(NodeKind::Module, "Section", qn, path, Some(path));
    node.language = "markdown".to_owned();
    node.line_start = line_start;
    node.line_end = line_end;
    node.extra_json = json!({
        "mentions": mentions
            .iter()
            .map(|(text, line)| json!({"text": text, "line": line}))
            .collect::<Vec<_>>()
    });
    node
}

fn file_node(path: &str) -> Node {
    let mut node = node(
        NodeKind::File,
        path.rsplit('/').next().unwrap_or(path),
        path,
        path,
        None,
    );
    node.language = "rust".to_owned();
    node
}

fn persist(store: &mut Store, files: Vec<Vec<Node>>) {
    let mut grouped: std::collections::BTreeMap<String, Vec<Node>> =
        std::collections::BTreeMap::new();
    for nodes in files {
        for node in nodes {
            grouped
                .entry(node.file_path.clone())
                .or_default()
                .push(node);
        }
    }
    let parsed: Vec<ParsedFile> = grouped
        .into_iter()
        .map(|(path, nodes)| {
            let language = nodes
                .iter()
                .find(|node| node.kind == NodeKind::File)
                .map(|node| node.language.clone())
                .unwrap_or_else(|| "rust".to_owned());
            ParsedFile {
                path,
                language: Some(language),
                hash: "hash".to_owned(),
                size: None,
                nodes,
                edges: Vec::new(),
            }
        })
        .collect();
    store
        .replace_files_transactional_for_repo("repo_a", &parsed)
        .unwrap();
}

fn write_doc(dir: &tempfile::TempDir, path: &str, content: &str) {
    let full = dir.path().join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, content).unwrap();
}

fn setup() -> (Store, tempfile::TempDir) {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/lib.rs"),
                node(
                    NodeKind::Struct,
                    "Widget",
                    "src/lib.rs::struct::Widget",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
                node(
                    NodeKind::Method,
                    "render",
                    "src/lib.rs::struct::Widget::method::render",
                    "src/lib.rs",
                    Some("src/lib.rs::struct::Widget"),
                ),
                node(
                    NodeKind::Function,
                    "sleep",
                    "src/time.rs::fn::sleep",
                    "src/time.rs",
                    Some("src/time.rs"),
                ),
                file_node("src/time.rs"),
            ],
            vec![heading(
                "docs/guide.md",
                "docs/guide.md::heading::document.usage",
                1,
                8,
                &[
                    ("Widget", 3),
                    ("src/lib.rs::Widget::render", 4),
                    ("render", 5),
                    ("time.sleep", 6),
                ],
            )],
        ],
    );
    (store, dir)
}

#[test]
fn resolves_path_bare_and_rejects_dotted_foreign_qualifier() {
    let (mut store, dir) = setup();
    write_doc(
        &dir,
        "docs/guide.md",
        "# Usage\n\nUse `Widget` then `src/lib.rs::Widget::render` then `render` then `time.sleep`.\n",
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let summary = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(summary.docs_scanned, 1);
    assert_eq!(summary.resolved, 2, "Widget and path-qualified render");
    let edges = store
        .edges_by_file_for_repo("repo_a", "docs/guide.md")
        .unwrap();
    let mention_edges: Vec<_> = edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::References)
        .collect();
    assert_eq!(mention_edges.len(), 2);
    assert!(mention_edges.iter().any(|edge| {
        edge.target_qn == "src/lib.rs::struct::Widget"
            && edge.confidence_tier.as_deref() == Some(MENTION_TIER)
    }));
    assert!(mention_edges.iter().any(|edge| {
        edge.target_qn == "src/lib.rs::struct::Widget::method::render"
            && edge.confidence_tier.as_deref() == Some(MENTION_PATH_TIER)
    }));
    assert!(
        mention_edges.iter().all(|edge| {
            edge.repo_provenance.as_ref().map(|p| p.repo_id.as_str()) == Some("repo_a")
        }),
        "mention edges must carry hydrated repo provenance for integrity checks"
    );
    assert!(
        !mention_edges
            .iter()
            .any(|edge| edge.target_qn.contains("::fn::sleep")),
        "time.sleep must not bind a repo-local sleep"
    );
}

#[test]
fn ambiguous_bare_mentions_never_emit_edges() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/a.rs"),
                node(
                    NodeKind::Function,
                    "render",
                    "src/a.rs::fn::render",
                    "src/a.rs",
                    Some("src/a.rs"),
                ),
                node(
                    NodeKind::Function,
                    "render",
                    "src/b.rs::fn::render",
                    "src/b.rs",
                    Some("src/b.rs"),
                ),
                file_node("src/b.rs"),
            ],
            vec![heading(
                "docs/a.md",
                "docs/a.md::heading::document.x",
                1,
                5,
                &[("render", 2)],
            )],
        ],
    );
    write_doc(&dir, "docs/a.md", "# X\n\n`render`\n");
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let summary = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(summary.resolved, 0);
    assert_eq!(summary.ambiguous, 1);
    assert!(
        store
            .edges_by_file_for_repo("repo_a", "docs/a.md")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn relative_citations_are_confined_to_document_directory() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/lib.rs"),
                node(
                    NodeKind::Method,
                    "render",
                    "src/lib.rs::struct::Widget::method::render",
                    "src/lib.rs",
                    Some("src/lib.rs::struct::Widget"),
                ),
                file_node("docs/local.rs"),
                node(
                    NodeKind::Function,
                    "helper",
                    "docs/local.rs::fn::helper",
                    "docs/local.rs",
                    Some("docs/local.rs"),
                ),
            ],
            vec![heading(
                "docs/deep/guide.md",
                "docs/deep/guide.md::heading::document.guide",
                1,
                8,
                &[
                    ("../local.rs::helper", 3),
                    ("../../src/lib.rs::Widget::render", 4),
                    ("../../../src/lib.rs::Widget", 5),
                ],
            )],
        ],
    );
    write_doc(
        &dir,
        "docs/deep/guide.md",
        "# Guide\n\nUse `../local.rs::helper`, `../../src/lib.rs::Widget::render`, and `../../../src/lib.rs::Widget`.\n",
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let summary = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(summary.resolved, 2);
    assert_eq!(summary.ambiguous, 0);
    let targets: Vec<String> = store
        .edges_by_file_for_repo("repo_a", "docs/deep/guide.md")
        .unwrap()
        .into_iter()
        .filter(|edge| edge.confidence_tier.as_deref() == Some(MENTION_PATH_TIER))
        .map(|edge| edge.target_qn)
        .collect();
    assert!(targets.contains(&"docs/local.rs::fn::helper".to_owned()));
    assert!(targets.contains(&"src/lib.rs::struct::Widget::method::render".to_owned()));
    assert_eq!(targets.len(), 2, "escaping relative cite must not bind");
}

#[test]
fn doc_only_edit_refreshes_mention_edges() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/lib.rs"),
                node(
                    NodeKind::Struct,
                    "Widget",
                    "src/lib.rs::struct::Widget",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
                node(
                    NodeKind::Struct,
                    "Gadget",
                    "src/lib.rs::struct::Gadget",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
            ],
            vec![heading(
                "docs/guide.md",
                "docs/guide.md::heading::document.usage",
                1,
                5,
                &[("Widget", 2)],
            )],
        ],
    );
    write_doc(
        &dir,
        "docs/guide.md",
        "# Usage\n\n`Widget` in `src/lib.rs`\n",
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let first = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(first.resolved, 1);

    persist(
        &mut store,
        vec![vec![heading(
            "docs/guide.md",
            "docs/guide.md::heading::document.usage",
            1,
            5,
            &[("Gadget", 2)],
        )]],
    );
    let second = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(second.resolved, 1);
    let targets: Vec<String> = store
        .edges_by_file_for_repo("repo_a", "docs/guide.md")
        .unwrap()
        .into_iter()
        .map(|edge| edge.target_qn)
        .collect();
    assert_eq!(targets, vec!["src/lib.rs::struct::Gadget".to_owned()]);
}

#[test]
fn code_only_edit_refreshes_mention_edges() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![file_node("src/lib.rs")],
            vec![heading(
                "docs/guide.md",
                "docs/guide.md::heading::document.usage",
                1,
                5,
                &[("Widget", 2)],
            )],
        ],
    );
    write_doc(
        &dir,
        "docs/guide.md",
        "# Usage\n\n`Widget` in `src/lib.rs`\n",
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let before = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(before.resolved, 0);

    persist(
        &mut store,
        vec![vec![
            file_node("src/lib.rs"),
            node(
                NodeKind::Struct,
                "Widget",
                "src/lib.rs::struct::Widget",
                "src/lib.rs",
                Some("src/lib.rs"),
            ),
        ]],
    );
    let after = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(after.resolved, 1);
    let targets: Vec<String> = store
        .edges_by_file_for_repo("repo_a", "docs/guide.md")
        .unwrap()
        .into_iter()
        .map(|edge| edge.target_qn)
        .collect();
    assert_eq!(targets, vec!["src/lib.rs::struct::Widget".to_owned()]);
}

#[test]
fn prose_label_requires_section_evidence_and_refresh_is_idempotent() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/lib.rs"),
                node(
                    NodeKind::Function,
                    "render",
                    "src/lib.rs::fn::render",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
            ],
            vec![heading(
                "docs/guide.md",
                "docs/guide.md::heading::document.usage",
                1,
                5,
                &[("render", 2)],
            )],
        ],
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();

    write_doc(&dir, "docs/guide.md", "# Usage\n\nCall `render` here.\n");
    let no_evidence = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(no_evidence.ambiguous, 1);
    assert_eq!(no_evidence.resolved, 0);

    write_doc(
        &dir,
        "docs/guide.md",
        "# Usage\n\nCall `render` in `src/lib.rs`.\n",
    );
    let first = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    let second = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(first, second);
    assert_eq!(first.resolved, 1);
    let edges = store
        .edges_by_file_for_repo("repo_a", "docs/guide.md")
        .unwrap();
    assert_eq!(
        edges
            .iter()
            .filter(|edge| edge.confidence_tier.as_deref() == Some(MENTION_TIER))
            .count(),
        1
    );
}

#[test]
fn multi_heading_markdown_preserves_mentions_from_all_headings() {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    persist(
        &mut store,
        vec![
            vec![
                file_node("src/lib.rs"),
                node(
                    NodeKind::Struct,
                    "Widget",
                    "src/lib.rs::struct::Widget",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
                node(
                    NodeKind::Struct,
                    "Gadget",
                    "src/lib.rs::struct::Gadget",
                    "src/lib.rs",
                    Some("src/lib.rs"),
                ),
            ],
            vec![
                heading(
                    "docs/multi.md",
                    "docs/multi.md::heading::document.first",
                    1,
                    4,
                    &[("Widget", 2)],
                ),
                heading(
                    "docs/multi.md",
                    "docs/multi.md::heading::document.second",
                    5,
                    8,
                    &[("Gadget", 6)],
                ),
            ],
        ],
    );
    write_doc(
        &dir,
        "docs/multi.md",
        "# First\n\n`Widget` in `src/lib.rs`\n\n# Second\n\n`Gadget` in `src/lib.rs`\n",
    );
    let root = Utf8Path::from_path(dir.path()).unwrap();
    let summary = refresh_doc_mentions(&mut store, root, "repo_a").unwrap();
    assert_eq!(summary.docs_scanned, 2);
    assert_eq!(summary.resolved, 2);
    let edges = store
        .edges_by_file_for_repo("repo_a", "docs/multi.md")
        .unwrap();
    assert_eq!(
        edges.len(),
        2,
        "both headings must retain their mention edges"
    );
    assert!(edges.iter().any(|e| {
        e.source_qn == "docs/multi.md::heading::document.first"
            && e.target_qn == "src/lib.rs::struct::Widget"
    }));
    assert!(edges.iter().any(|e| {
        e.source_qn == "docs/multi.md::heading::document.second"
            && e.target_qn == "src/lib.rs::struct::Gadget"
    }));
}
