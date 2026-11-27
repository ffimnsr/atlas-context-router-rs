//! Self-contained interactive graph export for `atlas docs export --format html`.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::DocsView;
use crate::report::CommunityInput;

const DEFAULT_MAX_NODES: usize = 5_000;
const MAX_LABEL_CHARS: usize = 120;

/// Render one self-contained `graph.html` with inline CSS/JS and no network
/// dependencies. Above `max_nodes` the graph collapses to one aggregated node
/// per community (or module when no communities are persisted).
pub fn render_html(
    view: &DocsView<'_>,
    communities: &[CommunityInput],
    max_nodes: usize,
    max_edges: usize,
) -> String {
    let max_nodes = max_nodes.max(1);
    let max_edges = max_edges.max(1);
    let membership = community_membership(communities);
    let color_by_name: BTreeMap<String, usize> = communities
        .iter()
        .enumerate()
        .map(|(index, community)| (community.name.clone(), index))
        .collect();

    let mut edges: Vec<(String, String, String)> = Vec::new();
    for edge in &view.data().edges {
        if crate::model::DocsData::is_synthetic_path(&edge.file_path) {
            continue;
        }
        edges.push((
            edge.source_qn.clone(),
            edge.target_qn.clone(),
            edge.kind.as_str().to_owned(),
        ));
    }
    edges.sort();

    let real_nodes: Vec<&atlas_core::Node> = view.symbol_nodes().collect();
    let aggregate = real_nodes.len() > max_nodes;
    let mut node_json = String::new();
    let mut link_json = String::new();
    let mut omitted_edges = 0usize;
    let omitted_nodes: usize;

    if aggregate {
        let mut groups: BTreeMap<String, Vec<&atlas_core::Node>> = BTreeMap::new();
        for node in &real_nodes {
            let group = membership
                .get(&node.qualified_name)
                .cloned()
                .unwrap_or_else(|| module_for_file(&node.file_path));
            groups.entry(group).or_default().push(node);
        }
        let mut group_names: Vec<String> = groups.keys().cloned().collect();
        group_names.sort();
        omitted_nodes = real_nodes.len();
        let kept = group_names.len().min(max_nodes);
        group_names.truncate(kept);
        let kept: BTreeSet<&str> = group_names.iter().map(String::as_str).collect();
        for (index, name) in group_names.iter().enumerate() {
            let count = groups.get(name).map(Vec::len).unwrap_or(0);
            let color = color_by_name.get(name).copied().unwrap_or(index) % 10;
            node_json.push_str(&format!(
                "{{\"id\":\"g{index}\",\"label\":\"{}\",\"group\":{color},\"count\":{count}}},\n",
                escape(name)
            ));
        }
        let mut aggregated: BTreeMap<(String, String), usize> = BTreeMap::new();
        for (source, target, _) in &edges {
            let left = membership
                .get(source)
                .cloned()
                .unwrap_or_else(|| source.clone());
            let right = membership
                .get(target)
                .cloned()
                .unwrap_or_else(|| target.clone());
            if left != right && kept.contains(left.as_str()) && kept.contains(right.as_str()) {
                *aggregated.entry((left, right)).or_default() += 1;
            }
        }
        for ((left, right), count) in aggregated.into_iter().take(max_edges) {
            link_json.push_str(&format!(
                "{{\"source\":\"{}\",\"target\":\"{}\",\"count\":{count}}},\n",
                escape(&left),
                escape(&right)
            ));
        }
    } else {
        let mut kept: BTreeSet<&str> = BTreeSet::new();
        for node in real_nodes.iter().take(max_nodes) {
            let qname = node.qualified_name.as_str();
            kept.insert(qname);
            let group = membership
                .get(qname)
                .and_then(|name| color_by_name.get(name))
                .copied()
                .unwrap_or(0)
                % 10;
            node_json.push_str(&format!(
                "{{\"id\":\"{}\",\"label\":\"{}\",\"group\":{group},\"count\":1}},\n",
                escape(qname),
                escape(shorten(&node.name))
            ));
        }
        omitted_nodes = real_nodes.len().saturating_sub(kept.len());
        let mut kept_edges = 0usize;
        for (source, target, kind) in &edges {
            if !kept.contains(source.as_str()) || !kept.contains(target.as_str()) {
                continue;
            }
            if kept_edges >= max_edges {
                omitted_edges += 1;
                continue;
            }
            kept_edges += 1;
            link_json.push_str(&format!(
                "{{\"source\":\"{}\",\"target\":\"{}\",\"kind\":\"{}\"}},\n",
                escape(source),
                escape(target),
                escape(kind)
            ));
        }
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Atlas graph</title>
<style>
body {{ margin:0; font:13px/1.4 system-ui,sans-serif; background:#111; color:#eee; }}
header {{ padding:12px 16px; border-bottom:1px solid #333; }}
#legend span {{ display:inline-block; margin-right:12px; }}
#graph {{ width:100vw; height:calc(100vh - 90px); }}
circle {{ cursor:pointer; }}
text {{ pointer-events:none; fill:#eee; font-size:11px; }}
line {{ stroke:#555; stroke-width:1; }}
</style>
</head>
<body>
<header>
<div>Repository: <code>{repo}</code> — nodes: {node_count}, edges: {edge_count}{omitted}</div>
<div id="legend">Colors follow persisted communities; click a node to isolate its neighborhood.</div>
</header>
<svg id="graph"></svg>
<script>
const nodes=[{nodes}];
const links=[{links}];
const svg=document.getElementById('graph');
const ns='http://www.w3.org/2000/svg';
const width=svg.clientWidth||1200, height=svg.clientHeight||800;
const colors=['#4e79a7','#f28e2b','#e15759','#76b7b2','#59a14f','#edc948','#b07aa1','#ff9da7','#9c755f','#bab0ab'];
const byId=new Map(nodes.map((n,i)=>{{n.x=width/2+Math.cos(i*2.399)*Math.min(width,height)*0.35;n.y=height/2+Math.sin(i*2.399)*Math.min(width,height)*0.35;return [n.id,n];}}));
for(const l of links){{const a=byId.get(l.source),b=byId.get(l.target);if(!a||!b)continue;const el=document.createElementNS(ns,'line');el.setAttribute('x1',a.x);el.setAttribute('y1',a.y);el.setAttribute('x2',b.x);el.setAttribute('y2',b.y);svg.appendChild(el);l.el=el;}}
for(const n of nodes){{const c=document.createElementNS(ns,'circle');c.setAttribute('cx',n.x);c.setAttribute('cy',n.y);c.setAttribute('r',Math.min(18,6+Math.log2(n.count+1)*3));c.setAttribute('fill',colors[n.group%colors.length]);c.addEventListener('click',()=>{{const near=new Set([n.id]);for(const l of links){{if(l.source===n.id)near.add(l.target);if(l.target===n.id)near.add(l.source);}}for(const m of nodes){{m.el.style.opacity=near.has(m.id)?'1':'0.15';}}for(const l of links){{l.el.style.opacity=(l.source===n.id||l.target===n.id)?'0.9':'0.08';}}}});svg.appendChild(c);n.el=c;const t=document.createElementNS(ns,'text');t.setAttribute('x',n.x+10);t.setAttribute('y',n.y+4);t.textContent=n.label;svg.appendChild(t);}}
</script>
</body>
</html>
"#,
        repo = escape(&view.data().repo_root),
        node_count = real_nodes.len(),
        edge_count = edges.len(),
        omitted = if omitted_nodes + omitted_edges == 0 {
            String::new()
        } else {
            format!(" (omitted {omitted_nodes} node(s), {omitted_edges} edge(s))")
        },
        nodes = node_json,
        links = link_json
    )
}

fn community_membership(communities: &[CommunityInput]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for community in communities {
        for member in &community.members {
            map.insert(member.clone(), community.name.clone());
        }
    }
    map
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

fn shorten(label: &str) -> &str {
    if label.chars().count() <= MAX_LABEL_CHARS {
        label
    } else {
        label.get(..MAX_LABEL_CHARS).unwrap_or(label)
    }
}

fn escape(input: &str) -> String {
    let input = atlas_core::sanitize_model_text(input, 4_000);
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out
}

/// Default cap exported for CLI documentation and tests.
pub const fn default_max_nodes() -> usize {
    DEFAULT_MAX_NODES
}
