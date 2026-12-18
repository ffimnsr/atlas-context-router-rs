//! Config template rendering: profiles and per-section render helpers.

use std::collections::HashMap;

use anyhow::Result;

use super::Config;
use super::insights::InsightsLayerRule;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigTemplateProfile {
    Minimal,
    Standard,
    Full,
    Auto,
}

impl ConfigTemplateProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Full => "full",
            Self::Auto => "auto",
        }
    }
}

impl Config {
    pub fn render_template(profile: ConfigTemplateProfile) -> Result<String> {
        match profile {
            ConfigTemplateProfile::Auto => anyhow::bail!(
                "auto profile requires hardware and repo probes; use Config::render_auto_template"
            ),
            _ => Self::render_template_with(profile, Self::profile(profile), Vec::new()),
        }
    }

    /// Render a template from an explicit active config. `extra_banner_lines`
    /// are appended after the profile banner (used by the auto profile to
    /// explain its tuning inputs).
    pub(crate) fn render_template_with(
        profile: ConfigTemplateProfile,
        active: Config,
        extra_banner_lines: Vec<String>,
    ) -> Result<String> {
        let active_mode = matches!(
            profile,
            ConfigTemplateProfile::Full | ConfigTemplateProfile::Auto
        );
        active.build_run_budget()?;
        active.budget_policy()?;
        active.insights.validate()?;
        active.context.tokenizer.validate()?;

        let mut lines = vec![
            "# Atlas config template.",
            "#",
            "# Profile selected by `atlas init --profile`.",
            &format!("# profile = \"{}\"", profile.as_str()),
            "#",
            "# Lines that start with `# ` are examples. Remove leading `# ` to activate them.",
            "# All active values in this template validate against Atlas config rules.",
            "",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();

        match profile {
            ConfigTemplateProfile::Minimal => {
                lines.push(
                    "# Minimal profile: keep defaults, uncomment only overrides you need."
                        .to_owned(),
                );
                lines.push(String::new());
            }
            ConfigTemplateProfile::Standard => {
                lines.push(
                    "# Standard profile: common operational knobs shown with Atlas defaults."
                        .to_owned(),
                );
                lines.push(String::new());
            }
            ConfigTemplateProfile::Full => {
                lines.push(
                    "# Full profile: every key rendered as active config for copy-editing."
                        .to_owned(),
                );
                lines.push(String::new());
            }
            ConfigTemplateProfile::Auto => {}
        }

        for line in &extra_banner_lines {
            lines.push(line.clone());
        }
        if !extra_banner_lines.is_empty() {
            lines.push(String::new());
        }

        lines.extend(render_section(
            "build",
            &[
                (
                    "parse_batch_size",
                    active.build.parse_batch_size.to_string(),
                ),
                (
                    "max_files_per_run",
                    active.build.max_files_per_run.to_string(),
                ),
                (
                    "max_total_bytes_per_run",
                    active.build.max_total_bytes_per_run.to_string(),
                ),
                ("max_file_bytes", active.build.max_file_bytes.to_string()),
                (
                    "max_parse_failures",
                    active.build.max_parse_failures.to_string(),
                ),
                (
                    "max_parse_failure_ratio",
                    active.build.max_parse_failure_ratio.to_string(),
                ),
                (
                    "max_wall_time_ms",
                    active.build.max_wall_time_ms.to_string(),
                ),
            ],
            active_mode,
        ));

        lines.extend(render_section(
            "search",
            &[
                ("hybrid_enabled", active.search.hybrid_enabled.to_string()),
                ("top_k_fts", active.search.top_k_fts.to_string()),
                ("top_k_vector", active.search.top_k_vector.to_string()),
                ("rrf_k", active.search.rrf_k.to_string()),
                (
                    "max_query_candidates",
                    active.search.max_query_candidates.to_string(),
                ),
                (
                    "max_query_wall_time_ms",
                    active.search.max_query_wall_time_ms.to_string(),
                ),
                (
                    "query_log_path",
                    render_optional_string(active.search.query_log_path.as_deref()),
                ),
            ],
            active_mode,
        ));

        lines.extend(render_section_with_empty_keys(
            "search.embedding",
            &[
                (
                    "url",
                    render_optional_string(active.search.embedding.url.as_deref()),
                ),
                ("model", format!("\"{}\"", active.search.embedding.model)),
                (
                    "timeout_secs",
                    active.search.embedding.timeout_secs.to_string(),
                ),
                (
                    "max_retries",
                    active.search.embedding.max_retries.to_string(),
                ),
                (
                    "retry_backoff_ms",
                    active.search.embedding.retry_backoff_ms.to_string(),
                ),
            ],
            active_mode,
            &["url"],
        ));
        lines.push(
            "# Leave url empty to disable embeddings; set your backend URL to enable hybrid search."
                .to_owned(),
        );

        lines.extend(render_section(
            "analysis",
            &[
                (
                    "dead_code_certainty_threshold",
                    format!("\"{}\"", active.analysis.dead_code_certainty_threshold),
                ),
                (
                    "refactor_safety_threshold",
                    active.analysis.refactor_safety_threshold.to_string(),
                ),
                (
                    "impact_max_depth",
                    active.analysis.impact_max_depth.to_string(),
                ),
                (
                    "impact_max_nodes",
                    active.analysis.impact_max_nodes.to_string(),
                ),
                (
                    "dynamic_usage_allowlist",
                    render_string_array(&active.analysis.dynamic_usage_allowlist),
                ),
                (
                    "entrypoint_allowlist",
                    render_string_array(&active.analysis.entrypoint_allowlist),
                ),
                (
                    "framework_conventions_file",
                    render_optional_string(active.analysis.framework_conventions_file.as_deref()),
                ),
                (
                    "feedback_adjustment.enabled",
                    active.analysis.feedback_adjustment.enabled.to_string(),
                ),
            ],
            active_mode,
        ));

        lines.extend(render_section(
            "insights",
            &[
                (
                    "large_function_loc",
                    active.insights.large_function_loc.to_string(),
                ),
                (
                    "repeated_call_chain_min_length",
                    active.insights.repeated_call_chain_min_length.to_string(),
                ),
                ("high_fan_in", active.insights.high_fan_in.to_string()),
                ("high_fan_out", active.insights.high_fan_out.to_string()),
                ("high_coupling", active.insights.high_coupling.to_string()),
                (
                    "deep_chain_length",
                    active.insights.deep_chain_length.to_string(),
                ),
                ("max_findings", active.insights.max_findings.to_string()),
                (
                    "high_cyclomatic_complexity",
                    active.insights.high_cyclomatic_complexity.to_string(),
                ),
                (
                    "high_cognitive_complexity",
                    active.insights.high_cognitive_complexity.to_string(),
                ),
                (
                    "max_nesting_depth",
                    active.insights.max_nesting_depth.to_string(),
                ),
                ("branch_count", active.insights.branch_count.to_string()),
                (
                    "outlier_percentile_cutoff",
                    active.insights.outlier_percentile_cutoff.to_string(),
                ),
                (
                    "risk_public_api_weight",
                    active.insights.risk_public_api_weight.to_string(),
                ),
                (
                    "risk_fan_in_weight",
                    active.insights.risk_fan_in_weight.to_string(),
                ),
                (
                    "risk_fan_out_weight",
                    active.insights.risk_fan_out_weight.to_string(),
                ),
                (
                    "risk_cross_module_dependency_weight",
                    active
                        .insights
                        .risk_cross_module_dependency_weight
                        .to_string(),
                ),
                (
                    "risk_test_adjacency_mitigation_weight",
                    active
                        .insights
                        .risk_test_adjacency_mitigation_weight
                        .to_string(),
                ),
                (
                    "risk_dependency_depth_weight",
                    active.insights.risk_dependency_depth_weight.to_string(),
                ),
                (
                    "risk_unresolved_edge_weight",
                    active.insights.risk_unresolved_edge_weight.to_string(),
                ),
                (
                    "risk_large_function_weight",
                    active.insights.risk_large_function_weight.to_string(),
                ),
                (
                    "risk_loc_weight",
                    active.insights.risk_loc_weight.to_string(),
                ),
                (
                    "risk_cyclomatic_complexity_weight",
                    active
                        .insights
                        .risk_cyclomatic_complexity_weight
                        .to_string(),
                ),
                (
                    "risk_cognitive_complexity_weight",
                    active.insights.risk_cognitive_complexity_weight.to_string(),
                ),
                (
                    "risk_nesting_depth_weight",
                    active.insights.risk_nesting_depth_weight.to_string(),
                ),
                (
                    "risk_cycle_participation_weight",
                    active.insights.risk_cycle_participation_weight.to_string(),
                ),
                (
                    "risk_medium_threshold",
                    active.insights.risk_medium_threshold.to_string(),
                ),
                (
                    "risk_high_threshold",
                    active.insights.risk_high_threshold.to_string(),
                ),
                (
                    "similarity_high_threshold",
                    active.insights.similarity_high_threshold.to_string(),
                ),
                (
                    "similarity_medium_threshold",
                    active.insights.similarity_medium_threshold.to_string(),
                ),
                (
                    "similarity_low_threshold",
                    active.insights.similarity_low_threshold.to_string(),
                ),
                (
                    "duplicate_high_threshold",
                    active.insights.duplicate_high_threshold.to_string(),
                ),
                (
                    "duplicate_medium_threshold",
                    active.insights.duplicate_medium_threshold.to_string(),
                ),
                (
                    "duplicate_low_threshold",
                    active.insights.duplicate_low_threshold.to_string(),
                ),
                (
                    "duplicate_suppressions",
                    render_string_array(&active.insights.duplicate_suppressions),
                ),
                (
                    "ignore_files",
                    render_string_array(&active.insights.ignore_files),
                ),
                (
                    "ignore_modules",
                    render_string_array(&active.insights.ignore_modules),
                ),
                (
                    "ignore_node_kinds",
                    render_string_array(&active.insights.ignore_node_kinds),
                ),
            ],
            active_mode,
        ));

        lines.push("# layer_rules_file = \"layer-rules.toml\"".to_owned());

        lines.extend(render_insights_layer_rules(
            &active.insights.layer_rules,
            profile,
        ));

        lines.extend(render_section(
            "sanitization",
            &[(
                "redaction_rules_file",
                if active_mode {
                    render_optional_string(active.sanitization.redaction_rules_file.as_deref())
                } else {
                    render_optional_example_string(
                        active.sanitization.redaction_rules_file.as_deref(),
                        "redaction-rules.toml",
                    )
                },
            )],
            active_mode,
        ));

        lines.extend(render_section(
            "context",
            &[
                (
                    "max_context_nodes",
                    active.context.max_context_nodes.to_string(),
                ),
                (
                    "max_context_depth",
                    active.context.max_context_depth.to_string(),
                ),
                ("max_seed_nodes", active.context.max_seed_nodes.to_string()),
                ("max_seed_files", active.context.max_seed_files.to_string()),
                (
                    "max_traversal_depth",
                    active.context.max_traversal_depth.to_string(),
                ),
                (
                    "max_traversal_nodes",
                    active.context.max_traversal_nodes.to_string(),
                ),
                (
                    "max_traversal_edges",
                    active.context.max_traversal_edges.to_string(),
                ),
                (
                    "max_review_source_bytes",
                    active.context.max_review_source_bytes.to_string(),
                ),
                (
                    "max_context_payload_bytes",
                    active.context.max_context_payload_bytes.to_string(),
                ),
                (
                    "max_context_tokens_estimate",
                    active.context.max_context_tokens_estimate.to_string(),
                ),
                (
                    "max_file_excerpt_bytes",
                    active.context.max_file_excerpt_bytes.to_string(),
                ),
                (
                    "max_saved_context_bytes",
                    active.context.max_saved_context_bytes.to_string(),
                ),
            ],
            active_mode,
        ));

        lines.extend(render_section(
            "context.tokenizer",
            &[
                (
                    "encoding",
                    if active_mode {
                        render_optional_string(active.context.tokenizer.encoding.as_deref())
                    } else {
                        render_optional_example_string(
                            active.context.tokenizer.encoding.as_deref(),
                            "o200k_base",
                        )
                    },
                ),
                (
                    "model",
                    if active_mode {
                        render_optional_string(active.context.tokenizer.model.as_deref())
                    } else {
                        render_optional_example_string(
                            active.context.tokenizer.model.as_deref(),
                            "cl100k_base",
                        )
                    },
                ),
                (
                    "tokenizer_file",
                    if active_mode {
                        render_optional_string(active.context.tokenizer.tokenizer_file.as_deref())
                    } else {
                        render_optional_example_string(
                            active.context.tokenizer.tokenizer_file.as_deref(),
                            "tokenizer.json",
                        )
                    },
                ),
                (
                    "fallback",
                    format!("\"{}\"", active.context.tokenizer.fallback.as_str()),
                ),
                (
                    "bytes_per_token",
                    active.context.tokenizer.bytes_per_token.to_string(),
                ),
            ],
            active_mode,
        ));
        // Local rank-file example: keep commented unless a real local file
        // exists, so generated templates never activate a missing file.
        lines.push(
            "# To count with a local .tiktoken rank file instead of the first-use".to_owned(),
        );
        lines.push("# download, activate:".to_owned());
        lines.push("# encoding = \"o200k_base\"".to_owned());
        lines.push("# tokenizer_file = \"tokenizers/custom.tiktoken\"".to_owned());
        lines.push(String::new());

        lines.extend(render_section(
            "mcp",
            &[
                ("worker_threads", active.mcp.worker_threads.to_string()),
                ("tool_timeout_ms", active.mcp.tool_timeout_ms.to_string()),
                (
                    "tool_timeout_ms_by_tool",
                    render_timeout_map(&active.mcp.tool_timeout_ms_by_tool),
                ),
                (
                    "max_mcp_response_bytes",
                    active.mcp.max_mcp_response_bytes.to_string(),
                ),
            ],
            active_mode,
        ));

        lines.extend(render_section(
            "mcp.http_auth",
            &[
                ("enabled", active.mcp.http_auth.enabled.to_string()),
                (
                    "issuer",
                    render_optional_string(active.mcp.http_auth.issuer.as_deref()),
                ),
                (
                    "discovery_url",
                    render_optional_string(active.mcp.http_auth.discovery_url.as_deref()),
                ),
                (
                    "jwks_url",
                    render_optional_string(active.mcp.http_auth.jwks_url.as_deref()),
                ),
                (
                    "resource",
                    render_optional_string(active.mcp.http_auth.resource.as_deref()),
                ),
                (
                    "required_scopes",
                    render_string_array_map(&active.mcp.http_auth.required_scopes),
                ),
                (
                    "allowed_origins",
                    render_string_array(&active.mcp.http_auth.allowed_origins),
                ),
            ],
            active_mode,
        ));

        lines.push(String::new());
        lines.push(
            "# External (runtime) language parsers — uncomment to scan extra languages.".to_owned(),
        );
        lines.push(
            "# Extractor profiles keep built-in extraction for offloaded languages.".to_owned(),
        );
        lines.push("# [[parsers.external]]".to_owned());
        lines.push("# extractor = \"php\"".to_owned());
        lines.push("# grammar_dir = \"grammars/tree-sitter-php\"".to_owned());
        lines.push(String::new());
        lines.push("# [[parsers.external]]".to_owned());
        lines.push("# extractor = \"csharp\"".to_owned());
        lines.push("# lib_path = \"grammars/libtree-sitter-c-sharp.so\"".to_owned());
        lines.push("# # lib_function = \"tree_sitter_c_sharp\"".to_owned());
        lines.push(String::new());
        lines.push("# Generic node-kind mapping for a language without a profile.".to_owned());
        lines.push("# [[parsers.external]]".to_owned());
        lines.push("# language_name = \"zig\"".to_owned());
        lines.push("# extensions = [\"zig\"]".to_owned());
        lines.push("# grammar_dir = \"grammars/tree-sitter-zig\"".to_owned());
        lines.push("# [[parsers.external.symbols]]".to_owned());
        lines.push("# tree_kind = \"function_declaration\"".to_owned());
        lines.push("# node_kind = \"function\"".to_owned());
        lines.push(String::new());
        lines.push(
            "# Query/capture extraction for grammars without clean node-kind rules.".to_owned(),
        );
        lines.push("# [[parsers.external]]".to_owned());
        lines.push("# language_name = \"zig\"".to_owned());
        lines.push("# extensions = [\"zig\"]".to_owned());
        lines.push("# grammar_dir = \"grammars/tree-sitter-zig\"".to_owned());
        lines.push("# query_path = \"queries/zig.scm\"".to_owned());
        lines.push(String::new());
        lines.push("# Out-of-process plugin extraction (trusted local code):".to_owned());
        lines
            .push("# Plugin commands run as the Atlas user; no OS sandbox is provided.".to_owned());
        lines.push("# [[parsers.external]]".to_owned());
        lines.push("# language_name = \"zig\"".to_owned());
        lines.push("# extensions = [\"zig\"]".to_owned());
        lines.push("# command = \"atlas-parser-zig\"".to_owned());
        lines.push("# protocol = \"atlas-parser-json-v1\"".to_owned());
        lines.push("# timeout_ms = 30000".to_owned());
        lines.push("# max_response_bytes = 1048576".to_owned());
        lines.push(String::new());
        lines.push(
            "# Map extra extensions onto a registered built-in or external language.".to_owned(),
        );
        lines.push("# Keys are bare extensions without the leading dot.".to_owned());
        lines.push("# [parsers.extension_language]".to_owned());
        lines.push("# tmpl = \"rust\"".to_owned());
        lines.push("# jsx = \"javascript\"".to_owned());
        lines.push(String::new());

        lines.extend(render_section(
            "memory",
            &[(
                "allow_custom_frontends",
                active.memory.allow_custom_frontends.to_string(),
            )],
            active_mode,
        ));

        lines.extend(render_section(
            "memory.decay",
            &[
                ("enabled", active.memory.decay.enabled.to_string()),
                ("low_days", active.memory.decay.low_days.to_string()),
                ("normal_days", active.memory.decay.normal_days.to_string()),
                ("high_days", active.memory.decay.high_days.to_string()),
                (
                    "critical_never_prune",
                    active.memory.decay.critical_never_prune.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# critical memories are never auto-pruned while critical_never_prune = true"
                .to_owned(),
        );

        lines.extend(render_section(
            "memory.wake_up",
            &[
                ("max_items", active.memory.wake_up.max_items.to_string()),
                (
                    "max_feedback_items",
                    active.memory.wake_up.max_feedback_items.to_string(),
                ),
                (
                    "max_pending_changes",
                    active.memory.wake_up.max_pending_changes.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# wake-up pack lists are capped by max_items; feedback is always the smallest list"
                .to_owned(),
        );

        lines.extend(render_section(
            "memory.recall",
            &[
                (
                    "freshness_window_days",
                    active.memory.recall.freshness_window_days.to_string(),
                ),
                ("weight_time", active.memory.recall.weight_time.to_string()),
                (
                    "weight_business",
                    active.memory.recall.weight_business.to_string(),
                ),
                (
                    "primary_quota_ratio",
                    active.memory.recall.primary_quota_ratio.to_string(),
                ),
                (
                    "aux_max_hops",
                    active.memory.recall.aux_max_hops.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# weight_time + weight_business must stay below 1.0; quota reserves the primary lexical path"
                .to_owned(),
        );

        lines.extend(render_section(
            "memory.embedding",
            &[
                ("enabled", active.memory.embedding.enabled.to_string()),
                (
                    "provider",
                    render_optional_string(active.memory.embedding.provider.as_deref()),
                ),
                ("model", format!("\"{}\"", active.memory.embedding.model)),
                ("dimension", active.memory.embedding.dimension.to_string()),
            ],
            active_mode,
        ));
        lines.push(
            "# embeddings stay opt-in; enabled = true requires provider = \"search\" and search.embedding.url"
                .to_owned(),
        );

        lines.extend(render_section(
            "memory.search",
            &[
                (
                    "hybrid_weight_fts",
                    active.memory.search.hybrid_weight_fts.to_string(),
                ),
                (
                    "hybrid_weight_vector",
                    active.memory.search.hybrid_weight_vector.to_string(),
                ),
                (
                    "min_vector_similarity",
                    active.memory.search.min_vector_similarity.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# hybrid weights are reciprocal-rank-fusion weights; lexical hits always outrank vector-only hits"
                .to_owned(),
        );

        lines.extend(render_section(
            "overview",
            &[
                ("enabled", active.overview.enabled.to_string()),
                (
                    "auto_export_on_commit",
                    active.overview.auto_export_on_commit.to_string(),
                ),
                (
                    "auto_mark_stale_on_commit",
                    active.overview.auto_mark_stale_on_commit.to_string(),
                ),
                (
                    "external_analyzer_command",
                    render_optional_string(active.overview.external_analyzer_command.as_deref()),
                ),
                (
                    "ingest_after_external_command",
                    active.overview.ingest_after_external_command.to_string(),
                ),
                (
                    "max_subjects_per_run",
                    active.overview.max_subjects_per_run.to_string(),
                ),
                (
                    "max_packet_bytes",
                    active.overview.max_packet_bytes.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# overview memory exports bounded packets; Atlas never runs a model provider"
                .to_owned(),
        );

        lines.extend(render_section(
            "hooks",
            &[
                (
                    "search_guard",
                    render_optional_string(Some(active.hooks.search_guard.as_str())),
                ),
                ("refresh_docs", active.hooks.refresh_docs.to_string()),
            ],
            active_mode,
        ));
        lines.push(
            "# search_guard: off | nudge (default) | strict; guards fail open and never block"
                .to_owned(),
        );

        lines.extend(render_section(
            "maintenance",
            &[
                (
                    "backup_before_write",
                    active.maintenance.backup_before_write.to_string(),
                ),
                ("backup_keep", active.maintenance.backup_keep.to_string()),
                (
                    "backup_watch_batches",
                    active.maintenance.backup_watch_batches.to_string(),
                ),
            ],
            active_mode,
        ));
        lines.push(
            "# backup_keep is capped at 2; quick-check-verified backups precede every graph write"
                .to_owned(),
        );

        Ok(lines.join("\n"))
    }

    pub fn profile(profile: ConfigTemplateProfile) -> Self {
        let mut config = Self::default();
        match profile {
            ConfigTemplateProfile::Minimal => {}
            ConfigTemplateProfile::Auto => {
                // Tuned values are produced by `config::auto::tuned_config`;
                // this arm keeps `profile()` total for exhaustive matches.
            }
            ConfigTemplateProfile::Standard => {
                config.build.parse_batch_size = 64;
                config.search.max_query_wall_time_ms = 30_000;
                config.context.max_context_nodes = 100;
                config.mcp.tool_timeout_ms = 300_000;
            }
            ConfigTemplateProfile::Full => {
                config.search.hybrid_enabled = true;
                config.search.top_k_fts = 80;
                config.search.top_k_vector = 80;
                config.analysis.dead_code_certainty_threshold = "medium".to_owned();
                config.analysis.refactor_safety_threshold = 0.6;
                config.insights.large_function_loc = 60;
                config.insights.repeated_call_chain_min_length = 4;
                config.insights.high_fan_in = 15;
                config.insights.high_fan_out = 12;
                config.insights.max_findings = 100;
                config.insights.outlier_percentile_cutoff = 90;
                config.insights.ignore_node_kinds = vec!["import".to_owned()];
                config.insights.layer_rules = vec![
                    InsightsLayerRule {
                        name: "api".to_owned(),
                        path_prefixes: vec!["src/api".to_owned()],
                        module_prefixes: vec![],
                    },
                    InsightsLayerRule {
                        name: "domain".to_owned(),
                        path_prefixes: vec!["src/domain".to_owned()],
                        module_prefixes: vec![],
                    },
                ];
                config.context.max_context_nodes = 150;
                config.context.max_context_depth = 3;
                config.mcp.worker_threads = 4;
                config
                    .mcp
                    .tool_timeout_ms_by_tool
                    .insert("build_graph".to_owned(), 900_000);
                config
                    .mcp
                    .tool_timeout_ms_by_tool
                    .insert("update_graph".to_owned(), 900_000);
                config
                    .mcp
                    .tool_timeout_ms_by_tool
                    .insert("get_review_context".to_owned(), 120_000);
                config.mcp.http_auth.enabled = true;
                config.mcp.http_auth.issuer = Some("https://auth.atlas.test".to_owned());
                config.mcp.http_auth.resource = Some("https://atlas.test/mcp".to_owned());
                config.mcp.http_auth.required_scopes.insert(
                    "mcp".to_owned(),
                    vec!["atlas:mcp".to_owned(), "atlas:read".to_owned()],
                );
                config.mcp.http_auth.allowed_origins = vec!["https://app.atlas.test".to_owned()];
            }
        }
        config
    }
}

fn render_section(name: &str, fields: &[(&str, String)], active: bool) -> Vec<String> {
    render_section_with_empty_keys(name, fields, active, &[])
}

fn render_section_with_empty_keys(
    name: &str,
    fields: &[(&str, String)],
    active: bool,
    keep_empty_keys: &[&str],
) -> Vec<String> {
    let mut lines = vec![format!("[{name}]")];
    for (key, value) in fields {
        // Unset optionals render as the empty-string literal; emitting
        // `key = ""` would produce config that fails validation on load unless
        // the key explicitly allows an empty value.
        if value == "\"\"" && !keep_empty_keys.contains(key) {
            continue;
        }
        if active {
            lines.push(format!("{key} = {value}"));
        } else {
            lines.push(format!("# {key} = {value}"));
        }
    }
    lines.push(String::new());
    lines
}

fn render_optional_string(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("\"{value}\""),
        None => "\"\"".to_owned(),
    }
}

fn render_optional_example_string(value: Option<&str>, example: &str) -> String {
    match value {
        Some(value) => format!("\"{value}\""),
        None => format!("\"{example}\""),
    }
}

fn render_string_array(values: &[String]) -> String {
    let rendered = values
        .iter()
        .map(|value| format!("\"{value}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{rendered}]")
}

fn render_string_array_map(values: &HashMap<String, Vec<String>>) -> String {
    let mut items = values.iter().collect::<Vec<_>>();
    items.sort_by(|left, right| left.0.cmp(right.0));
    let rendered = items
        .into_iter()
        .map(|(key, value)| format!("{key} = {}", render_string_array(value)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {rendered} }}")
}

fn render_timeout_map(values: &HashMap<String, u64>) -> String {
    if values.is_empty() {
        return "{}".to_owned();
    }

    let mut pairs = values.iter().collect::<Vec<_>>();
    pairs.sort_by(|left, right| left.0.cmp(right.0));
    let rendered = pairs
        .into_iter()
        .map(|(key, value)| format!("{key} = {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {rendered} }}")
}

fn render_insights_layer_rules(
    rules: &[InsightsLayerRule],
    profile: ConfigTemplateProfile,
) -> Vec<String> {
    let active = matches!(
        profile,
        ConfigTemplateProfile::Full | ConfigTemplateProfile::Auto
    );
    if rules.is_empty() && active {
        return Vec::new();
    }

    let rendered_rules: Vec<InsightsLayerRule> = if rules.is_empty() {
        vec![InsightsLayerRule {
            name: "layer_1".to_owned(),
            path_prefixes: vec!["src/path-prefix".to_owned()],
            module_prefixes: vec!["crate::module_prefix".to_owned()],
        }]
    } else {
        rules.to_vec()
    };

    let mut lines = Vec::new();
    for (index, rule) in rendered_rules.iter().enumerate() {
        if active {
            lines.push("[[insights.layer_rules]]".to_owned());
            lines.push(format!("name = \"{}\"", rule.name));
            lines.push(format!(
                "path_prefixes = {}",
                render_string_array(&rule.path_prefixes)
            ));
            lines.push(format!(
                "module_prefixes = {}",
                render_string_array(&rule.module_prefixes)
            ));
        } else {
            lines.push("# [[insights.layer_rules]]".to_owned());
            lines.push(format!("# name = \"layer_{}\"", index + 1));
            lines.push("# path_prefixes = [\"src/path-prefix\"]".to_owned());
            lines.push("# module_prefixes = [\"crate::module_prefix\"]".to_owned());
        }
        lines.push(String::new());
    }
    lines
}
