use super::*;
use atlas_core::{EdgeKind, ParsedFile};

fn parsed(path: &str, edges: Vec<Edge>) -> ParsedFile {
    ParsedFile {
        path: path.to_owned(),
        language: Some("rust".to_owned()),
        hash: "hash".to_owned(),
        size: None,
        nodes: vec![],
        edges,
    }
}

fn edge(source: &str, target: &str, confidence: f32, tier: &str) -> Edge {
    Edge {
        id: 0,
        kind: EdgeKind::Calls,
        source_qn: source.to_owned(),
        target_qn: target.to_owned(),
        file_path: "src/a.rs".to_owned(),
        line: Some(10),
        confidence,
        confidence_tier: Some(tier.to_owned()),
        extra_json: Value::Null,
        repo_provenance: None,
    }
}

fn store_with(files: Vec<ParsedFile>) -> Store {
    let mut store = Store::open(":memory:").unwrap();
    store.migrate().unwrap();
    store
        .replace_files_transactional_for_repo("repo_a", &files)
        .unwrap();
    store
}

#[test]
fn folds_duplicates_into_strongest_row_weakest_first() {
    let mut weak = edge("a::fn::a", "b::fn::b", 0.4, "text");
    weak.file_path = "src/b.rs".to_owned();
    weak.line = Some(30);
    let mut mid = edge("a::fn::a", "b::fn::b", 0.65, "same_package");
    mid.file_path = "src/c.rs".to_owned();
    mid.line = Some(20);
    let strong = edge("a::fn::a", "b::fn::b", 1.0, "definite");
    let mut store = store_with(vec![
        parsed("src/a.rs", vec![strong]),
        parsed("src/b.rs", vec![weak]),
        parsed("src/c.rs", vec![mid]),
    ]);

    let summary = store.fold_duplicate_edges_for_repo("repo_a").unwrap();
    assert_eq!(summary.groups_folded, 1);
    assert_eq!(summary.rows_removed, 2);

    let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    assert_eq!(edges.len(), 1);
    let evidence = store.edge_evidence(&edges[0]);
    assert_eq!(evidence.len(), 3);
    assert!(evidence[0].primary);
    assert_eq!(evidence[0].confidence, 1.0);
    assert_eq!(evidence[1].confidence, 0.4);
    assert_eq!(evidence[2].confidence, 0.65);
}

#[test]
fn fold_is_idempotent_for_already_folded_rows() {
    let mut store = store_with(vec![
        parsed(
            "src/a.rs",
            vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
        ),
        parsed(
            "src/b.rs",
            vec![edge("a::fn::a", "b::fn::b", 0.6, "same_package")],
        ),
    ]);
    store.fold_duplicate_edges_for_repo("repo_a").unwrap();
    let second = store.fold_duplicate_edges_for_repo("repo_a").unwrap();
    assert_eq!(second, FoldSummary::default());
    let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(store.edge_evidence(&edges[0]).len(), 2);
}

#[test]
fn fold_merges_new_copy_with_existing_evidence() {
    let mut store = store_with(vec![
        parsed(
            "src/a.rs",
            vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
        ),
        parsed(
            "src/b.rs",
            vec![edge("a::fn::a", "b::fn::b", 0.6, "same_package")],
        ),
    ]);
    store.fold_duplicate_edges_for_repo("repo_a").unwrap();
    // A later update adds one more call site.
    let mut newer = edge("a::fn::a", "b::fn::b", 0.3, "text");
    newer.file_path = "src/d.rs".to_owned();
    newer.line = Some(40);
    store
        .replace_files_transactional_for_repo("repo_a", &[parsed("src/d.rs", vec![newer])])
        .unwrap();
    store.fold_duplicate_edges_for_repo("repo_a").unwrap();

    let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    let evidence = store.edge_evidence(&edges[0]);
    assert_eq!(evidence.len(), 3, "existing copies must survive refold");
    assert_eq!(evidence[1].file_path, "src/d.rs");
}

#[test]
fn fold_caps_evidence_at_eight_sites() {
    let mut files = vec![parsed(
        "src/a.rs",
        vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
    )];
    for index in 0..12 {
        let mut copy = edge(
            "a::fn::a",
            "b::fn::b",
            0.9 - (index as f32 / 100.0),
            "same_file",
        );
        copy.file_path = format!("src/copy{index}.rs");
        copy.line = Some(index + 1);
        let path = copy.file_path.clone();
        files.push(parsed(&path, vec![copy]));
    }
    let mut store = store_with(files);
    store.fold_duplicate_edges_for_repo("repo_a").unwrap();
    let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    let evidence = store.edge_evidence(&edges[0]);
    assert_eq!(evidence.len(), MAX_ALSO_SEEN + 1);
    // Weakest first after the primary.
    assert!(evidence[1].confidence <= evidence[evidence.len() - 1].confidence);
}

#[test]
fn confidence_mix_for_repo_matches_recorded_tiers() {
    let store = store_with(vec![parsed(
        "src/a.rs",
        vec![
            edge("a::fn::a", "b::fn::b", 1.0, "definite"),
            edge("a::fn::a", "c::fn::c", 0.65, "same_package"),
            edge("a::fn::a", "d::fn::d", 0.3, "text"),
        ],
    )]);
    let mix = store.confidence_mix_for_repo("repo_a").unwrap();
    assert_eq!(mix.extracted, 1);
    assert_eq!(mix.inferred, 1);
    assert_eq!(mix.ambiguous, 1);
    assert_eq!(mix.by_tier.get("definite"), Some(&1));
}

#[test]
fn delete_edges_by_tier_prefix_uses_indexed_range_bounds() {
    let mut store = store_with(vec![parsed(
        "src/a.rs",
        vec![
            edge("a::fn::a", "b::fn::b", 1.0, "import_file"),
            edge("a::fn::a", "c::fn::c", 0.95, "import_symbol"),
            edge("a::fn::a", "d::fn::d", 0.9, "heritage_import"),
        ],
    )]);
    store
        .replace_files_transactional_for_repo(
            "repo_b",
            &[parsed(
                "src/a.rs",
                vec![edge("a::fn::a", "b::fn::b", 1.0, "import_file")],
            )],
        )
        .unwrap();

    let upper = super::super::graph::prefix_upper_bound("import_").unwrap();
    let plan: Vec<String> = store
        .conn
        .prepare(
            "EXPLAIN QUERY PLAN
             DELETE FROM edges
             WHERE source_repo_id = ?1
               AND confidence_tier >= ?2
               AND confidence_tier < ?3",
        )
        .unwrap()
        .query_map(params!["repo_a", "import_", upper], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let plan_text = plan.join("\n");
    assert!(
        plan_text.contains("idx_edges_repo_confidence_tier")
            && plan_text.contains("confidence_tier>?")
            && plan_text.contains("confidence_tier<?"),
        "expected indexed range scan on idx_edges_repo_confidence_tier, got: {plan_text}"
    );

    let removed = store
        .delete_edges_by_tier_prefix_for_repo("repo_a", "import_")
        .unwrap();
    assert_eq!(removed, 2);
    let remaining_a = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    assert_eq!(remaining_a.len(), 1);
    assert_eq!(
        remaining_a[0].confidence_tier.as_deref(),
        Some("heritage_import")
    );
    let remaining_b = store.edges_by_file_for_repo("repo_b", "src/a.rs").unwrap();
    assert_eq!(remaining_b.len(), 1, "sibling repo edges must survive");
}

#[test]
fn fold_duplicate_edges_scoped_merges_cross_file_copies_and_isolates_repos() {
    let mut copy = edge("a::fn::a", "b::fn::b", 0.6, "same_package");
    copy.file_path = "src/b.rs".to_owned();
    copy.line = Some(25);
    let mut unrelated_a = edge("x::fn::x", "y::fn::y", 1.0, "definite");
    unrelated_a.file_path = "src/u1.rs".to_owned();
    let mut unrelated_b = edge("x::fn::x", "y::fn::y", 0.5, "text");
    unrelated_b.file_path = "src/u2.rs".to_owned();

    let mut store = store_with(vec![
        parsed(
            "src/a.rs",
            vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
        ),
        parsed("src/b.rs", vec![copy]),
        parsed("src/u1.rs", vec![unrelated_a]),
        parsed("src/u2.rs", vec![unrelated_b]),
    ]);
    let mut repo_b_edge = edge("a::fn::a", "b::fn::b", 0.4, "text");
    repo_b_edge.file_path = "src/b.rs".to_owned();
    store
        .replace_files_transactional_for_repo("repo_b", &[parsed("src/b.rs", vec![repo_b_edge])])
        .unwrap();

    let summary = store
        .fold_duplicate_edges_for_repo_scoped("repo_a", Some(&["src/b.rs".to_owned()]))
        .unwrap();
    assert_eq!(summary.groups_folded, 1);
    assert_eq!(summary.rows_removed, 1);

    let a_edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
    assert_eq!(a_edges.len(), 1);
    assert_eq!(store.edge_evidence(&a_edges[0]).len(), 2);
    assert!(
        store
            .edges_by_file_for_repo("repo_a", "src/b.rs")
            .unwrap()
            .is_empty()
    );
    // Untouched files' duplicates were not part of the scope.
    assert_eq!(
        store
            .edges_by_file_for_repo("repo_a", "src/u2.rs")
            .unwrap()
            .len(),
        1
    );
    // Sibling repo is untouched.
    assert_eq!(
        store
            .edges_by_file_for_repo("repo_b", "src/b.rs")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn replace_doc_mention_edges_batch_writes_all_files_atomically() {
    let mut store = store_with(vec![]);
    let mut e1 = edge(
        "docs/a.md::heading::h1",
        "src/lib.rs::fn::f",
        0.95,
        "markdown_mention",
    );
    e1.kind = EdgeKind::References;
    e1.file_path = "docs/a.md".to_owned();
    let mut e2 = edge(
        "docs/b.md::heading::h2",
        "src/lib.rs::fn::g",
        1.0,
        "markdown_mention_path",
    );
    e2.kind = EdgeKind::References;
    e2.file_path = "docs/b.md".to_owned();

    let inserted = store
        .replace_doc_mention_edges_batch_for_repo(
            "repo_a",
            &[("docs/a.md", &[e1]), ("docs/b.md", &[e2])],
        )
        .unwrap();
    assert_eq!(inserted, 2);
    assert_eq!(
        store
            .edges_by_file_for_repo("repo_a", "docs/a.md")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .edges_by_file_for_repo("repo_a", "docs/b.md")
            .unwrap()
            .len(),
        1
    );
}
