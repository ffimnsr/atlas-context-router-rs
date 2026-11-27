//! SQL external-profile extraction and default-install boundary.

use atlas_core::{EdgeKind, NodeKind};
use atlas_parser::{ExternalExtractor, ExternalParserConfig, ParserRegistry};

fn sql_registry() -> ParserRegistry {
    let mut registry = ParserRegistry::with_defaults();
    registry
        .register_externals(&[ExternalParserConfig {
            extractor: Some(ExternalExtractor::Sql),
            ..Default::default()
        }])
        .expect("sql profile registers");
    registry
}

#[test]
fn default_registry_does_not_parse_sql() {
    let registry = ParserRegistry::with_defaults();
    assert!(!registry.supports("db/schema.sql"));
}

#[test]
fn sql_profile_extracts_tables_columns_and_references() {
    let source = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sql/schema.sql"
    ))
    .expect("sql fixture");
    let registry = sql_registry();
    let (parsed, _) = registry
        .parse("db/schema.sql", "hash", &source, None)
        .expect("sql profile parses");
    let tables: Vec<&str> = parsed
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Struct)
        .map(|node| node.name.as_str())
        .collect();
    assert!(tables.contains(&"users"));
    assert!(tables.contains(&"active_users"));
    let columns: Vec<&str> = parsed
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Variable)
        .map(|node| node.name.as_str())
        .collect();
    assert!(columns.contains(&"id"));
    assert!(columns.contains(&"email"));
    assert!(columns.contains(&"org_id"));

    let references: Vec<&str> = parsed
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::References)
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert!(
        references
            .iter()
            .any(|target| target.ends_with("::struct::orgs")),
        "foreign key and routine reads must reference orgs: {references:?}"
    );
    assert!(
        parsed
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::References)
            .all(|edge| edge.confidence_tier.as_deref() == Some("sql_table"))
    );
}

#[test]
fn sql_profile_links_no_grammar_and_stays_out_of_the_default_install() {
    let config = ExternalParserConfig {
        extractor: Some(ExternalExtractor::Sql),
        ..Default::default()
    };
    assert!(config.grammar_dir.is_none());
    assert!(config.lib_path.is_none());
    assert_eq!(ExternalExtractor::Sql.default_lib_function(), "");
    assert!(!ParserRegistry::with_defaults().supports("db/schema.sql"));
}
