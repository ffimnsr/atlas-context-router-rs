//! Edge provenance labels and multi-site evidence.
//!
//! Labels are derived at read time from the existing [`atlas_core::Edge`]
//! `confidence` and `confidence_tier` fields. No schema column is added and no
//! stored tier string is rewritten, so the derivation stays reversible and the
//! existing ranking inputs remain authoritative.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::Edge;

/// Three-level provenance label shown on every edge surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceLabel {
    /// Parser-verified structural relation (definition, import, explicit link).
    Extracted,
    /// Name- or text-derived relation with a recorded confidence score.
    Inferred,
    /// Unknown tier or low-confidence relation that needs review.
    Ambiguous,
}

impl ProvenanceLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extracted => "extracted",
            Self::Inferred => "inferred",
            Self::Ambiguous => "ambiguous",
        }
    }
}

impl std::fmt::Display for ProvenanceLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Tiers produced by parser-verified structural extraction.
const EXTRACTED_TIERS: &[&str] = &[
    "definite",
    "same_file",
    "explicit_import",
    "imports",
    "import_file",
    "import_symbol",
    "go_method",
    "python_method",
    "ts_method",
    "type_reference",
    "heritage_same_file",
    "heritage_import",
    "heritage_same_package",
    "markdown_link",
    "markdown_mention",
    "markdown_mention_path",
    "attribute",
    "mcp_env",
    "sql_table",
    "workspace_membership",
    "workspace_link",
    "repo_submodule_of",
    "repo_depends_on_repo",
    "registry_contains_repo",
];

/// Tiers produced by name/text inference rather than structural proof.
const INFERRED_TIERS: &[&str] = &[
    "text",
    "same_package",
    "receiver",
    "receiver_type",
    "name_only",
];

/// Map an edge's stored confidence and tier onto its provenance label.
///
/// Extracted tiers stay extracted even when a confidence value is low: the
/// tier records how the relation was found, not how strongly it scored.
/// Everything else with `confidence < 0.5` is ambiguous, then known inferred
/// tiers are inferred; an unknown or missing tier is ambiguous.
pub fn provenance_label(confidence: f32, tier: Option<&str>) -> ProvenanceLabel {
    if let Some(tier) = tier {
        let normalized = tier.trim().to_ascii_lowercase();
        if EXTRACTED_TIERS.contains(&normalized.as_str()) {
            return ProvenanceLabel::Extracted;
        }
        if INFERRED_TIERS.contains(&normalized.as_str()) {
            return if confidence < 0.5 {
                ProvenanceLabel::Ambiguous
            } else {
                ProvenanceLabel::Inferred
            };
        }
    }
    ProvenanceLabel::Ambiguous
}

/// One evidence site for an edge: the row itself or a folded duplicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeEvidence {
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_tier: Option<String>,
    /// True for the retained winner row, false for folded copies.
    pub primary: bool,
}

/// Return the row plus every folded `also_seen` copy for an edge.
///
/// Reads `extra_json.also_seen`; malformed entries are skipped rather than
/// failing the read path.
pub fn edge_evidence(edge: &Edge) -> Vec<EdgeEvidence> {
    let mut evidence = vec![EdgeEvidence {
        file_path: edge.file_path.clone(),
        line: edge.line,
        confidence: edge.confidence,
        confidence_tier: edge.confidence_tier.clone(),
        primary: true,
    }];
    let Some(copies) = edge.extra_json.get("also_seen").and_then(|v| v.as_array()) else {
        return evidence;
    };
    for copy in copies {
        let Some(file_path) = copy.get("file_path").and_then(|v| v.as_str()) else {
            continue;
        };
        evidence.push(EdgeEvidence {
            file_path: file_path.to_owned(),
            line: copy
                .get("line")
                .and_then(|v| v.as_u64())
                .map(|v| v.min(u32::MAX as u64) as u32),
            confidence: copy
                .get("confidence")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(0.0),
            confidence_tier: copy
                .get("confidence_tier")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            primary: false,
        });
    }
    evidence
}

/// Aggregate provenance counts for `status` and `list_graph_stats`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfidenceMix {
    pub extracted: i64,
    pub inferred: i64,
    pub ambiguous: i64,
    pub by_tier: BTreeMap<String, i64>,
}

impl ConfidenceMix {
    /// Add one edge observation.
    pub fn record(&mut self, confidence: f32, tier: Option<&str>) {
        match provenance_label(confidence, tier) {
            ProvenanceLabel::Extracted => self.extracted += 1,
            ProvenanceLabel::Inferred => self.inferred += 1,
            ProvenanceLabel::Ambiguous => self.ambiguous += 1,
        }
        let key = tier
            .map(str::trim)
            .filter(|tier| !tier.is_empty())
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        *self.by_tier.entry(key).or_insert(0) += 1;
    }

    pub fn total(&self) -> i64 {
        self.extracted + self.inferred + self.ambiguous
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EdgeKind;

    fn edge(confidence: f32, tier: Option<&str>) -> Edge {
        Edge {
            id: 1,
            kind: EdgeKind::Calls,
            source_qn: "a.rs::fn::a".to_owned(),
            target_qn: "b.rs::fn::b".to_owned(),
            file_path: "a.rs".to_owned(),
            line: Some(3),
            confidence,
            confidence_tier: tier.map(str::to_owned),
            extra_json: serde_json::Value::Null,
            repo_provenance: None,
        }
    }

    #[test]
    fn extracted_tiers_cover_every_parser_structural_tier() {
        for tier in [
            "definite",
            "same_file",
            "explicit_import",
            "imports",
            "markdown_link",
            "markdown_mention",
            "markdown_mention_path",
            "attribute",
            "mcp_env",
            "sql_table",
            "import_file",
            "import_symbol",
            "heritage_same_file",
            "heritage_import",
            "heritage_same_package",
        ] {
            assert_eq!(
                provenance_label(1.0, Some(tier)),
                ProvenanceLabel::Extracted,
                "tier {tier}"
            );
        }
    }

    #[test]
    fn inferred_tiers_require_minimum_confidence() {
        assert_eq!(
            provenance_label(1.0, Some("text")),
            ProvenanceLabel::Inferred
        );
        assert_eq!(
            provenance_label(0.65, Some("same_package")),
            ProvenanceLabel::Inferred
        );
        assert_eq!(
            provenance_label(0.3, Some("text")),
            ProvenanceLabel::Ambiguous,
            "low-confidence text edge must surface as ambiguous"
        );
    }

    #[test]
    fn unknown_and_missing_tiers_are_ambiguous() {
        assert_eq!(
            provenance_label(1.0, Some("mystery_tier")),
            ProvenanceLabel::Ambiguous
        );
        assert_eq!(provenance_label(1.0, None), ProvenanceLabel::Ambiguous);
    }

    #[test]
    fn confidence_boundary_at_half_is_inferred_for_known_inferred_tier() {
        assert_eq!(
            provenance_label(0.5, Some("same_package")),
            ProvenanceLabel::Inferred
        );
        assert_eq!(
            provenance_label(0.499, Some("same_package")),
            ProvenanceLabel::Ambiguous
        );
    }

    #[test]
    fn edge_evidence_includes_primary_and_folded_copies() {
        let mut edge = edge(1.0, Some("definite"));
        edge.extra_json = serde_json::json!({
            "also_seen": [
                {"file_path": "c.rs", "line": 9, "confidence": 0.65, "confidence_tier": "same_package"},
                {"file_path": "d.rs", "line": 11, "confidence": 0.3, "confidence_tier": "text"},
                {"line": 12}
            ]
        });
        let evidence = edge_evidence(&edge);
        assert_eq!(evidence.len(), 3);
        assert!(evidence[0].primary);
        assert_eq!(evidence[1].file_path, "c.rs");
        assert_eq!(evidence[2].confidence_tier.as_deref(), Some("text"));
    }

    #[test]
    fn edge_evidence_never_fails_on_malformed_extra() {
        let mut edge = edge(1.0, Some("definite"));
        edge.extra_json = serde_json::json!({"also_seen": "not-an-array"});
        assert_eq!(edge_evidence(&edge).len(), 1);
        edge.extra_json = serde_json::json!({"also_seen": [{"file_path": 4}]});
        assert_eq!(edge_evidence(&edge).len(), 1);
    }

    #[test]
    fn confidence_mix_groups_by_label_and_tier() {
        let mut mix = ConfidenceMix::default();
        mix.record(1.0, Some("definite"));
        mix.record(0.75, Some("imports"));
        mix.record(0.65, Some("same_package"));
        mix.record(0.3, Some("text"));
        mix.record(1.0, None);
        assert_eq!(mix.extracted, 2);
        assert_eq!(mix.inferred, 1);
        assert_eq!(mix.ambiguous, 2);
        assert_eq!(mix.total(), 5);
        assert_eq!(mix.by_tier.get("unknown"), Some(&1));
    }
}
