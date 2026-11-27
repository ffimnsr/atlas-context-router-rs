//! Shared Atlas domain model crate.
//!
//! Defines cross-crate types used by graph build, update, query, review, and
//! transport layers:
//! - graph node and edge kinds
//! - persisted and returned data models
//! - budget, health, and error contracts
//!
//! Most other Atlas crates depend on this crate for stable shared types instead
//! of re-declaring transport or storage-specific copies.

pub mod budget;
pub mod clock;
pub mod error;
pub mod error_codes;
pub mod health;
pub mod kinds;
pub mod model;
pub mod provenance;
pub mod readiness;
pub mod text_safe;

pub use budget::{
    BudgetHitBehavior, BudgetLimitRule, BudgetManager, BudgetNamespace, BudgetOutcomeClass,
    BudgetPolicy, BudgetReport, BudgetStage, BudgetStageRule, BudgetStatus,
    BuildUpdateBudgetCounters, budget_stage_rules,
};
pub use clock::{Clock, FixedClock, SystemClock, format_rfc3339, now_utc};
pub use error::{AtlasError, Result};
pub use error_codes::{ERROR_CODE_CATALOG_PATH, error_code_docs_ref};
pub use health::{
    GraphHealthInput, GraphStoreHealthClass, classify_graph_store_error,
    graph_health_error_message, graph_health_error_suggestions, is_logical_inconsistency_issue,
    is_schema_mismatch_error, select_graph_health_error_code, user_facing_error_message,
};
pub use kinds::{EdgeKind, NodeKind, is_structural_node};
pub use model::{
    AdvancedImpactResult, AmbiguityMeta, ArchitectureReport, BoundaryKind, BoundaryViolation,
    ChangeKind, ChangeRiskResult, ChangeType, ChangedFile, ChangedSymbolSummary, Community,
    CommunityNode, ConfidenceTier, ContentAsset, ContentAssetReason, ContextIntent, ContextOutcome,
    ContextRankingEvidence, ContextRequest, ContextResult, ContextScoreEvidence, ContextTarget,
    ContextTelemetry, CoverageStrength, DeadCodeCandidate, DependencyRemovalResult, Edge,
    ExtractFunctionCandidate, FileRecord, Flow, FlowMembership, FreshnessWarning,
    FuzzyCorrectionEvidence, GraphExpansionEvidence, GraphStats, HybridRankContribution,
    HybridRankingSource, HybridRrfEvidence, ImpactClass, ImpactResult, ImpactedNode,
    InsightEvidence, InsightFinding, InsightLineRange, InsightSeverity, InsightSummary,
    LargeFunctionReport, MetricsReport, MixedResultKind, Node, NodeId, NoiseReductionSummary,
    PackageOwner, PackageOwnerKind, ParsedFile, PatternReport, PayloadTruncationMeta,
    PostprocessExecutionMode, PostprocessRunState, PostprocessRunSummary, PostprocessStageStatus,
    PostprocessStageSummary, PostprocessStatus, ProvenanceMeta, RankingEvidence, ReasoningEvidence,
    ReasoningWarning, RefactorDryRunResult, RefactorEdit, RefactorEditKind, RefactorOperation,
    RefactorPatch, RefactorPlan, RefactorSafetyResult, RefactorValidationResult, ReferenceScope,
    RemovalImpactResult, RenamePreviewResult, RenameReference, RepoProvenance, RetrievalMode,
    ReviewContext, ReviewImpactOverview, RiskLevel, RiskReport, RiskSummary, SafetyBand,
    SafetyScore, SavedContextSource, ScoreEvidence, ScoredImpactNode, ScoredNode,
    SearchMatchedField, SearchQuery, SelectedEdge, SelectedFile, SelectedNode, SelectionReason,
    SimulatedRefactorImpact, TestAdjacencyResult, TestImpactResult, TokenAccountingMeta,
    TruncationMeta, WorkflowCallChain, WorkflowComponent, WorkflowFocusNode, WorkflowSummary,
    context_ranking_evidence_legend, ranking_evidence_legend,
};
pub use provenance::{
    ConfidenceMix, EdgeEvidence, ProvenanceLabel, edge_evidence, provenance_label,
};
pub use readiness::{
    GraphExecutionState, GraphReadiness, GraphReadinessInput, GraphToolRequirement, IntegrityState,
    ReadinessOverride, ReadinessVerdict,
};
pub use text_safe::{is_safe_command_arg, redact_secrets_before_truncate, sanitize_model_text};
