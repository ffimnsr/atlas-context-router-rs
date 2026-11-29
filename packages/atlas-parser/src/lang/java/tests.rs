use super::*;

fn parse(src: &str) -> ParsedFile {
    let language: tree_sitter::Language = tree_sitter_java::LANGUAGE.into();
    let (pf, _) = JavaParser::new(language).parse(&ParseContext {
        rel_path: "src/Main.java",
        file_hash: "deadbeef",
        source: src.as_bytes(),
        old_tree: None,
    });
    pf
}

#[test]
fn extracts_package_types_methods_imports_and_calls() {
    let pf = parse(
        "package demo.app;\nimport java.util.List;\n@Svc\nclass Main {\n  @Trace\n  void run() { helper(); }\n  void helper() {}\n}\ninterface Api { void ping(); }\nenum Mode { ON }\n",
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.qualified_name == "src/Main.java::package::demo.app")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.qualified_name == "src/Main.java::class::Main")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.qualified_name == "src/Main.java::interface::Api")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.qualified_name == "src/Main.java::enum::Mode")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.kind == NodeKind::Import && node.name == "java.util.List")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.kind == NodeKind::Variable && node.name == "Svc")
    );
    assert!(pf.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls && edge.target_qn == "src/Main.java::method::Main.helper"
    }));
}

#[test]
fn interface_extends_clauses_are_captured() {
    let pf = parse(
        "package demo;\ninterface A {}\ninterface B extends A {}\ninterface C extends A, B {}\n",
    );
    let bases = |name: &str| -> Vec<String> {
        pf.nodes
            .iter()
            .find(|node| node.name == name && node.kind == NodeKind::Interface)
            .and_then(|node| node.extra_json.get("bases"))
            .and_then(|value| value.as_array())
            .map(|bases| {
                bases
                    .iter()
                    .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(bases("B"), vec!["A"]);
    assert_eq!(bases("C"), vec!["A", "B"]);
}

#[test]
fn bundled_query_validates() {
    let language: tree_sitter::Language = tree_sitter_java::LANGUAGE.into();
    validate_query(&language).expect("java query should validate");
}

#[test]
fn nested_types_use_owner_chain_qns_and_resolve_same_file_calls() {
    let pf = parse(
        "package demo;\nclass Outer {\n  static class Inner { void m() {} }\n  void run() { new Inner().m(); }\n}\n",
    );
    assert!(pf.nodes.iter().any(|node| {
        node.kind == NodeKind::Class && node.qualified_name == "src/Main.java::class::Outer.Inner"
    }));
    assert!(pf.nodes.iter().any(|node| {
        node.kind == NodeKind::Method
            && node.qualified_name == "src/Main.java::method::Outer.Inner.m"
    }));
    assert!(pf.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.source_qn == "src/Main.java::method::Outer.run"
            && edge.target_qn == "src/Main.java::class::Outer.Inner"
            && edge.confidence_tier.as_deref() == Some("same_file")
    }));
    assert!(pf.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.source_qn == "src/Main.java::method::Outer.run"
            && edge.target_qn == "src/Main.java::method::Outer.Inner.m"
    }));
}

#[test]
fn enum_constants_are_fields_and_ctor_sources() {
    let pf = parse("package demo;\nenum Color { RED, GREEN('G'); Color() {} Color(char c) {} }\n");
    for constant in ["RED", "GREEN"] {
        assert!(
            pf.nodes.iter().any(|node| {
                node.kind == NodeKind::Variable
                    && node.qualified_name == format!("src/Main.java::field::Color.{constant}")
            }),
            "enum constant field node missing: {constant}"
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == format!("src/Main.java::field::Color.{constant}")
                    && edge.target_qn == "src/Main.java::enum::Color"
            }),
            "enum constant ctor edge missing: {constant}"
        );
    }
}

#[test]
fn local_classes_are_keyed_under_owner_method() {
    let pf = parse(
        "class Outer {\n  void keySet() {\n    class KeySetImpl extends Object {\n      void run() {}\n    }\n    new KeySetImpl();\n  }\n}\n",
    );
    assert!(
        pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Class
                && node.qualified_name == "src/Main.java::class::Outer.keySet.KeySetImpl"
        }),
        "local class node missing: {:?}",
        pf.nodes
            .iter()
            .map(|node| (&node.kind, &node.qualified_name))
            .collect::<Vec<_>>()
    );
    assert!(
        pf.nodes.iter().any(|node| {
            node.qualified_name == "src/Main.java::method::Outer.keySet.KeySetImpl.run"
        }),
        "local class method qn missing"
    );
}

#[test]
fn multiline_field_initializer_calls_attribute_to_the_file() {
    let pf = parse(
        "class A {\n  static final String S = String.valueOf(1)\n      .trim();\n  static final String T = String.valueOf(2);\n}\n",
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java"
                && edge.target_qn == "trim"
        }),
        "multiline initializer call must attribute to the file: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java::field::A.T"
                && edge.target_qn == "valueOf"
        }),
        "single-line initializer call must stay on the field: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn fields_and_constructors_carry_receiver_metadata() {
    let pf = parse(
        "class A {\n  B b = new B();\n  A() { helper(); }\n  void helper() {}\n  void use(B p) { b.g(); p.g(); }\n}\nclass B { void g() {} }\n",
    );
    assert!(pf.nodes.iter().any(|node| {
        node.kind == NodeKind::Variable
            && node.qualified_name == "src/Main.java::field::A.b"
            && node.extra_json.get("type").and_then(|v| v.as_str()) == Some("B")
    }));
    assert!(pf.nodes.iter().any(|node| {
        node.kind == NodeKind::Method && node.qualified_name == "src/Main.java::method::A.<init>"
    }));
    // Field initializer constructor call is attributed to the field.
    assert!(pf.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.source_qn == "src/Main.java::field::A.b"
            && edge.target_qn == "src/Main.java::class::B"
    }));
    // Constructor body call is attributed to `<init>`.
    assert!(pf.edges.iter().any(|edge| {
        edge.kind == EdgeKind::Calls
            && edge.source_qn == "src/Main.java::method::A.<init>"
            && edge.target_qn == "src/Main.java::method::A.helper"
    }));
    // Field and parameter receivers resolve to B.g; implicit receiver in A
    // stays typed to A for the engine to reject.
    let g_calls: Vec<&Edge> = pf
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.target_qn.ends_with("::method::B.g"))
        .collect();
    assert_eq!(g_calls.len(), 2);
    assert!(pf.edges.iter().any(|edge| {
        edge.extra_json
            .get("receiver_kind")
            .and_then(|v| v.as_str())
            == Some("new")
            && edge
                .extra_json
                .get("receiver_type")
                .and_then(|v| v.as_str())
                == Some("B")
    }));
}
