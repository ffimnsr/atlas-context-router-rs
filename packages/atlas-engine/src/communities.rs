//! Deterministic Louvain community detection over the code graph.
//!
//! Communities are a derived analytics surface: detection reads graph nodes and
//! edges, never source files, and persists memberships only when `persist` is
//! true. The implementation is a standard weighted Louvain local-moving loop
//! with deterministic node order and tie-breaking so repeated runs produce the
//! same partition.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Context;
use atlas_core::kinds::EdgeKind;
use atlas_core::model::{Edge, Node};
use atlas_store_sqlite::Store;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const COMMUNITY_ALGORITHM: &str = "louvain";

#[derive(Debug, Clone, Serialize)]
pub struct CommunityDetectionOptions {
    pub min_members: usize,
    pub resolution: f64,
    pub max_levels: usize,
    pub persist: bool,
    /// Hold out nodes above this degree percentile during partitioning.
    pub exclude_hubs_percentile: Option<f64>,
    /// Re-partition communities larger than this fraction of all nodes.
    pub split_max_fraction: f64,
    /// Re-split communities below this internal/incident cohesion.
    pub cohesion_split_threshold: f64,
    /// Modularity weight for low-confidence (ambiguous) edges.
    pub ambiguous_weight: f64,
}

impl Default for CommunityDetectionOptions {
    fn default() -> Self {
        Self {
            min_members: 2,
            resolution: 1.0,
            max_levels: 10,
            persist: true,
            exclude_hubs_percentile: None,
            split_max_fraction: 0.25,
            cohesion_split_threshold: 0.05,
            ambiguous_weight: 0.5,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectedCommunity {
    pub name: String,
    pub member_count: usize,
    pub dominant_module: Option<String>,
    pub member_signature: String,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommunityDetectionReport {
    pub algorithm: String,
    pub modularity: f64,
    pub node_count: usize,
    pub edge_count: usize,
    pub community_count: usize,
    pub min_members: usize,
    pub persisted: bool,
    /// True when this detection reused a topology-hash partition cache entry.
    pub partition_cache_hit: bool,
    pub communities: Vec<DetectedCommunity>,
    pub warnings: Vec<String>,
}

/// Detect communities over call/reference/import edges and optionally persist
/// them as `louvain` communities.
pub fn detect_communities(
    store: &Store,
    options: &CommunityDetectionOptions,
) -> anyhow::Result<CommunityDetectionReport> {
    let nodes = store.list_all_nodes().context("cannot list graph nodes")?;
    let edges = store.list_all_edges().context("cannot list graph edges")?;
    let mut warnings = Vec::new();
    let (qnames, adjacency) = build_graph(&nodes, &edges, options.ambiguous_weight);
    let node_count = qnames.len();
    if node_count == 0 {
        return Ok(CommunityDetectionReport {
            algorithm: COMMUNITY_ALGORITHM.to_owned(),
            modularity: 0.0,
            node_count: 0,
            edge_count: 0,
            community_count: 0,
            min_members: options.min_members,
            persisted: false,
            partition_cache_hit: false,
            communities: Vec::new(),
            warnings,
        });
    }

    let cache_key = partition_cache_key(&qnames, &adjacency, options);
    let cached = store
        .load_community_partition(&cache_key)
        .ok()
        .flatten()
        .filter(|membership| membership.len() == node_count);
    let partition_cache_hit = cached.is_some();
    let membership = match cached {
        Some(membership) => membership,
        None => {
            let membership = partition_graph(&adjacency, options);
            if options.persist {
                // Cache writes are best-effort: a cache failure must never
                // change the detected partition or fail the command.
                let _ = store.store_community_partition(&cache_key, &membership);
            }
            membership
        }
    };
    let modularity = modularity(&adjacency, &membership, options.resolution);
    let edge_count = adjacency
        .iter()
        .map(|neighbours| neighbours.len())
        .sum::<usize>()
        / 2;

    let mut grouped: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (index, community) in membership.iter().enumerate() {
        grouped
            .entry(*community)
            .or_default()
            .push(qnames[index].clone());
    }
    let node_by_qname = qnames
        .iter()
        .enumerate()
        .map(|(index, qname)| (qname.as_str(), index))
        .collect::<HashMap<_, _>>();
    let nodes_by_qname = nodes
        .iter()
        .filter(|node| node_by_qname.contains_key(node.qualified_name.as_str()))
        .map(|node| (node.qualified_name.as_str(), node))
        .collect::<HashMap<_, _>>();

    let mut communities = grouped
        .into_values()
        .filter(|members| members.len() >= options.min_members)
        .map(|members| {
            let dominant_module = dominant_module(&members, &nodes_by_qname);
            DetectedCommunity {
                name: dominant_module
                    .clone()
                    .unwrap_or_else(|| "community".to_owned()),
                member_count: members.len(),
                dominant_module,
                member_signature: membership_signature(&members),
                members,
            }
        })
        .collect::<Vec<_>>();
    communities.sort_by(|left, right| {
        right
            .member_count
            .cmp(&left.member_count)
            .then_with(|| left.members.cmp(&right.members))
    });
    let previous = load_previous_communities(store)?;
    remap_previous_names(&mut communities, &previous);
    uniquify_names(&mut communities);

    let mut persisted = false;
    if options.persist {
        persist_communities(store, &communities)?;
        persisted = true;
    } else if options.min_members > 1 {
        warnings.push(format!(
            "communities with fewer than {} members were omitted",
            options.min_members
        ));
    }

    Ok(CommunityDetectionReport {
        algorithm: COMMUNITY_ALGORITHM.to_owned(),
        modularity,
        node_count,
        edge_count,
        community_count: communities.len(),
        min_members: options.min_members,
        persisted,
        partition_cache_hit,
        communities,
        warnings,
    })
}

fn partition_cache_key(
    qnames: &[String],
    adjacency: &[BTreeMap<usize, f64>],
    options: &CommunityDetectionOptions,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"atlas-community-partition-v1");
    for qname in qnames {
        hasher.update(qname.as_bytes());
        hasher.update([0]);
    }
    for neighbours in adjacency {
        for (index, weight) in neighbours {
            hasher.update(index.to_le_bytes());
            hasher.update(weight.to_bits().to_le_bytes());
        }
        hasher.update([1]);
    }
    hasher.update(options.resolution.to_bits().to_le_bytes());
    hasher.update((options.max_levels as u64).to_le_bytes());
    match options.exclude_hubs_percentile {
        Some(percentile) => {
            hasher.update([1]);
            hasher.update(percentile.to_bits().to_le_bytes());
        }
        None => hasher.update([0]),
    }
    hasher.update(options.split_max_fraction.to_bits().to_le_bytes());
    hasher.update(options.cohesion_split_threshold.to_bits().to_le_bytes());
    format!("{:x}", hasher.finalize())
}

fn build_graph(
    nodes: &[Node],
    edges: &[Edge],
    ambiguous_weight: f64,
) -> (Vec<String>, Vec<BTreeMap<usize, f64>>) {
    let mut qnames = nodes
        .iter()
        .filter(|node| !atlas_core::is_structural_node(node))
        .filter(|node| !node.file_path.starts_with(".atlas/"))
        .map(|node| node.qualified_name.clone())
        .collect::<Vec<_>>();
    qnames.sort();
    qnames.dedup();
    let index = qnames
        .iter()
        .enumerate()
        .map(|(index, qname)| (qname.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut adjacency = vec![BTreeMap::new(); qnames.len()];
    for edge in edges {
        if !matches!(
            edge.kind,
            EdgeKind::Calls
                | EdgeKind::References
                | EdgeKind::Imports
                | EdgeKind::Implements
                | EdgeKind::Extends
        ) {
            continue;
        }
        let Some(&source) = index.get(edge.source_qn.as_str()) else {
            continue;
        };
        let Some(&target) = index.get(edge.target_qn.as_str()) else {
            continue;
        };
        if source == target {
            continue;
        }
        let weight =
            match atlas_core::provenance_label(edge.confidence, edge.confidence_tier.as_deref()) {
                atlas_core::ProvenanceLabel::Ambiguous => ambiguous_weight.max(0.0),
                _ => 1.0,
            };
        if weight <= 0.0 {
            continue;
        }
        *adjacency[source].entry(target).or_insert(0.0) += weight;
        *adjacency[target].entry(source).or_insert(0.0) += weight;
    }
    (qnames, adjacency)
}

/// Partition the graph with optional hub exclusion, oversize splits, and
/// low-cohesion splits.
fn partition_graph(
    adjacency: &[BTreeMap<usize, f64>],
    options: &CommunityDetectionOptions,
) -> Vec<usize> {
    let node_count = adjacency.len();
    if node_count == 0 {
        return Vec::new();
    }
    let mut membership = if let Some(percentile) = options.exclude_hubs_percentile {
        partition_with_hub_exclusion(adjacency, options, percentile)
    } else {
        louvain(adjacency, options.resolution, options.max_levels).0
    };
    apply_split_passes(adjacency, &mut membership, options);
    compact_partition(&membership).0
}

fn partition_with_hub_exclusion(
    adjacency: &[BTreeMap<usize, f64>],
    options: &CommunityDetectionOptions,
    percentile: f64,
) -> Vec<usize> {
    let node_count = adjacency.len();
    let mut degrees: Vec<f64> = adjacency
        .iter()
        .map(|neighbours| neighbours.values().sum::<f64>())
        .collect();
    degrees.sort_by(|left, right| left.total_cmp(right));
    let index = ((percentile.clamp(0.0, 1.0) * node_count as f64).ceil() as usize)
        .saturating_sub(1)
        .min(node_count.saturating_sub(1));
    let threshold = degrees[index];
    let kept: Vec<usize> = (0..node_count)
        .filter(|node| {
            adjacency[*node].values().sum::<f64>() <= threshold && !adjacency[*node].is_empty()
        })
        .collect();
    if kept.len() < 2 {
        return louvain(adjacency, options.resolution, options.max_levels).0;
    }
    let mut sub_index = HashMap::with_capacity(kept.len());
    for (position, node) in kept.iter().enumerate() {
        sub_index.insert(*node, position);
    }
    let mut sub_adjacency = vec![BTreeMap::new(); kept.len()];
    for (position, node) in kept.iter().enumerate() {
        for (neighbour, weight) in &adjacency[*node] {
            if let Some(target) = sub_index.get(neighbour) {
                sub_adjacency[position].insert(*target, *weight);
            }
        }
    }
    let (sub_membership, _) = louvain(&sub_adjacency, options.resolution, options.max_levels);
    let mut membership = vec![usize::MAX; node_count];
    for (position, node) in kept.iter().enumerate() {
        membership[*node] = sub_membership[position];
    }
    let mut next_label = membership
        .iter()
        .copied()
        .filter(|label| *label != usize::MAX)
        .max()
        .map_or(0, |max| max + 1);
    for node in 0..node_count {
        if membership[node] != usize::MAX {
            continue;
        }
        let mut votes: BTreeMap<usize, usize> = BTreeMap::new();
        for neighbour in adjacency[node].keys() {
            let label = membership[*neighbour];
            if label != usize::MAX {
                *votes.entry(label).or_insert(0) += 1;
            }
        }
        let best = votes
            .into_iter()
            .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
            .map(|(label, _)| label);
        membership[node] = best.unwrap_or_else(|| {
            let label = next_label;
            next_label += 1;
            label
        });
    }
    membership
}

fn apply_split_passes(
    adjacency: &[BTreeMap<usize, f64>],
    membership: &mut [usize],
    options: &CommunityDetectionOptions,
) {
    let node_count = adjacency.len();
    for _ in 0..2 {
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (node, label) in membership.iter().enumerate() {
            groups.entry(*label).or_default().push(node);
        }
        let mut next_label = membership.iter().copied().max().map_or(0, |max| max + 1);
        let mut changed = false;
        for members in groups.into_values() {
            let oversized = members.len() >= 10
                && (members.len() as f64) > options.split_max_fraction * node_count as f64;
            let low_cohesion = members.len() >= 50
                && cohesion(adjacency, &members) < options.cohesion_split_threshold;
            if !oversized && !low_cohesion {
                continue;
            }
            let mut sub_index = HashMap::with_capacity(members.len());
            for (position, node) in members.iter().enumerate() {
                sub_index.insert(*node, position);
            }
            let mut sub_adjacency = vec![BTreeMap::new(); members.len()];
            for (position, node) in members.iter().enumerate() {
                for (neighbour, weight) in &adjacency[*node] {
                    if let Some(target) = sub_index.get(neighbour) {
                        sub_adjacency[position].insert(*target, *weight);
                    }
                }
            }
            let (sub_membership, _) =
                louvain(&sub_adjacency, options.resolution, options.max_levels);
            let (sub_membership, sub_count) = compact_partition(&sub_membership);
            if sub_count <= 1 {
                continue;
            }
            for (position, node) in members.iter().enumerate() {
                membership[*node] = next_label + sub_membership[position];
            }
            next_label += sub_count;
            changed = true;
        }
        if !changed {
            break;
        }
    }
}

fn cohesion(adjacency: &[BTreeMap<usize, f64>], members: &[usize]) -> f64 {
    let member_set: std::collections::HashSet<usize> = members.iter().copied().collect();
    let mut internal = 0.0;
    let mut incident = 0.0;
    for node in members {
        for (neighbour, weight) in &adjacency[*node] {
            incident += weight;
            if member_set.contains(neighbour) {
                internal += weight;
            }
        }
    }
    if incident <= 0.0 {
        0.0
    } else {
        internal / incident
    }
}

/// Standard Louvain: local moving followed by graph aggregation. Returns the
/// final partition plus modularity measured on the original graph.
fn louvain(
    adjacency: &[BTreeMap<usize, f64>],
    resolution: f64,
    max_levels: usize,
) -> (Vec<usize>, f64) {
    let node_count = adjacency.len();
    if node_count == 0 {
        return (Vec::new(), 0.0);
    }
    let mut graph = adjacency.to_vec();
    let mut membership = (0..node_count).collect::<Vec<_>>();
    let mut levels = 0;
    loop {
        let partition = local_moving(&graph, resolution);
        let (partition, community_count) = compact_partition(&partition);
        if community_count == graph.len() {
            break;
        }
        for community in membership.iter_mut() {
            *community = partition[*community];
        }
        graph = aggregate(&graph, &partition, community_count);
        levels += 1;
        if levels >= max_levels {
            break;
        }
    }
    let modularity = modularity(adjacency, &membership, resolution);
    (membership, modularity)
}

fn local_moving(adjacency: &[BTreeMap<usize, f64>], resolution: f64) -> Vec<usize> {
    let node_count = adjacency.len();
    let degree = adjacency
        .iter()
        .map(|neighbours| neighbours.values().sum::<f64>())
        .collect::<Vec<_>>();
    let total_weight = degree.iter().sum::<f64>();
    if total_weight == 0.0 {
        return (0..node_count).collect();
    }
    let two_m = total_weight;
    let mut community = (0..node_count).collect::<Vec<_>>();
    let mut total = degree.clone();

    loop {
        let mut improved = false;
        for node in 0..node_count {
            let current = community[node];
            let weight = degree[node];
            if weight == 0.0 {
                continue;
            }
            total[current] -= weight;

            let mut weights: BTreeMap<usize, f64> = BTreeMap::new();
            for (neighbour, edge_weight) in &adjacency[node] {
                *weights.entry(community[*neighbour]).or_insert(0.0) += edge_weight;
            }

            let mut best = current;
            let mut best_gain = weights.get(&current).copied().unwrap_or(0.0)
                - resolution * total[current] * weight / two_m;
            for (candidate, candidate_weight) in weights {
                let gain = candidate_weight - resolution * total[candidate] * weight / two_m;
                if gain > best_gain + 1e-12
                    || ((gain - best_gain).abs() <= 1e-12 && candidate < best)
                {
                    best = candidate;
                    best_gain = gain;
                }
            }

            total[best] += weight;
            if best != current {
                community[node] = best;
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }
    community
}

/// Compact community labels to `0..k` in first-seen order so aggregation can
/// index by label without gaps.
fn compact_partition(partition: &[usize]) -> (Vec<usize>, usize) {
    let mut mapping: BTreeMap<usize, usize> = BTreeMap::new();
    let mut compacted = Vec::with_capacity(partition.len());
    for label in partition {
        let next = mapping.len();
        let id = *mapping.entry(*label).or_insert(next);
        compacted.push(id);
    }
    (compacted, mapping.len())
}

fn aggregate(
    adjacency: &[BTreeMap<usize, f64>],
    community: &[usize],
    community_count: usize,
) -> Vec<BTreeMap<usize, f64>> {
    let mut aggregated = vec![BTreeMap::new(); community_count];
    let mut self_loops = vec![0.0; community_count];
    for source in 0..adjacency.len() {
        let source_community = community[source];
        for (target, weight) in &adjacency[source] {
            let target_community = community[*target];
            if source_community == target_community {
                if source < *target {
                    self_loops[source_community] += weight;
                }
            } else if source < *target {
                *aggregated[source_community]
                    .entry(target_community)
                    .or_insert(0.0) += weight;
                *aggregated[target_community]
                    .entry(source_community)
                    .or_insert(0.0) += weight;
            }
        }
    }
    for (index, loop_weight) in self_loops.into_iter().enumerate() {
        if loop_weight > 0.0 {
            *aggregated[index].entry(index).or_insert(0.0) += loop_weight;
        }
    }
    aggregated
}

fn modularity(adjacency: &[BTreeMap<usize, f64>], community: &[usize], resolution: f64) -> f64 {
    let total_weight = adjacency
        .iter()
        .map(|neighbours| neighbours.values().sum::<f64>())
        .sum::<f64>();
    if total_weight == 0.0 {
        return 0.0;
    }
    let two_m = total_weight;
    let mut internal = vec![0.0; community.iter().copied().max().unwrap_or(0) + 1];
    let mut degree = vec![0.0; internal.len()];
    for source in 0..adjacency.len() {
        let source_community = community[source];
        degree[source_community] += adjacency[source].values().sum::<f64>();
        for (target, weight) in &adjacency[source] {
            if source <= *target && source_community == community[*target] {
                internal[source_community] += weight;
            }
        }
    }
    let m = two_m / 2.0;
    internal
        .iter()
        .zip(degree.iter())
        .map(|(internal_weight, degree)| {
            internal_weight / m - resolution * (degree / two_m).powi(2)
        })
        .sum()
}

fn dominant_module(members: &[String], nodes: &HashMap<&str, &Node>) -> Option<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for member in members {
        let Some(node) = nodes.get(member.as_str()) else {
            continue;
        };
        let module = module_prefix(&node.file_path);
        *counts.entry(module).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
        .map(|(module, _)| module)
}

fn module_prefix(path: &str) -> String {
    let mut components = path.split('/');
    match components.next() {
        Some("packages") | Some("crates") => {
            let first = components.next().unwrap_or_default();
            if first.is_empty() {
                path.to_owned()
            } else {
                first.to_owned()
            }
        }
        Some(first) if !first.is_empty() => first.to_owned(),
        _ => path.to_owned(),
    }
}

fn membership_signature(members: &[String]) -> String {
    let mut sorted: Vec<&String> = members.iter().collect();
    sorted.sort();
    let mut hasher = Sha256::new();
    for member in sorted {
        hasher.update(member.as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..16]
        .to_owned()
}

struct PreviousCommunity {
    name: String,
    members: BTreeSet<String>,
    signature: String,
}

fn load_previous_communities(store: &Store) -> anyhow::Result<Vec<PreviousCommunity>> {
    let mut previous = Vec::new();
    for community in store
        .list_communities()
        .context("cannot list communities")?
    {
        if community.algorithm.as_deref() != Some(COMMUNITY_ALGORITHM) {
            continue;
        }
        let members: Vec<String> = store
            .get_community_nodes(community.id)
            .context("cannot list community members")?
            .into_iter()
            .map(|membership| membership.node_qualified_name)
            .collect();
        if members.is_empty() {
            continue;
        }
        previous.push(PreviousCommunity {
            name: community.name,
            signature: membership_signature(&members),
            members: members.into_iter().collect(),
        });
    }
    previous.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(previous)
}

/// Keep a previous name only when the membership signature matches or the
/// overlap is a strict majority of both sets. Greedy max-overlap, one-to-one.
fn remap_previous_names(communities: &mut [DetectedCommunity], previous: &[PreviousCommunity]) {
    let mut used: BTreeSet<String> = BTreeSet::new();
    for community in communities.iter_mut() {
        let mut best: Option<(&PreviousCommunity, usize)> = None;
        for candidate in previous {
            if used.contains(&candidate.name) {
                continue;
            }
            let overlap = community
                .members
                .iter()
                .filter(|member| candidate.members.contains(*member))
                .count();
            if overlap == 0 {
                continue;
            }
            let better = best.is_none_or(|(_, best_overlap)| overlap > best_overlap);
            if better {
                best = Some((candidate, overlap));
            }
        }
        let Some((candidate, overlap)) = best else {
            continue;
        };
        let signature_match = candidate.signature == community.member_signature;
        let strict_majority =
            overlap * 2 > community.members.len() && overlap * 2 > candidate.members.len();
        if signature_match || strict_majority {
            community.name = candidate.name.clone();
            used.insert(candidate.name.clone());
        }
    }
}

fn uniquify_names(communities: &mut [DetectedCommunity]) {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for community in communities {
        let count = seen.entry(community.name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            community.name = format!("{}-{}", community.name, *count);
        }
    }
}

fn persist_communities(store: &Store, communities: &[DetectedCommunity]) -> anyhow::Result<()> {
    let existing = store
        .list_communities()
        .context("cannot list communities")?;
    let reusable: BTreeMap<String, i64> = existing
        .iter()
        .filter(|community| community.algorithm.as_deref() == Some(COMMUNITY_ALGORITHM))
        .map(|community| (community.name.clone(), community.id))
        .collect();
    let mut kept: BTreeSet<String> = BTreeSet::new();

    for community in communities {
        let id = match reusable.get(&community.name) {
            Some(id) => {
                for membership in store
                    .get_community_nodes(*id)
                    .context("cannot list community members")?
                {
                    store
                        .remove_community_node(*id, &membership.node_qualified_name)
                        .context("cannot clear community member")?;
                }
                *id
            }
            None => store
                .create_community(&community.name, Some(COMMUNITY_ALGORITHM), Some(0), None)
                .with_context(|| format!("cannot create community {}", community.name))?,
        };
        store
            .set_community_signature(id, &community.member_signature)
            .context("cannot store community signature")?;
        for member in &community.members {
            store
                .add_community_node(id, member)
                .context("cannot add community member")?;
        }
        kept.insert(community.name.clone());
    }

    for community in existing {
        if community.algorithm.as_deref() == Some(COMMUNITY_ALGORITHM)
            && !kept.contains(&community.name)
        {
            store
                .delete_community(community.id)
                .context("cannot delete stale community")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph_from_edges(edges: &[(usize, usize)]) -> Vec<BTreeMap<usize, f64>> {
        let node_count = edges
            .iter()
            .flat_map(|(source, target)| [*source, *target])
            .max()
            .unwrap_or(0)
            + 1;
        let mut adjacency = vec![BTreeMap::new(); node_count];
        for (source, target) in edges {
            *adjacency[*source].entry(*target).or_insert(0.0) += 1.0;
            *adjacency[*target].entry(*source).or_insert(0.0) += 1.0;
        }
        adjacency
    }

    #[test]
    fn louvain_separates_two_dense_cliques() {
        // Two triangles connected by one bridge edge.
        let adjacency = graph_from_edges(&[(0, 1), (1, 2), (0, 2), (3, 4), (4, 5), (3, 5), (2, 3)]);
        let (membership, modularity) = louvain(&adjacency, 1.0, 10);
        assert_eq!(membership[0], membership[1]);
        assert_eq!(membership[1], membership[2]);
        assert_eq!(membership[3], membership[4]);
        assert_eq!(membership[4], membership[5]);
        assert_ne!(membership[0], membership[3]);
        assert!(modularity > 0.3, "modularity was {modularity}");
    }

    #[test]
    fn consecutive_detections_keep_names_and_signatures() {
        use atlas_core::{Edge, EdgeKind, NodeId, NodeKind, ParsedFile};
        let mut store = Store::open(":memory:").unwrap();
        store.migrate().unwrap();
        let make_node = |name: &str| atlas_core::Node {
            id: NodeId::UNSET,
            kind: NodeKind::Function,
            name: name.to_owned(),
            qualified_name: format!("src/{name}.rs::fn::{name}"),
            file_path: format!("src/{name}.rs"),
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
        };
        let names = ["a", "b", "c", "d", "e", "f"];
        let nodes: Vec<_> = names.iter().map(|name| make_node(name)).collect();
        let mut edges = Vec::new();
        for (left, right) in [
            ("a", "b"),
            ("b", "c"),
            ("a", "c"),
            ("d", "e"),
            ("e", "f"),
            ("d", "f"),
        ] {
            edges.push(Edge {
                id: 0,
                kind: EdgeKind::Calls,
                source_qn: format!("src/{left}.rs::fn::{left}"),
                target_qn: format!("src/{right}.rs::fn::{right}"),
                file_path: format!("src/{left}.rs"),
                line: Some(1),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            });
        }
        let mut files: BTreeMap<String, Vec<atlas_core::Node>> = BTreeMap::new();
        for node in nodes {
            files.entry(node.file_path.clone()).or_default().push(node);
        }
        let parsed: Vec<ParsedFile> = files
            .into_iter()
            .map(|(path, nodes)| ParsedFile {
                path: path.clone(),
                language: Some("rust".to_owned()),
                hash: "h".to_owned(),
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

        let first = detect_communities(&store, &CommunityDetectionOptions::default()).unwrap();
        let second = detect_communities(&store, &CommunityDetectionOptions::default()).unwrap();
        assert!(!first.partition_cache_hit);
        assert!(
            second.partition_cache_hit,
            "second detection must reuse the topology-hash partition cache"
        );
        let mut first_value = serde_json::to_value(&first).unwrap();
        let mut second_value = serde_json::to_value(&second).unwrap();
        first_value
            .as_object_mut()
            .unwrap()
            .remove("partition_cache_hit");
        second_value
            .as_object_mut()
            .unwrap()
            .remove("partition_cache_hit");
        assert_eq!(
            first_value, second_value,
            "cache-hit detection must be byte-identical"
        );
        assert_eq!(store.community_partition_cache_len().unwrap(), 1);
        let ids_after_first: Vec<(String, i64)> = store
            .list_communities()
            .unwrap()
            .into_iter()
            .map(|community| (community.name, community.id))
            .collect();
        assert!(!ids_after_first.is_empty());
        let third = detect_communities(&store, &CommunityDetectionOptions::default()).unwrap();
        assert!(third.partition_cache_hit);
        let ids_after_third: Vec<(String, i64)> = store
            .list_communities()
            .unwrap()
            .into_iter()
            .map(|community| (community.name, community.id))
            .collect();
        assert_eq!(
            ids_after_first, ids_after_third,
            "community ids must survive re-detection on an unchanged graph"
        );
        let first_names: Vec<_> = first
            .communities
            .iter()
            .map(|c| (c.name.clone(), c.member_signature.clone()))
            .collect();
        let second_names: Vec<_> = second
            .communities
            .iter()
            .map(|c| (c.name.clone(), c.member_signature.clone()))
            .collect();
        assert_eq!(first_names, second_names);
        assert_eq!(store.list_communities().unwrap().len(), 2);
    }

    #[test]
    fn module_prefix_groups_packages() {
        assert_eq!(
            module_prefix("packages/atlas-core/src/health.rs"),
            "atlas-core"
        );
        assert_eq!(module_prefix("src/lib.rs"), "src");
    }
    #[test]
    fn structural_nodes_are_excluded_from_partition() {
        use atlas_core::{NodeId, NodeKind};
        let make = |kind: NodeKind, name: &str, qn: &str, file: &str| Node {
            id: NodeId::UNSET,
            kind,
            name: name.to_owned(),
            qualified_name: qn.to_owned(),
            file_path: file.to_owned(),
            line_start: 1,
            line_end: 1,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "h".to_owned(),
            extra_json: serde_json::Value::Null,
            repo_provenance: None,
        };
        let nodes = vec![
            make(NodeKind::File, "a.rs", "a.rs", "a.rs"),
            make(NodeKind::Import, "use", "a.rs::import::use", "a.rs"),
            make(NodeKind::Function, "a", "a.rs::fn::a", "a.rs"),
            make(NodeKind::Function, "b", "b.rs::fn::b", "b.rs"),
        ];
        let edges = vec![
            Edge {
                id: 0,
                kind: EdgeKind::Calls,
                source_qn: "a.rs::fn::a".to_owned(),
                target_qn: "b.rs::fn::b".to_owned(),
                file_path: "a.rs".to_owned(),
                line: Some(1),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            },
            Edge {
                id: 1,
                kind: EdgeKind::Contains,
                source_qn: "a.rs".to_owned(),
                target_qn: "a.rs::import::use".to_owned(),
                file_path: "a.rs".to_owned(),
                line: Some(1),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            },
        ];
        let (qnames, adjacency) = build_graph(&nodes, &edges, 0.5);
        assert_eq!(qnames, vec!["a.rs::fn::a", "b.rs::fn::b"]);
        assert_eq!(adjacency.len(), 2);
    }
}
