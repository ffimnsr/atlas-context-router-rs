//! End-to-end test of the documented SCIP adapter through the real
//! out-of-process parser-plugin protocol.

use atlas_core::{EdgeKind, NodeKind};
use atlas_parser::{ExternalLangParser, ExternalParserConfig, LangParser, ParseContext};

fn scip_config() -> ExternalParserConfig {
    ExternalParserConfig {
        language_name: "scip".to_owned(),
        extensions: vec!["rs".to_owned()],
        command: Some(env!("CARGO_BIN_EXE_atlas-scip-plugin").to_owned()),
        args: vec![
            "--scip".to_owned(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/scip/index.json").to_owned(),
        ],
        ..Default::default()
    }
}

#[test]
fn scip_index_round_trips_through_plugin_protocol() {
    let parser = ExternalLangParser::new(&scip_config()).expect("scip plugin config");
    let ctx = ParseContext {
        rel_path: "src/main.rs",
        file_hash: "hash-scip-fixture",
        source: b"fn main() {\n    helper();\n}\n\nstruct Config;\n",
        old_tree: None,
    };

    let (parsed, tree) = parser.parse_checked(&ctx).expect("SCIP adapter response");
    assert!(tree.is_none());
    assert_eq!(parsed.path, ctx.rel_path);
    assert_eq!(parsed.hash, ctx.file_hash);
    assert_eq!(parsed.language.as_deref(), Some("scip"));

    assert!(parsed.nodes.iter().any(|node| {
        node.qualified_name == "src/main.rs::function::main"
            && node.kind == NodeKind::Function
            && node.line_start == 3
    }));
    assert!(parsed.nodes.iter().any(|node| {
        node.qualified_name == "src/main.rs::struct::Config" && node.line_start == 7
    }));
    assert!(parsed.edges.iter().any(|edge| {
        edge.kind == EdgeKind::References
            && edge.target_qn == "src/lib.rs::function::helper"
            && edge.line == Some(4)
    }));
    assert!(
        parsed
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Contains)
            .all(|edge| edge.confidence == 1.0)
    );
}
