#![doc = include_str!("../README.md")]

mod annotate;
mod backup;
mod build_budget;
mod call_resolution;
pub mod communities;
pub mod config;
pub mod coverage;
mod doc_mentions;
mod embedding;
mod go_calls;
pub mod lang_policy;
mod owner_graph;
pub mod parser_fingerprint;
pub mod paths;
pub mod query_log;

mod build;
pub mod doctor;
mod heritage;
pub mod history_migrate;
mod import_edges;
mod import_files;
mod java_calls;
mod package_resolution;
mod post_process_snapshot;
mod postprocess;
mod python_typed_calls;
mod reachability;
mod reachability_measure;
mod reference_edges;
mod repo_graph;
mod run_metrics;
mod ts_calls;
mod update;
mod update_files;
mod update_post_process;
pub mod watch;

pub use backup::{
    BackupPolicy, backup_auxiliary_store, pre_write_backup, pre_write_backup_with_verified_source,
};
pub use build::{BuildOptions, BuildProgressCallback, BuildProgressEvent, BuildSummary};
pub use communities::{
    COMMUNITY_ALGORITHM, CommunityDetectionOptions, CommunityDetectionReport, DetectedCommunity,
    detect_communities,
};
pub use config::{
    BuildRunBudget, Config, ConfigTemplateProfile, EmbeddingBackendConfig, HooksConfig,
    MaintenanceConfig, SearchGuardMode,
};
pub use doc_mentions::{MentionPassSummary, refresh_doc_mentions, resolve_mention_texts};
pub use doctor::{
    DoctorCheck, DoctorCheckDetails, SHARED_DOCTOR_CHECKS, SchemaProbe, canonical_check_names,
    connection_mode_check, path_canonicality_check, probe_content_schema, probe_graph_schema,
    probe_session_schema, schema_version_check, session_schema_check, shared_checks,
};
pub use embedding::{
    DEFAULT_EMBED_CHUNK_LIMIT, EmbedChunkOptions, EmbedChunkReport, embed_pending_chunks,
};
pub use heritage::{HeritageSummary, refresh_heritage_edges};
pub use import_edges::{ImportEdgeSummary, refresh_import_edges};
pub use lang_policy::{Feature, LangEntry, LanguagePolicy, Maturity};
pub use postprocess::{
    POSTPROCESS_STAGE_ARCHITECTURE_METRICS, POSTPROCESS_STAGE_COMMUNITIES, POSTPROCESS_STAGE_FLOWS,
    POSTPROCESS_STAGE_LARGE_FUNCTION_SUMMARIES, POSTPROCESS_STAGE_QUERY_HINTS, PostprocessOptions,
    postprocess_graph, supported_postprocess_stages,
};
pub use reachability::{
    CrateRoot, CrateRootKind, ReachabilityGuard, ReachabilityResult, ReachabilityStatus,
    ReachabilitySummary, RustReachabilityIndex, crate_root_kind, diagnose_reachability,
};
pub use reachability_measure::{
    DEFAULT_MEASUREMENT_SAMPLE_LIMIT, MEASUREMENT_SOURCE, ReachabilityMeasurement, RustFileKind,
    SAME_PACKAGE_TIER, classify_rust_file_path, measure_same_package_edges,
};
pub use repo_graph::refresh_repo_registry_graph;
pub use run_metrics::{build_graph, build_graph_with_store, update_graph, update_graph_with_store};
pub use update::{UpdateOptions, UpdateSummary, UpdateTarget};
pub use watch::{FileWatcher, WatchBatchResult, WatchEvent, WatchRunner, WatchState};
