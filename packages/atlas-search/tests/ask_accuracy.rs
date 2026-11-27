//! Ask-seed accuracy floor against the Phase 0 fixture corpus.
//!
//! The corpus mixes unique labels, dotted names, an ambiguous name, and a
//! Markdown heading. Accuracy is the fraction of non-ambiguous questions whose
//! gold qualified name appears in the ask seed set. The floor fails CI on
//! retrieval regressions.

use std::collections::BTreeMap;

use atlas_core::{Edge, Node, NodeId, NodeKind, ParsedFile, SearchQuery};
use atlas_search::{AskOptions, ask};
use atlas_store_sqlite::Store;
use serde_json::Value;

const ACCURACY_FLOOR: f64 = 0.8;

fn node(kind: NodeKind, name: &str, qn: &str, file: &str, parent: Option<&str>) -> Node {
    Node {
        id: NodeId::UNSET,
        kind,
        name: name.to_owned(),
        qualified_name: qn.to_owned(),
        file_path: file.to_owned(),
        line_start: 1,
        line_end: 5,
        language: "rust".to_owned(),
        parent_name: parent.map(str::to_owned),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: "h".to_owned(),
        extra_json: Value::Null,
        repo_provenance: None,
    }
}

fn fixture_store() -> Store {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    let groups: BTreeMap<String, Vec<Node>> = BTreeMap::from([
        (
            "src/widget.rs".to_owned(),
            vec![
                node(
                    NodeKind::File,
                    "widget.rs",
                    "src/widget.rs",
                    "src/widget.rs",
                    None,
                ),
                node(
                    NodeKind::Struct,
                    "WidgetMarker",
                    "src/widget.rs::struct::WidgetMarker",
                    "src/widget.rs",
                    Some("src/widget.rs"),
                ),
                node(
                    NodeKind::Method,
                    "render",
                    "src/widget.rs::struct::Widget::method::render",
                    "src/widget.rs",
                    Some("src/widget.rs::struct::Widget"),
                ),
            ],
        ),
        (
            "src/config.rs".to_owned(),
            vec![node(
                NodeKind::Function,
                "parse_config",
                "src/config.rs::fn::parse_config",
                "src/config.rs",
                Some("src/config.rs"),
            )],
        ),
        (
            "src/health.rs".to_owned(),
            vec![node(
                NodeKind::Function,
                "readiness_check",
                "src/health.rs::fn::readiness_check",
                "src/health.rs",
                Some("src/health.rs"),
            )],
        ),
        (
            "src/tests.rs".to_owned(),
            vec![node(
                NodeKind::Function,
                "render",
                "src/tests.rs::fn::render",
                "src/tests.rs",
                Some("src/tests.rs"),
            )],
        ),
        (
            "docs/guide.md".to_owned(),
            vec![
                node(
                    NodeKind::File,
                    "guide.md",
                    "docs/guide.md",
                    "docs/guide.md",
                    None,
                ),
                node(
                    NodeKind::Module,
                    "Usage",
                    "docs/guide.md::heading::document.usage",
                    "docs/guide.md",
                    Some("docs/guide.md"),
                ),
            ],
        ),
    ]);
    let parsed: Vec<ParsedFile> = groups
        .into_iter()
        .map(|(path, nodes)| ParsedFile {
            path,
            language: None,
            hash: "h".to_owned(),
            size: None,
            nodes,
            edges: Vec::<Edge>::new(),
        })
        .collect();
    store
        .replace_files_transactional_for_repo("repo_eval", &parsed)
        .unwrap();
    store
}

#[test]
fn ask_seed_accuracy_meets_floor() {
    let store = fixture_store();
    let corpus: Vec<Value> =
        serde_json::from_str(include_str!("support/ask_eval_queries.json")).unwrap();

    let mut scored = 0usize;
    let mut hits = 0usize;
    for entry in &corpus {
        let question = entry["question"].as_str().unwrap();
        let gold: Vec<&str> = entry["gold"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let options = AskOptions {
            question: question.to_owned(),
            ..AskOptions::default()
        };
        let result = ask(&store, &options).unwrap();
        if entry["expect_ambiguous"].as_bool().unwrap_or(false) {
            assert!(
                result.ambiguity.is_some() || result.seeds.is_empty(),
                "ambiguous question must refuse, got seeds {:?}",
                result.seeds
            );
            continue;
        }
        scored += 1;
        let seed_qns: Vec<&str> = result
            .seeds
            .iter()
            .map(|seed| seed.qualified_name.as_str())
            .collect();
        if gold.iter().any(|qname| seed_qns.contains(qname)) {
            hits += 1;
        } else {
            eprintln!("miss: {question} -> {seed_qns:?} (gold {gold:?})");
        }
    }

    let ask_accuracy = hits as f64 / scored.max(1) as f64;
    assert!(
        ask_accuracy >= ACCURACY_FLOOR,
        "ask seed accuracy {ask_accuracy:.2} below floor {ACCURACY_FLOOR:.2}"
    );

    // FTS-only baseline on the same corpus must not beat ask.
    let mut fts_hits = 0usize;
    for entry in corpus
        .iter()
        .filter(|entry| !entry["expect_ambiguous"].as_bool().unwrap_or(false))
    {
        let question = entry["question"].as_str().unwrap();
        let gold: Vec<&str> = entry["gold"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let term = question.split_whitespace().next().unwrap_or(question);
        let results = store
            .search(&SearchQuery {
                text: term.to_owned(),
                limit: 5,
                ..SearchQuery::default()
            })
            .unwrap_or_default();
        if results
            .iter()
            .any(|hit| gold.contains(&hit.node.qualified_name.as_str()))
        {
            fts_hits += 1;
        }
    }
    let fts_accuracy = fts_hits as f64 / scored.max(1) as f64;
    assert!(
        ask_accuracy + f64::EPSILON >= fts_accuracy,
        "ask accuracy {ask_accuracy:.2} must not trail FTS {fts_accuracy:.2}"
    );
}
