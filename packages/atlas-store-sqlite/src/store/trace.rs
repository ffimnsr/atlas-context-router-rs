//! Bounded call-chain tracing over the graph.
//!
//! Unlike `traverse_from_qnames`, tracing is directional and edge-kind
//! filtered. Every hop joins `nodes`, so expression-level call targets that
//! never became graph nodes are dropped instead of polluting the chain.

use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node};
use rusqlite::params;

use super::Store;
use super::helpers::{row_to_edge_hydrated_at, row_to_node_hydrated_at};

/// Number of projected node columns in a trace row.
const NODE_COLUMNS: usize = 16;

/// Edge direction followed while tracing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceDirection {
    /// Follow incoming edges: who calls the symbol.
    Up,
    /// Follow outgoing edges: what the symbol calls.
    Down,
    /// Follow both directions.
    Both,
}

impl TraceDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Both => "both",
        }
    }
}

impl FromStr for TraceDirection {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "up" | "in" | "inbound" | "callers" => Ok(Self::Up),
            "down" | "out" | "outbound" | "callees" => Ok(Self::Down),
            "both" | "all" | "bidirectional" => Ok(Self::Both),
            other => Err(format!(
                "unknown trace direction: {other} (expected up, down, or both)"
            )),
        }
    }
}

/// Bounded trace configuration.
#[derive(Debug, Clone)]
pub struct TraceOptions<'a> {
    pub direction: TraceDirection,
    pub edge_kinds: &'a [EdgeKind],
    pub max_depth: u32,
    pub max_nodes: usize,
}

impl<'a> TraceOptions<'a> {
    pub fn new(direction: TraceDirection, edge_kinds: &'a [EdgeKind]) -> Self {
        Self {
            direction,
            edge_kinds,
            max_depth: 3,
            max_nodes: 200,
        }
    }
}

/// One discovered symbol with the hop that reached it.
#[derive(Debug, Clone)]
pub struct TraceNode {
    pub node: Node,
    pub depth: u32,
    /// `seed`, `outbound`, or `inbound` relative to the parent hop.
    pub direction: &'static str,
    pub via_edge: Option<Edge>,
}

/// Result of a bounded directional trace.
#[derive(Debug, Clone)]
pub struct TraceResult {
    pub root: Node,
    pub nodes: Vec<TraceNode>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
    pub max_depth_reached: u32,
}

/// Shortest path between two symbols.
#[derive(Debug, Clone)]
pub struct TracePath {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

/// Weakest-hop evidence for a chosen shortest path.
#[derive(Debug, Clone, PartialEq)]
pub struct PathConfidence {
    pub label: atlas_core::ProvenanceLabel,
    /// 1-based hop index of the weakest edge.
    pub weakest_hop_index: usize,
    /// Stable identifier for the weakest edge.
    pub weakest_edge_qn: String,
    /// Confidence of the weakest edge.
    pub score: f32,
}

/// Result of a shortest-path trace, including the no-path case.
#[derive(Debug, Clone)]
pub struct TracePathResult {
    pub from: Node,
    pub to: Node,
    pub path: Option<TracePath>,
    pub visited_nodes: usize,
    pub truncated: bool,
    /// Evidence for the chosen route; `None` when no path was found.
    pub path_confidence: Option<PathConfidence>,
    /// Equal-length shortest routes inspected before choosing one.
    pub routes_considered: usize,
    /// True when route enumeration hit the 256-route cap.
    pub routes_capped: bool,
    /// Actionable retry hint for the no-path case.
    pub retry_hint: Option<String>,
    /// Non-fatal warnings such as equally weak routes.
    pub warnings: Vec<String>,
}

impl Store {
    /// Directional trace from `root_qn`.
    ///
    /// Returns `Ok(None)` when the root symbol does not exist.
    pub fn trace_calls(
        &self,
        root_qn: &str,
        opts: &TraceOptions<'_>,
    ) -> Result<Option<TraceResult>> {
        let Some(root) = self.node_by_qname(root_qn)? else {
            return Ok(None);
        };

        let mut visited: HashSet<String> = HashSet::from([root.qualified_name.clone()]);
        let mut nodes = vec![TraceNode {
            node: root.clone(),
            depth: 0,
            direction: "seed",
            via_edge: None,
        }];
        let mut edges: Vec<Edge> = Vec::new();
        let mut edge_ids: HashSet<i64> = HashSet::new();
        let mut frontier = vec![(root.clone(), 0u32)];
        let mut truncated = false;
        let mut max_depth_reached = 0u32;

        'bfs: while !frontier.is_empty() {
            let mut next_frontier = Vec::new();
            for (node, depth) in std::mem::take(&mut frontier) {
                if depth >= opts.max_depth {
                    continue;
                }
                for (next_node, edge) in
                    self.trace_neighbors(&node.qualified_name, opts, depth + 1)?
                {
                    if edge_ids.insert(edge.id) {
                        edges.push(edge.clone());
                    }
                    if !visited.insert(next_node.qualified_name.clone()) {
                        continue;
                    }
                    if nodes.len() >= opts.max_nodes {
                        truncated = true;
                        break 'bfs;
                    }
                    let direction = if edge.source_qn == node.qualified_name {
                        "outbound"
                    } else {
                        "inbound"
                    };
                    max_depth_reached = max_depth_reached.max(depth + 1);
                    nodes.push(TraceNode {
                        node: next_node.clone(),
                        depth: depth + 1,
                        direction,
                        via_edge: Some(edge),
                    });
                    next_frontier.push((next_node, depth + 1));
                }
            }
            frontier = next_frontier;
        }

        Ok(Some(TraceResult {
            root,
            nodes,
            edges,
            truncated,
            max_depth_reached,
        }))
    }

    /// Shortest path from `from_qn` to `to_qn` under the given direction and
    /// edge-kind filter.
    ///
    /// Returns `Ok(None)` when either endpoint is missing.
    pub fn trace_call_path(
        &self,
        from_qn: &str,
        to_qn: &str,
        opts: &TraceOptions<'_>,
    ) -> Result<Option<TracePathResult>> {
        let Some(from) = self.node_by_qname(from_qn)? else {
            return Ok(None);
        };
        let Some(to) = self.node_by_qname(to_qn)? else {
            return Ok(None);
        };

        if from.qualified_name == to.qualified_name {
            return Ok(Some(TracePathResult {
                from: from.clone(),
                to,
                path: Some(TracePath {
                    nodes: vec![from],
                    edges: Vec::new(),
                }),
                visited_nodes: 1,
                truncated: false,
                path_confidence: None,
                routes_considered: 1,
                routes_capped: false,
                retry_hint: None,
                warnings: Vec::new(),
            }));
        }

        // BFS records the shortest distance to every reachable node and the
        // edges that advance one level, so equal-length routes can be
        // enumerated afterwards without re-querying the store.
        let mut distance: HashMap<String, u32> = HashMap::from([(from.qualified_name.clone(), 0)]);
        let mut nodes_by_qn: HashMap<String, Node> =
            HashMap::from([(from.qualified_name.clone(), from.clone())]);
        let mut level_edges: HashMap<String, Vec<(Node, Edge)>> = HashMap::new();
        let mut queue: VecDeque<(Node, u32)> = VecDeque::from([(from.clone(), 0)]);
        let mut truncated = false;
        let mut target_depth: Option<u32> = None;

        while let Some((node, depth)) = queue.pop_front() {
            if target_depth.is_some_and(|target_depth| depth >= target_depth) {
                break;
            }
            if depth >= opts.max_depth {
                continue;
            }
            for (next_node, edge) in self.trace_neighbors(&node.qualified_name, opts, depth + 1)? {
                if !nodes_by_qn.contains_key(&next_node.qualified_name) {
                    if nodes_by_qn.len() >= opts.max_nodes {
                        truncated = true;
                        continue;
                    }
                    nodes_by_qn.insert(next_node.qualified_name.clone(), next_node.clone());
                    distance.insert(next_node.qualified_name.clone(), depth + 1);
                    queue.push_back((next_node.clone(), depth + 1));
                }
                if distance.get(&next_node.qualified_name).copied() == Some(depth + 1) {
                    level_edges
                        .entry(node.qualified_name.clone())
                        .or_default()
                        .push((next_node.clone(), edge));
                }
                if next_node.qualified_name == to.qualified_name {
                    target_depth = Some(depth + 1);
                }
            }
        }

        let Some(target_depth) = target_depth else {
            let retry_hint = if opts.direction != TraceDirection::Both {
                Some(format!(
                    "no path in {} direction; retry with direction: both",
                    opts.direction.as_str()
                ))
            } else {
                None
            };
            return Ok(Some(TracePathResult {
                from,
                to,
                path: None,
                visited_nodes: nodes_by_qn.len(),
                truncated,
                path_confidence: None,
                routes_considered: 0,
                routes_capped: false,
                retry_hint,
                warnings: Vec::new(),
            }));
        };

        let mut routes: Vec<Vec<(Node, Edge)>> = Vec::new();
        let mut routes_capped = false;
        let mut current: Vec<(Node, Edge)> = Vec::new();
        enumerate_routes(
            &from.qualified_name,
            &to.qualified_name,
            target_depth,
            1,
            &level_edges,
            &mut current,
            &mut routes,
            &mut routes_capped,
        );
        let routes_considered = routes.len();

        let mut ranked: Vec<(RouteRank, Vec<(Node, Edge)>)> = routes
            .into_iter()
            .map(|route| (rank_route(&route), route))
            .collect();
        ranked.sort_by(|(left_rank, left_route), (right_rank, right_route)| {
            left_rank
                .cmp(right_rank)
                .then_with(|| route_key(left_route).cmp(&route_key(right_route)))
        });

        let mut warnings = Vec::new();
        if ranked.len() >= 2 {
            let left = &ranked[0].0;
            let right = &ranked[1].0;
            let near_tie = left.weakest_rank == right.weakest_rank
                && left.hub_penalty == right.hub_penalty
                && left.weakest_confidence > 0.0
                && (left.weakest_confidence - right.weakest_confidence) / left.weakest_confidence
                    <= 0.10;
            if near_tie {
                warnings.push(format!(
                    "near-tie: two shortest routes score {:.2} and {:.2}; chose the deterministic tie-break",
                    left.weakest_confidence, right.weakest_confidence
                ));
            }
        }

        let Some((best_rank, best_route)) = ranked.into_iter().next() else {
            return Ok(Some(TracePathResult {
                from,
                to,
                path: None,
                visited_nodes: nodes_by_qn.len(),
                truncated,
                path_confidence: None,
                routes_considered,
                routes_capped,
                retry_hint: Some("shortest path exists but no route was enumerable; retry with a higher max_nodes".to_owned()),
                warnings,
            }));
        };

        let mut path_nodes = vec![from.clone()];
        let mut path_edges = Vec::with_capacity(best_route.len());
        for (node, edge) in &best_route {
            path_edges.push(edge.clone());
            path_nodes.push(node.clone());
        }
        debug_assert_eq!(path_nodes.len(), best_route.len() + 1);

        Ok(Some(TracePathResult {
            from,
            to,
            path: Some(TracePath {
                nodes: path_nodes,
                edges: path_edges,
            }),
            visited_nodes: nodes_by_qn.len(),
            truncated,
            path_confidence: Some(PathConfidence {
                label: atlas_core::provenance_label(
                    best_rank.weakest_confidence,
                    best_rank.weakest_tier.as_deref(),
                ),
                weakest_hop_index: best_rank.weakest_hop_index,
                weakest_edge_qn: best_rank.weakest_edge_qn.clone(),
                score: best_rank.weakest_confidence,
            }),
            routes_considered,
            routes_capped,
            retry_hint: None,
            warnings,
        }))
    }

    fn trace_neighbors(
        &self,
        qn: &str,
        opts: &TraceOptions<'_>,
        next_depth: u32,
    ) -> Result<Vec<(Node, Edge)>> {
        if opts.edge_kinds.is_empty() || next_depth > opts.max_depth {
            return Ok(Vec::new());
        }
        let limit = opts.max_nodes.max(1);
        let mut out = Vec::new();
        if matches!(opts.direction, TraceDirection::Down | TraceDirection::Both) {
            out.extend(self.trace_edges(qn, true, opts.edge_kinds, limit)?);
        }
        if matches!(opts.direction, TraceDirection::Up | TraceDirection::Both) {
            out.extend(self.trace_edges(qn, false, opts.edge_kinds, limit)?);
        }
        Ok(out)
    }

    fn trace_edges(
        &self,
        qn: &str,
        outbound: bool,
        edge_kinds: &[EdgeKind],
        limit: usize,
    ) -> Result<Vec<(Node, Edge)>> {
        if edge_kinds.is_empty() {
            return Ok(Vec::new());
        }
        let kind_list = edge_kinds
            .iter()
            .map(|kind| format!("'{}'", kind.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let (join, filter) = if outbound {
            (
                "n.qualified_name = e.target_qualified",
                "e.source_qualified = ?1",
            )
        } else {
            (
                "n.qualified_name = e.source_qualified",
                "e.target_qualified = ?1",
            )
        };
        let sql = format!(
            "SELECT n.id, n.kind, n.name, n.qualified_name, n.file_path, n.line_start, n.line_end,
                    n.language, n.parent_name, n.params, n.return_type, n.modifiers, n.is_test,
                    n.file_hash, n.extra_json, n.source_repo_id,
                    e.id, e.kind, e.source_qualified, e.target_qualified, e.file_path, e.line,
                    e.confidence, e.confidence_tier, e.extra_json, e.source_repo_id
             FROM edges e
             JOIN nodes n ON {join}
             WHERE {filter}
               AND e.kind IN ({kind_list})
               AND n.qualified_name <> ?1
             ORDER BY e.id
             LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        self.with_repo_provenance_map(|repo_map| {
            let rows = stmt.query_map(params![qn, limit as i64], |row| {
                Ok((
                    row_to_node_hydrated_at(row, 0, repo_map)?,
                    row_to_edge_hydrated_at(row, NODE_COLUMNS, repo_map)?,
                ))
            })?;
            Ok(rows.filter_map(|row| row.ok()).collect())
        })
    }
}

const MAX_ROUTES: usize = 256;

#[derive(Debug, Clone)]
struct RouteRank {
    hub_penalty: usize,
    weakest_rank: u8,
    weakest_confidence_ordered: u32,
    weakest_confidence: f32,
    weakest_tier: Option<String>,
    weakest_hop_index: usize,
    weakest_edge_qn: String,
}

impl Ord for RouteRank {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Lower hub penalty first, then the strongest weakest-hop provenance,
        // then the highest weakest confidence. Ascending sort order means the
        // best route ends up at index 0.
        self.hub_penalty
            .cmp(&other.hub_penalty)
            .then_with(|| other.weakest_rank.cmp(&self.weakest_rank))
            .then_with(|| {
                other
                    .weakest_confidence_ordered
                    .cmp(&self.weakest_confidence_ordered)
            })
    }
}

impl PartialOrd for RouteRank {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for RouteRank {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for RouteRank {}

fn rank_route(route: &[(Node, Edge)]) -> RouteRank {
    let hub_penalty = route
        .iter()
        .take(route.len().saturating_sub(1))
        .filter(|(node, _)| node.kind == atlas_core::NodeKind::Import)
        .count();
    let mut weakest: Option<(usize, u8, f32, Option<String>, String)> = None;
    for (index, (_, edge)) in route.iter().enumerate() {
        let label = atlas_core::provenance_label(edge.confidence, edge.confidence_tier.as_deref());
        let rank = match label {
            atlas_core::ProvenanceLabel::Extracted => 2,
            atlas_core::ProvenanceLabel::Inferred => 1,
            atlas_core::ProvenanceLabel::Ambiguous => 0,
        };
        let edge_qn = edge_identifier(edge);
        let candidate = (
            index + 1,
            rank,
            edge.confidence,
            edge.confidence_tier.clone(),
            edge_qn,
        );
        let replace = match &weakest {
            None => true,
            Some((_, current_rank, current_confidence, _, _)) => {
                rank < *current_rank
                    || (rank == *current_rank && edge.confidence < *current_confidence)
            }
        };
        if replace {
            weakest = Some(candidate);
        }
    }
    let (weakest_hop_index, weakest_rank, weakest_confidence, weakest_tier, weakest_edge_qn) =
        weakest.unwrap_or((0, 0, 0.0, None, String::new()));
    RouteRank {
        hub_penalty,
        weakest_rank,
        weakest_confidence_ordered: weakest_confidence.to_bits(),
        weakest_confidence,
        weakest_tier,
        weakest_hop_index,
        weakest_edge_qn,
    }
}

fn edge_identifier(edge: &Edge) -> String {
    format!(
        "{}#{}->{}",
        edge.kind.as_str(),
        edge.source_qn,
        edge.target_qn
    )
}

fn route_key(route: &[(Node, Edge)]) -> String {
    route
        .iter()
        .map(|(_, edge)| edge_identifier(edge))
        .collect::<Vec<_>>()
        .join("|")
}

#[allow(clippy::too_many_arguments)]
fn enumerate_routes(
    current_qn: &str,
    target_qn: &str,
    target_depth: u32,
    depth: u32,
    level_edges: &HashMap<String, Vec<(Node, Edge)>>,
    current: &mut Vec<(Node, Edge)>,
    routes: &mut Vec<Vec<(Node, Edge)>>,
    capped: &mut bool,
) {
    if *capped {
        return;
    }
    if current_qn == target_qn && depth > 1 {
        routes.push(current.clone());
        if routes.len() >= MAX_ROUTES {
            *capped = true;
        }
        return;
    }
    if depth > target_depth {
        return;
    }
    let Some(edges) = level_edges.get(current_qn) else {
        return;
    };
    for (node, edge) in edges {
        if depth == target_depth && node.qualified_name != target_qn {
            continue;
        }
        current.push((node.clone(), edge.clone()));
        enumerate_routes(
            &node.qualified_name,
            target_qn,
            target_depth,
            depth + 1,
            level_edges,
            current,
            routes,
            capped,
        );
        current.pop();
        if *capped {
            return;
        }
    }
}
