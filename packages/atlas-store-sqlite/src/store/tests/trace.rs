use super::*;

use crate::store::{TraceDirection, TraceOptions};

fn node(name: &str, qn: &str, file: &str, kind: NodeKind) -> Node {
    make_node(kind, name, qn, file, "rust")
}

/// a -> b -> c, d -> b, plus a reference edge and an unresolved call target.
fn setup_chain(store: &mut Store) {
    let a = node("a", "a.rs::fn::a", "a.rs", NodeKind::Function);
    let b = node("b", "b.rs::fn::b", "b.rs", NodeKind::Function);
    let c = node("c", "c.rs::fn::c", "c.rs", NodeKind::Function);
    let d = node("d", "d.rs::fn::d", "d.rs", NodeKind::Function);
    let ty = node("TypeA", "t.rs::struct::TypeA", "t.rs", NodeKind::Struct);

    let ab = make_edge(EdgeKind::Calls, "a.rs::fn::a", "b.rs::fn::b", "a.rs");
    let bc = make_edge(EdgeKind::Calls, "b.rs::fn::b", "c.rs::fn::c", "b.rs");
    let db = make_edge(EdgeKind::Calls, "d.rs::fn::d", "b.rs::fn::b", "d.rs");
    let reference = make_edge(
        EdgeKind::References,
        "a.rs::fn::a",
        "t.rs::struct::TypeA",
        "a.rs",
    );
    // Parsers record calls to expression targets that never become nodes.
    let unresolved = make_edge(EdgeKind::Calls, "a.rs::fn::a", "HashMap::new", "a.rs");

    for (file, hash, edges, node_slice) in [
        (
            "a.rs",
            "ha",
            vec![ab, reference, unresolved],
            vec![a.clone()],
        ),
        ("b.rs", "hb", vec![bc], vec![b.clone()]),
        ("c.rs", "hc", vec![], vec![c.clone()]),
        ("d.rs", "hd", vec![db], vec![d.clone()]),
        ("t.rs", "ht", vec![], vec![ty.clone()]),
    ] {
        store
            .replace_file_graph_for_repo(
                "repo_test",
                file,
                hash,
                Some("rust"),
                None,
                &node_slice,
                &edges,
            )
            .unwrap();
    }
}

fn calls() -> [EdgeKind; 1] {
    [EdgeKind::Calls]
}

fn trace(
    store: &Store,
    root: &str,
    direction: TraceDirection,
    kinds: &[EdgeKind],
    depth: u32,
    nodes: usize,
) -> TraceResult {
    let opts = TraceOptions {
        direction,
        edge_kinds: kinds,
        max_depth: depth,
        max_nodes: nodes,
    };
    store
        .trace_calls(root, &opts)
        .unwrap()
        .expect("root symbol must exist")
}

fn qns(result: &TraceResult) -> Vec<&str> {
    result
        .nodes
        .iter()
        .map(|node| node.node.qualified_name.as_str())
        .collect()
}

#[test]
fn trace_down_follows_callees_only() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "a.rs::fn::a", TraceDirection::Down, &kinds, 3, 50);
    assert_eq!(
        qns(&result),
        vec!["a.rs::fn::a", "b.rs::fn::b", "c.rs::fn::c"]
    );
    assert_eq!(result.max_depth_reached, 2);
    assert!(!result.truncated);
}

#[test]
fn trace_up_follows_callers_only() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "c.rs::fn::c", TraceDirection::Up, &kinds, 3, 50);
    assert_eq!(
        qns(&result),
        vec!["c.rs::fn::c", "b.rs::fn::b", "a.rs::fn::a", "d.rs::fn::d"]
    );
}

#[test]
fn trace_both_mixes_directions_one_hop() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "b.rs::fn::b", TraceDirection::Both, &kinds, 1, 50);
    let names = qns(&result);
    assert!(names.contains(&"a.rs::fn::a"));
    assert!(names.contains(&"c.rs::fn::c"));
    assert!(names.contains(&"d.rs::fn::d"));
    assert_eq!(names.len(), 4);
}

#[test]
fn trace_respects_edge_kind_filter() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = [EdgeKind::References];
    let result = trace(&store, "a.rs::fn::a", TraceDirection::Down, &kinds, 3, 50);
    assert_eq!(qns(&result), vec!["a.rs::fn::a", "t.rs::struct::TypeA"]);
}

#[test]
fn trace_drops_unresolved_expression_targets() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "a.rs::fn::a", TraceDirection::Down, &kinds, 3, 50);
    assert!(
        result
            .edges
            .iter()
            .all(|edge| edge.target_qn != "HashMap::new"),
        "expression-level call targets must not appear in a trace"
    );
    assert!(
        result
            .nodes
            .iter()
            .all(|node| node.node.qualified_name != "HashMap::new")
    );
}

#[test]
fn trace_honors_depth_cap() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "a.rs::fn::a", TraceDirection::Down, &kinds, 1, 50);
    assert_eq!(qns(&result), vec!["a.rs::fn::a", "b.rs::fn::b"]);
}

#[test]
fn trace_reports_node_budget_truncation() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let result = trace(&store, "a.rs::fn::a", TraceDirection::Down, &kinds, 3, 2);
    assert_eq!(result.nodes.len(), 2);
    assert!(result.truncated);
}

#[test]
fn trace_missing_root_returns_none() {
    let store = open_in_memory();
    let kinds = calls();
    let opts = TraceOptions::new(TraceDirection::Down, &kinds);
    assert!(
        store
            .trace_calls("missing.rs::fn::nope", &opts)
            .unwrap()
            .is_none()
    );
}

#[test]
fn trace_path_finds_downstream_shortest_path() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "c.rs::fn::c", &opts)
        .unwrap()
        .expect("both endpoints exist");
    let path = result.path.expect("path must exist");
    assert_eq!(
        path.nodes
            .iter()
            .map(|node| node.qualified_name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.rs::fn::a", "b.rs::fn::b", "c.rs::fn::c"]
    );
    assert_eq!(path.edges.len(), 2);
}

#[test]
fn trace_path_respects_direction() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Up,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("c.rs::fn::c", "a.rs::fn::a", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert!(result.path.is_some());
}

#[test]
fn trace_path_returns_none_when_unreachable() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions::new(TraceDirection::Down, &kinds);
    let result = store
        .trace_call_path("a.rs::fn::a", "d.rs::fn::d", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert!(result.path.is_none());
}

#[test]
fn trace_path_honors_depth_cap() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 1,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "c.rs::fn::c", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert!(result.path.is_none());
}

#[test]
fn trace_path_missing_endpoint_returns_none() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions::new(TraceDirection::Down, &kinds);
    assert!(
        store
            .trace_call_path("a.rs::fn::a", "missing.rs::fn::nope", &opts)
            .unwrap()
            .is_none()
    );
}

fn edge_with_confidence(
    kind: EdgeKind,
    src: &str,
    tgt: &str,
    file: &str,
    confidence: f32,
    tier: Option<&str>,
) -> Edge {
    let mut edge = make_edge(kind, src, tgt, file);
    edge.confidence = confidence;
    edge.confidence_tier = tier.map(str::to_owned);
    edge
}

fn file_graph(store: &mut Store, file: &str, nodes: Vec<Node>, edges: Vec<Edge>) {
    store
        .replace_file_graph_for_repo("repo_test", file, file, Some("rust"), None, &nodes, &edges)
        .unwrap();
}

fn path_qns(result: &TracePathResult) -> Vec<String> {
    result
        .path
        .as_ref()
        .expect("path must exist")
        .nodes
        .iter()
        .map(|node| node.qualified_name.clone())
        .collect()
}

#[test]
fn trace_path_prefers_route_with_strongest_weakest_edge() {
    let mut store = open_in_memory();
    let a = node("a", "a.rs::fn::a", "a.rs", NodeKind::Function);
    let b = node("b", "b.rs::fn::b", "b.rs", NodeKind::Function);
    let c = node("c", "c.rs::fn::c", "c.rs", NodeKind::Function);
    let d = node("d", "d.rs::fn::d", "d.rs", NodeKind::Function);
    file_graph(
        &mut store,
        "a.rs",
        vec![a],
        vec![
            edge_with_confidence(
                EdgeKind::Calls,
                "a.rs::fn::a",
                "b.rs::fn::b",
                "a.rs",
                1.0,
                Some("definite"),
            ),
            edge_with_confidence(
                EdgeKind::Calls,
                "a.rs::fn::a",
                "c.rs::fn::c",
                "a.rs",
                1.0,
                Some("definite"),
            ),
        ],
    );
    file_graph(
        &mut store,
        "b.rs",
        vec![b],
        vec![edge_with_confidence(
            EdgeKind::Calls,
            "b.rs::fn::b",
            "d.rs::fn::d",
            "b.rs",
            0.9,
            Some("definite"),
        )],
    );
    file_graph(
        &mut store,
        "c.rs",
        vec![c],
        vec![edge_with_confidence(
            EdgeKind::Calls,
            "c.rs::fn::c",
            "d.rs::fn::d",
            "c.rs",
            0.4,
            None,
        )],
    );
    file_graph(&mut store, "d.rs", vec![d], vec![]);

    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "d.rs::fn::d", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert_eq!(
        path_qns(&result),
        vec!["a.rs::fn::a", "b.rs::fn::b", "d.rs::fn::d"]
    );
    let confidence = result.path_confidence.expect("path confidence present");
    assert_eq!(confidence.label, atlas_core::ProvenanceLabel::Extracted);
    assert_eq!(confidence.score, 0.9);
    assert_eq!(confidence.weakest_hop_index, 2);
    assert_eq!(result.routes_considered, 2);
    assert!(!result.routes_capped);
}

#[test]
fn trace_path_prefers_route_without_import_hub() {
    let mut store = open_in_memory();
    let a = node("a", "a.rs::fn::a", "a.rs", NodeKind::Function);
    let b = node("b", "b.rs::fn::b", "b.rs", NodeKind::Function);
    let d = node("d", "d.rs::fn::d", "d.rs", NodeKind::Function);
    let hub = node("hub", "hub.rs::import::hub", "hub.rs", NodeKind::Import);
    file_graph(
        &mut store,
        "a.rs",
        vec![a],
        vec![
            make_edge(EdgeKind::Calls, "a.rs::fn::a", "b.rs::fn::b", "a.rs"),
            make_edge(
                EdgeKind::Calls,
                "a.rs::fn::a",
                "hub.rs::import::hub",
                "a.rs",
            ),
        ],
    );
    file_graph(
        &mut store,
        "b.rs",
        vec![b],
        vec![make_edge(
            EdgeKind::Calls,
            "b.rs::fn::b",
            "d.rs::fn::d",
            "b.rs",
        )],
    );
    file_graph(
        &mut store,
        "hub.rs",
        vec![hub],
        vec![make_edge(
            EdgeKind::Calls,
            "hub.rs::import::hub",
            "d.rs::fn::d",
            "hub.rs",
        )],
    );
    file_graph(&mut store, "d.rs", vec![d], vec![]);

    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "d.rs::fn::d", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert_eq!(
        path_qns(&result),
        vec!["a.rs::fn::a", "b.rs::fn::b", "d.rs::fn::d"]
    );
    assert_eq!(result.routes_considered, 2);
}

#[test]
fn trace_path_reports_route_cap() {
    let mut store = open_in_memory();
    let a = node("a", "a.rs::fn::a", "a.rs", NodeKind::Function);
    let z = node("z", "z.rs::fn::z", "z.rs", NodeKind::Function);
    let mut a_edges = Vec::new();
    let mut file_nodes: Vec<(String, Vec<Node>, Vec<Edge>)> = Vec::new();
    for index in 0..20 {
        let mid_qn = format!("m{index}.rs::fn::m{index}");
        a_edges.push(make_edge(EdgeKind::Calls, "a.rs::fn::a", &mid_qn, "a.rs"));
        let mut mid_edges = Vec::new();
        for leaf in 0..20 {
            let leaf_qn = format!("n{leaf}.rs::fn::n{leaf}");
            mid_edges.push(make_edge(
                EdgeKind::Calls,
                &mid_qn,
                &leaf_qn,
                &format!("m{index}.rs"),
            ));
        }
        file_nodes.push((
            format!("m{index}.rs"),
            vec![node(
                "m",
                &mid_qn,
                &format!("m{index}.rs"),
                NodeKind::Function,
            )],
            mid_edges,
        ));
    }
    for leaf in 0..20 {
        let leaf_qn = format!("n{leaf}.rs::fn::n{leaf}");
        file_nodes.push((
            format!("n{leaf}.rs"),
            vec![node(
                "n",
                &leaf_qn,
                &format!("n{leaf}.rs"),
                NodeKind::Function,
            )],
            vec![make_edge(
                EdgeKind::Calls,
                &leaf_qn,
                "z.rs::fn::z",
                &format!("n{leaf}.rs"),
            )],
        ));
    }
    file_graph(&mut store, "a.rs", vec![a], a_edges);
    for (file, nodes, edges) in file_nodes {
        file_graph(&mut store, &file, nodes, edges);
    }
    file_graph(&mut store, "z.rs", vec![z], vec![]);

    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 5_000,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "z.rs::fn::z", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert!(result.path.is_some());
    assert_eq!(result.routes_considered, 256);
    assert!(result.routes_capped);
}

#[test]
fn trace_path_retry_hint_suggests_both_directions() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("c.rs::fn::c", "a.rs::fn::a", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert!(result.path.is_none());
    let hint = result.retry_hint.expect("directed miss must hint a retry");
    assert!(hint.contains("direction: both"), "unexpected hint: {hint}");
}

#[test]
fn trace_path_warns_on_near_tie() {
    let mut store = open_in_memory();
    let a = node("a", "a.rs::fn::a", "a.rs", NodeKind::Function);
    let b = node("b", "b.rs::fn::b", "b.rs", NodeKind::Function);
    let c = node("c", "c.rs::fn::c", "c.rs", NodeKind::Function);
    let d = node("d", "d.rs::fn::d", "d.rs", NodeKind::Function);
    file_graph(
        &mut store,
        "a.rs",
        vec![a],
        vec![
            make_edge(EdgeKind::Calls, "a.rs::fn::a", "b.rs::fn::b", "a.rs"),
            make_edge(EdgeKind::Calls, "a.rs::fn::a", "c.rs::fn::c", "a.rs"),
        ],
    );
    file_graph(
        &mut store,
        "b.rs",
        vec![b],
        vec![edge_with_confidence(
            EdgeKind::Calls,
            "b.rs::fn::b",
            "d.rs::fn::d",
            "b.rs",
            1.0,
            Some("definite"),
        )],
    );
    file_graph(
        &mut store,
        "c.rs",
        vec![c],
        vec![edge_with_confidence(
            EdgeKind::Calls,
            "c.rs::fn::c",
            "d.rs::fn::d",
            "c.rs",
            0.95,
            Some("definite"),
        )],
    );
    file_graph(&mut store, "d.rs", vec![d], vec![]);

    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let result = store
        .trace_call_path("a.rs::fn::a", "d.rs::fn::d", &opts)
        .unwrap()
        .expect("both endpoints exist");
    assert_eq!(result.routes_considered, 2);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("near-tie")),
        "expected near-tie warning, got {:?}",
        result.warnings
    );
}

#[test]
fn trace_path_is_deterministic_across_calls() {
    let mut store = open_in_memory();
    setup_chain(&mut store);
    let kinds = calls();
    let opts = TraceOptions {
        direction: TraceDirection::Down,
        edge_kinds: &kinds,
        max_depth: 3,
        max_nodes: 50,
    };
    let first = store
        .trace_call_path("a.rs::fn::a", "c.rs::fn::c", &opts)
        .unwrap()
        .expect("both endpoints exist");
    for _ in 0..3 {
        let next = store
            .trace_call_path("a.rs::fn::a", "c.rs::fn::c", &opts)
            .unwrap()
            .expect("both endpoints exist");
        assert_eq!(path_qns(&next), path_qns(&first));
        assert_eq!(
            next.path_confidence
                .map(|confidence| confidence.weakest_edge_qn),
            first
                .path_confidence
                .as_ref()
                .map(|confidence| confidence.weakest_edge_qn.clone())
        );
        assert_eq!(next.routes_considered, first.routes_considered);
    }
}
