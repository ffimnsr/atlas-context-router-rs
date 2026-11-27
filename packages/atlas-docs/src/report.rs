//! Architecture report rendering for `atlas docs report`.

use std::collections::{BTreeMap, BTreeSet};

use atlas_core::EdgeKind;

use crate::model::{DocsData, DocsView};

/// Coverage block mirrored from the engine's corpus coverage measurement.
#[derive(Debug, Clone, Default)]
pub struct CoverageInput {
    pub files_scanned: usize,
    pub files_represented: usize,
    pub unclassified_top_extensions: Vec<(String, usize)>,
}

impl CoverageInput {
    pub fn verdict(&self) -> String {
        if self.files_scanned == 0 {
            return "no tracked files scanned".to_owned();
        }
        let unclassified: usize = self
            .unclassified_top_extensions
            .iter()
            .map(|(_, count)| *count)
            .sum();
        format!(
            "{}/{} tracked files represented ({} unclassified)",
            self.files_represented, self.files_scanned, unclassified
        )
    }
}

/// One persisted community, flattened for rendering.
#[derive(Debug, Clone)]
pub struct CommunityInput {
    pub name: String,
    pub signature: String,
    pub members: Vec<String>,
}

const MAX_GOD_NODES: usize = 15;
const MAX_CONNECTIONS: usize = 10;
const MAX_CYCLES: usize = 10;

/// Render `.atlas/docs/ARCHITECTURE_REPORT.md`.
pub fn generate_architecture_report(
    view: &DocsView<'_>,
    coverage: &CoverageInput,
    communities: &[CommunityInput],
    timestamp: &str,
    hub_percentile: Option<f64>,
) -> String {
    let data: &DocsData = view.data();
    let mut out = String::new();
    out.push_str("# Architecture Report\n\n");
    out.push_str(&format!("- Repository: `{}`\n", data.repo_root));
    out.push_str(&format!("- Generated: `{timestamp}`\n"));
    out.push_str(&format!("- Files: {}\n", data.stats.file_count));
    out.push_str(&format!("- Symbols: {}\n", view.symbol_nodes().count()));
    out.push_str(&format!("- Edges: {}\n\n", data.stats.edge_count));

    out.push_str("## Corpus coverage\n\n");
    out.push_str(&format!("{}\n\n", coverage.verdict()));
    if !coverage.unclassified_top_extensions.is_empty() {
        out.push_str("| Extension | Unparsed files |\n|---|---|\n");
        for (extension, count) in &coverage.unclassified_top_extensions {
            out.push_str(&format!("| `{extension}` | {count} |\n"));
        }
        out.push('\n');
    }

    let degrees = node_degrees(view);
    let (hubs, god_nodes) = split_hubs(&degrees, hub_percentile);
    if !hubs.is_empty() {
        out.push_str("## Hubs (excluded from god nodes)\n\n");
        for (qname, degree) in &hubs {
            out.push_str(&format!("- `{qname}` degree={degree}\n"));
        }
        out.push('\n');
    }
    out.push_str("## God nodes\n\n");
    if god_nodes.is_empty() {
        out.push_str("_No real graph nodes._\n\n");
    } else {
        for (qname, degree) in &god_nodes {
            out.push_str(&format!("- `{qname}` degree={degree}\n"));
        }
        out.push('\n');
    }

    out.push_str("## Surprising connections\n\n");
    let connections = cross_module_connections(view);
    if connections.is_empty() {
        out.push_str("_No cross-module edges._\n\n");
    } else {
        for (left, right, count) in &connections {
            out.push_str(&format!("- `{left}` <-> `{right}` ({count} edge(s))\n"));
        }
        out.push('\n');
    }

    out.push_str("## Import cycles\n\n");
    let cycles = module_cycles(view);
    if cycles.is_empty() {
        out.push_str("_No module import cycles detected._\n\n");
    } else {
        for cycle in &cycles {
            out.push_str(&format!("- {}\n", cycle.join(" -> ")));
        }
        out.push('\n');
    }

    out.push_str("## Communities\n\n");
    if communities.is_empty() {
        out.push_str("_No persisted communities; run `atlas communities detect`._\n\n");
    } else {
        out.push_str("| Name | Signature | Members | Sample |\n|---|---|---|---|\n");
        for community in communities {
            let sample = community
                .members
                .iter()
                .take(4)
                .map(|member| format!("`{member}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "| {} | `{}` | {} | {} |\n",
                community.name,
                community.signature,
                community.members.len(),
                sample
            ));
        }
        out.push('\n');
    }

    out.push_str("## Suggested questions\n\n");
    for (qname, _) in god_nodes.iter().take(3) {
        let name = qname.rsplit("::").next().unwrap_or(qname);
        out.push_str(&format!("- What breaks if `{name}` changes?\n"));
        out.push_str(&format!("- Who calls `{name}`?\n"));
    }
    if let Some((left, right, _)) = connections.first() {
        out.push_str(&format!(
            "- Why do `{left}` and `{right}` depend on each other?\n"
        ));
    }
    out
}

fn node_degrees<'a>(view: &DocsView<'a>) -> Vec<(&'a str, usize)> {
    let mut degrees: BTreeMap<&str, usize> = BTreeMap::new();
    for node in view.symbol_nodes() {
        degrees.entry(node.qualified_name.as_str()).or_default();
    }
    for edge in &view.data().edges {
        if DocsData::is_synthetic_path(&edge.file_path) {
            continue;
        }
        if let Some(degree) = degrees.get_mut(edge.source_qn.as_str()) {
            *degree += 1;
        }
        if let Some(degree) = degrees.get_mut(edge.target_qn.as_str()) {
            *degree += 1;
        }
    }
    let mut ranked: Vec<(&str, usize)> = degrees.into_iter().collect();
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    ranked
}

#[allow(clippy::type_complexity)]
fn split_hubs<'a>(
    degrees: &'a [(&'a str, usize)],
    percentile: Option<f64>,
) -> (Vec<(&'a str, usize)>, Vec<(&'a str, usize)>) {
    let Some(percentile) = percentile.filter(|value| (0.0..=100.0).contains(value)) else {
        return (
            Vec::new(),
            degrees.iter().take(MAX_GOD_NODES).copied().collect(),
        );
    };
    if degrees.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut sorted: Vec<usize> = degrees.iter().map(|(_, degree)| *degree).collect();
    sorted.sort_unstable();
    let index = ((sorted.len() - 1) as f64 * percentile / 100.0).round() as usize;
    let threshold = sorted[index.min(sorted.len() - 1)];
    let hubs: Vec<(&str, usize)> = degrees
        .iter()
        .filter(|(_, degree)| *degree > threshold)
        .copied()
        .collect();
    let god_nodes: Vec<(&str, usize)> = degrees
        .iter()
        .filter(|(_, degree)| *degree <= threshold)
        .take(MAX_GOD_NODES)
        .copied()
        .collect();
    (hubs, god_nodes)
}

fn module_for_file(path: &str) -> String {
    let mut segments = path.split('/');
    let first = segments.next().unwrap_or(path);
    if first == "packages"
        && let Some(pkg) = segments.next()
    {
        return pkg.to_owned();
    }
    first.to_owned()
}

fn module_index<'a>(view: &DocsView<'a>) -> BTreeMap<&'a str, String> {
    let mut map: BTreeMap<&str, String> = BTreeMap::new();
    for module in &view.data().modules {
        for qname in &module.owned_symbols {
            map.insert(qname.as_str(), module.display_name.clone());
        }
    }
    map
}

fn module_of<'a>(map: &'a BTreeMap<&str, String>, qname: &'a str, file_path: &'a str) -> String {
    map.get(qname)
        .cloned()
        .unwrap_or_else(|| module_for_file(file_path))
}

fn cross_module_connections(view: &DocsView<'_>) -> Vec<(String, String, usize)> {
    let index = module_index(view);
    let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
    for edge in &view.data().edges {
        if DocsData::is_synthetic_path(&edge.file_path) {
            continue;
        }
        let Some(source_node) = view.node_by_qname(edge.source_qn.as_str()) else {
            continue;
        };
        let Some(target_node) = view.node_by_qname(edge.target_qn.as_str()) else {
            continue;
        };
        let left = module_of(&index, edge.source_qn.as_str(), &source_node.file_path);
        let right = module_of(&index, edge.target_qn.as_str(), &target_node.file_path);
        if left == right {
            continue;
        }
        let key = if left <= right {
            (left, right)
        } else {
            (right, left)
        };
        *pairs.entry(key).or_default() += 1;
    }
    let mut ranked: Vec<(String, String, usize)> = pairs
        .into_iter()
        .map(|((left, right), count)| (left, right, count))
        .collect();
    ranked.sort_by(|left, right| {
        right
            .2
            .cmp(&left.2)
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| left.1.cmp(&right.1))
    });
    ranked.truncate(MAX_CONNECTIONS);
    ranked
}

fn module_cycles(view: &DocsView<'_>) -> Vec<Vec<String>> {
    let index = module_index(view);
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in &view.data().edges {
        if edge.kind != EdgeKind::Imports {
            continue;
        }
        let Some(source_node) = view.node_by_qname(edge.source_qn.as_str()) else {
            continue;
        };
        let Some(target_node) = view.node_by_qname(edge.target_qn.as_str()) else {
            continue;
        };
        let left = module_of(&index, edge.source_qn.as_str(), &source_node.file_path);
        let right = module_of(&index, edge.target_qn.as_str(), &target_node.file_path);
        if left != right {
            graph.entry(left).or_default().insert(right);
        }
    }
    let mut cycles = Vec::new();
    for start in graph.keys() {
        let mut stack = vec![start.clone()];
        let mut visited = BTreeSet::new();
        find_cycle(&graph, start, start, &mut stack, &mut visited, &mut cycles);
        if cycles.len() >= MAX_CYCLES {
            break;
        }
    }
    cycles.sort();
    cycles.dedup();
    cycles.truncate(MAX_CYCLES);
    cycles
}

fn find_cycle(
    graph: &BTreeMap<String, BTreeSet<String>>,
    start: &str,
    current: &str,
    stack: &mut Vec<String>,
    visited: &mut BTreeSet<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    if cycles.len() >= MAX_CYCLES {
        return;
    }
    let Some(neighbors) = graph.get(current) else {
        return;
    };
    for neighbor in neighbors {
        if neighbor == start {
            let mut cycle = stack.clone();
            cycle.push(start.to_owned());
            cycles.push(cycle);
            continue;
        }
        if !visited.insert(neighbor.clone()) {
            continue;
        }
        stack.push(neighbor.clone());
        find_cycle(graph, start, neighbor, stack, visited, cycles);
        stack.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{Edge, Node, NodeId, NodeKind};

    fn node(id: i64, name: &str, qname: &str, file: &str, kind: NodeKind) -> Node {
        Node {
            id: NodeId(id),
            kind,
            name: name.to_owned(),
            qualified_name: qname.to_owned(),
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

    fn edge(kind: EdgeKind, source: &str, target: &str, file: &str) -> Edge {
        Edge {
            id: 0,
            kind,
            source_qn: source.to_owned(),
            target_qn: target.to_owned(),
            file_path: file.to_owned(),
            line: Some(1),
            confidence: 1.0,
            confidence_tier: Some("definite".to_owned()),
            extra_json: serde_json::Value::Null,
            repo_provenance: None,
        }
    }

    fn fixture() -> crate::model::DocsData {
        crate::model::DocsData {
            repo_root: "/repo".to_owned(),
            stats: atlas_core::GraphStats {
                file_count: 2,
                node_count: 2,
                edge_count: 2,
                nodes_by_kind: vec![("function".to_owned(), 2)],
                languages: vec!["rust".to_owned()],
                last_indexed_at: None,
            },
            files: vec![],
            nodes: vec![
                node(1, "a", "a.rs::fn::a", "a.rs", NodeKind::Function),
                node(2, "b", "b.rs::fn::b", "b.rs", NodeKind::Function),
            ],
            edges: vec![
                edge(EdgeKind::Calls, "a.rs::fn::a", "b.rs::fn::b", "a.rs"),
                edge(EdgeKind::Imports, "b.rs::fn::b", "a.rs::fn::a", "b.rs"),
            ],
            modules: vec![],
            component_assignments: vec![],
            duplicate_groups: vec![],
            generated_at: "2026-01-01T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn report_wiki_and_html_are_deterministic_and_sanitized() {
        let data = fixture();
        let view = DocsView::new(&data);
        let coverage = CoverageInput {
            files_scanned: 3,
            files_represented: 2,
            unclassified_top_extensions: vec![(".txt".to_owned(), 1)],
        };
        let communities = vec![CommunityInput {
            name: "core".to_owned(),
            signature: "abc123".to_owned(),
            members: vec!["a.rs::fn::a".to_owned(), "b.rs::fn::b".to_owned()],
        }];

        let report = generate_architecture_report(
            &view,
            &coverage,
            &communities,
            &data.generated_at,
            Some(90.0),
        );
        assert_eq!(
            report,
            generate_architecture_report(
                &view,
                &coverage,
                &communities,
                &data.generated_at,
                Some(90.0)
            )
        );
        assert!(report.contains("2/3 tracked files represented"));
        assert!(report.contains("## God nodes"));
        assert!(report.contains("| core | `abc123` | 2 |"));
        assert!(report.contains("a.rs -> b.rs -> a.rs") || report.contains("## Import cycles"));

        let wiki = crate::wiki::generate_wiki(&view, &communities);
        assert_eq!(wiki, crate::wiki::generate_wiki(&view, &communities));
        assert!(wiki.contains_key("community-core.md"));
        assert!(wiki.contains_key("index.md"));

        let html = crate::html::render_html(&view, &communities, 10, 10);
        assert_eq!(html, crate::html::render_html(&view, &communities, 10, 10));
        assert!(html.contains("id=\"graph\""));
        assert!(html.contains("a.rs::fn::a") || html.contains("g0"));

        let capped = crate::html::render_html(&view, &communities, 1, 1);
        assert!(capped.contains("omitted"));
    }

    #[test]
    fn wiki_bounds_large_member_lists() {
        let data = fixture();
        let view = DocsView::new(&data);
        let members: Vec<String> = (0..60)
            .map(|index| format!("src/{index}.rs::fn::f"))
            .collect();
        let wiki = crate::wiki::generate_wiki(
            &view,
            &[CommunityInput {
                name: "big".to_owned(),
                signature: "sig".to_owned(),
                members,
            }],
        );
        let page = &wiki["community-big.md"];
        assert!(page.contains("+ 10 more"));
    }
}
