//! Config template rendering and profile write tests.

use super::super::*;
use super::*;
use std::fs;

#[test]
fn render_template_minimal_comments_all_keys() {
    let template = Config::render_template(ConfigTemplateProfile::Minimal).expect("template");

    assert!(template.contains("# parse_batch_size = 64"));
    assert!(template.contains("[search.embedding]\n# url = \"\""));
    assert!(!template.contains("http://localhost:11434"));
    assert!(template.contains("[insights]\n# large_function_loc = 80"));
    assert!(template.contains("# repeated_call_chain_min_length = 3"));
    assert!(template.contains("# outlier_percentile_cutoff = 95"));
    assert!(template.contains("# [[insights.layer_rules]]\n# name = \"layer_1\""));
    assert!(template.contains("# layer_rules_file = \"layer-rules.toml\""));
    assert!(template.contains("[sanitization]\n# redaction_rules_file = \"redaction-rules.toml\""));
    assert!(template.contains("# worker_threads = 2"));
    assert!(template.contains("[mcp.http_auth]\n# enabled = false"));
    assert!(!template.contains("\nparse_batch_size = 64\n"));
}

#[test]
fn rendered_minimal_template_loads_without_layer_rule_validation_error() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join(crate::paths::ATLAS_CONFIG),
        Config::render_template(ConfigTemplateProfile::Minimal).expect("template"),
    )
    .expect("write config");

    Config::load(dir.path()).expect("minimal template should load");
}

#[test]
fn render_template_full_activates_keys() {
    let template = Config::render_template(ConfigTemplateProfile::Full).expect("template");

    assert!(template.contains("[build]\nparse_batch_size = 64"));
    assert!(template.contains("build_graph = 900000"));
    assert!(template.contains("update_graph = 900000"));
    assert!(template.contains("get_review_context = 120000"));
    assert!(template.contains("hybrid_enabled = true"));
    assert!(template.contains("[search.embedding]\nurl = \"\""));
    assert!(!template.contains("http://localhost:11434"));
    assert!(template.contains("[insights]\nlarge_function_loc = 60"));
    assert!(template.contains("repeated_call_chain_min_length = 4"));
    assert!(template.contains("outlier_percentile_cutoff = 90"));
    assert!(template.contains("ignore_node_kinds = [\"import\"]"));
    assert!(template.contains("[[insights.layer_rules]]\nname = \"api\""));
    assert!(template.contains("# layer_rules_file = \"layer-rules.toml\""));
    // Unset optionals are omitted rather than rendered as `key = ""`, which
    // would fail config validation on load.
    assert!(!template.contains("redaction_rules_file ="));
    assert!(template.contains("[mcp.http_auth]\nenabled = true"));
    assert!(template.contains("required_scopes = { mcp = [\"atlas:mcp\", \"atlas:read\"] }"));
    // Tokenizer accounting: active tiktoken defaults in the full profile;
    // unset optional model/tokenizer_file keys are omitted.
    assert!(template.contains(
        "[context.tokenizer]\nencoding = \"o200k_base\"\nfallback = \"heuristic\"\nbytes_per_token = 4"
    ));
    assert!(!template.contains("tokenizer_file = \"\""));
    assert!(!template.contains("[context.tokenizer]\nprovider"));
}

#[test]
fn full_and_auto_templates_round_trip_through_config_load() {
    use std::fs;
    use tempfile::tempdir;

    for content in [
        Config::render_template(ConfigTemplateProfile::Full).expect("full template"),
        render_auto_template(
            &super::super::auto::SystemSnapshot {
                logical_cores: 8,
                physical_cores: 8,
                ram_total_bytes: 16 * 1024 * 1024 * 1024,
                ram_available_bytes: 8 * 1024 * 1024 * 1024,
            },
            &super::super::auto::RepoEstimate {
                files: 1_000,
                bytes: 64 * 1024 * 1024,
            },
        )
        .expect("auto template"),
    ] {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("config.toml"), &content).expect("write config");
        Config::load(dir.path()).expect("template must load without validation errors");
    }
}

#[test]
fn tokenizer_template_block_snapshot_matches_minimal_profile() {
    // Snapshot of the generated [context.tokenizer] block: active tiktoken
    // defaults commented out, local rank-file example never active.
    let template = Config::render_template(ConfigTemplateProfile::Minimal).expect("template");
    assert!(template.contains(
        "[context.tokenizer]\n# encoding = \"o200k_base\"\n# model = \"cl100k_base\"\n# tokenizer_file = \"tokenizer.json\"\n# fallback = \"heuristic\"\n# bytes_per_token = 4"
    ));
    assert!(template.contains("# tokenizer_file = \"tokenizers/custom.tiktoken\""));
}

#[test]
fn wiki_context_engine_describes_tokenizer_budget_accounting() {
    // Docs drift guard: the wiki context-engine page must keep describing
    // tokenizer-backed budget accounting whenever the config surface changes.
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../wiki/context-engine.md"
    ))
    .expect("read wiki context-engine page");
    assert!(
        doc.contains("### Payload budgets"),
        "wiki payload budgets section"
    );
    assert!(
        doc.contains("[context.tokenizer]"),
        "wiki tokenizer config block"
    );
    assert!(
        doc.contains("encoding = \"o200k_base\""),
        "wiki encoding default"
    );
    assert!(
        doc.contains("tiktoken` mode (default)"),
        "wiki tiktoken default mode"
    );
    assert!(doc.contains("fail_closed"), "wiki fail-closed behavior");
    assert!(doc.contains("token_accounting"), "wiki fallback metadata");
    assert!(
        doc.contains("downloaded on first use"),
        "wiki first-use download rule"
    );
}

#[test]
fn write_template_uses_selected_profile() {
    let dir = tempdir().expect("tempdir");
    let created =
        Config::write_template(dir.path(), ConfigTemplateProfile::Full).expect("write template");

    assert!(created);
    let text =
        fs::read_to_string(dir.path().join(crate::paths::ATLAS_CONFIG)).expect("read config");
    assert!(text.contains("# profile = \"full\""));
    assert!(text.contains("hybrid_enabled = true"));
    assert!(text.contains("[search.embedding]\nurl = \"\""));
    assert!(!text.contains("http://localhost:11434"));
    assert!(text.contains("large_function_loc = 60"));
    assert!(text.contains("repeated_call_chain_min_length = 4"));
}
