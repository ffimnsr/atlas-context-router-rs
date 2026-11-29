use super::*;
use crate::traits::ParseContext;

fn parse(src: &str) -> ParsedFile {
    let (pf, _) = PythonParser.parse(&ParseContext {
        rel_path: "src/example.py",
        file_hash: "deadbeef",
        source: src.as_bytes(),
        old_tree: None,
    });
    pf
}

#[test]
fn local_constructor_assignments_type_the_receiver() {
    let pf = parse(
        "class Session:\n    def request(self):\n        pass\n\ndef run():\n    session = Session()\n    session.request()\n",
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py::fn::run"
                && edge.target_qn == "src/example.py::method::Session.request"
        }),
        "constructor-assigned receiver must resolve: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn super_calls_resolve_same_file_base_methods() {
    let pf = parse(
        "class Base:\n    def __init__(self):\n        pass\n\nclass Child(Base):\n    def __init__(self):\n        super().__init__()\n",
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py::method::Child.__init__"
                && edge.target_qn == "src/example.py::method::Base.__init__"
        }),
        "super() must resolve the same-file base method: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_methods_resolve_with_the_test_tier_prefix() {
    let pf = parse(
        "class T:\n    def test_a(self):\n        self.test_b()\n\n    def test_b(self):\n        pass\n",
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py::test::T.test_a"
                && edge.target_qn == "src/example.py::test::T.test_b"
        }),
        "test methods must resolve through the test tier: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn bare_call_prefers_module_function_over_same_named_method() {
    let pf = parse(
        "def construct_change_message(value):\n    return value\n\nclass M:\n    def construct_change_message(self):\n        return construct_change_message(self)\n",
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py::method::M.construct_change_message"
                && edge.target_qn == "src/example.py::fn::construct_change_message"
        }),
        "module function must win over the same-named method: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn local_class_inside_method_keeps_owner_chain() {
    let pf = parse(
        "class Outer:\n    def build(self):\n        class Local:\n            def run(self):\n                pass\n        return Local()\n",
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| { node.qualified_name == "src/example.py::class::Outer.build.Local" }),
        "local class must keep the method in its owner chain: {:?}",
        pf.nodes
            .iter()
            .map(|node| &node.qualified_name)
            .collect::<Vec<_>>()
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| { node.qualified_name == "src/example.py::method::Outer.build.Local.run" })
    );
}

#[test]
fn nested_function_inside_conditional_keeps_owner_chain() {
    let pf = parse(
        "class Apps:\n    def run(self, keys):\n        if keys:\n            pass\n        else:\n            def apply_next(model):\n                self.lazy(model)\n\n            apply_next([])\n",
    );
    assert!(
        pf.nodes
            .iter()
            .any(|node| node.qualified_name == "src/example.py::fn::Apps.apply_next"),
        "conditional nested function node missing: {:?}",
        pf.nodes
            .iter()
            .map(|node| (&node.kind, &node.qualified_name))
            .collect::<Vec<_>>()
    );
}

#[test]
fn class_body_container_initializers_attribute_calls_to_the_file() {
    let pf = parse("class M:\n    ops = [Thing()]\n\nclass Thing:\n    pass\n");
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py"
                && edge.target_qn == "src/example.py::class::Thing"
        }),
        "container initializer calls belong to the file: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn class_decorator_calls_are_attributed_to_the_file() {
    let pf = parse("@decorate\nclass C:\n    pass\n\ndef decorate(cls):\n    return cls\n");
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py"
                && edge.target_qn == "decorate"
        }),
        "class decorators belong to the file: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn class_body_assignment_calls_are_attributed_to_the_field() {
    let pf = parse("class C:\n    action = helper()\n\ndef helper():\n    pass\n");
    assert!(
        pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Variable
                && node.qualified_name == "src/example.py::field::C.action"
        }),
        "missing class field node: {:?}",
        pf.nodes
            .iter()
            .map(|node| &node.qualified_name)
            .collect::<Vec<_>>()
    );
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py::field::C.action"
                && edge.target_qn == "src/example.py::fn::helper"
        }),
        "class-body call must be attributed to the field: {:?}",
        pf.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn nested_classes_and_functions_use_owner_chain_qns() {
    let pf = parse(
        "class Outer:\n    class Meta:\n        pass\n\n    def run(self):\n        def inner():\n            pass\n        return inner\n",
    );
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.qualified_name == "src/example.py::class::Outer.Meta"),
        "nested class must keep the owner chain: {:?}",
        pf.nodes
            .iter()
            .map(|n| &n.qualified_name)
            .collect::<Vec<_>>()
    );
    assert!(
        pf.nodes
            .iter()
            .any(|n| { n.qualified_name == "src/example.py::fn::Outer.inner" }),
        "local function must be keyed by its class: {:?}",
        pf.nodes
            .iter()
            .map(|n| &n.qualified_name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn module_level_calls_are_attributed_to_the_file() {
    let pf = parse("def helper():\n    pass\n\nhelper()\n");
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/example.py"
                && edge.target_qn == "src/example.py::fn::helper"
        }),
        "missing module-level call: {:?}",
        pf.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| (&e.source_qn, &e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn class_body_calls_are_not_attributed_to_the_file() {
    let pf = parse("def helper():\n    pass\n\nclass C:\n    value = helper()\n");
    assert!(
        !pf.edges
            .iter()
            .any(|edge| { edge.kind == EdgeKind::Calls && edge.source_qn == "src/example.py" }),
        "class-body calls must not masquerade as module scope"
    );
}

#[test]
fn file_node_present() {
    let pf = parse("x = 1\n");
    assert!(pf.nodes.iter().any(|n| n.kind == NodeKind::File));
    assert_eq!(pf.language.as_deref(), Some("python"));
}

#[test]
fn extracts_function() {
    let pf = parse("def hello(x: int) -> str:\n    return str(x)\n");
    let f = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Function && n.name == "hello");
    assert!(f.is_some(), "function node not found");
    let f = f.unwrap();
    assert!(f.params.is_some());
    assert!(f.return_type.is_some());
}

#[test]
fn extracts_class() {
    let pf = parse("class Foo:\n    pass\n");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Class && n.name == "Foo")
    );
}

#[test]
fn extracts_method() {
    let pf = parse("class Foo:\n    def bar(self):\n        pass\n");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Method && n.name == "bar")
    );
}

#[test]
fn extracts_imports_nested_in_try_and_module_variables() {
    let pf = parse("try:\n    from .a import B\nexcept ImportError:\n    B = None\n\nX = 1\n");
    assert!(
        pf.nodes.iter().any(|n| {
            n.kind == NodeKind::Import
                && n.extra_json["bindings"]
                    .as_array()
                    .is_some_and(|bindings| bindings.iter().any(|binding| binding["local"] == "B"))
        }),
        "nested import must be captured: {:?}",
        pf.nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .map(|n| (&n.name, &n.extra_json))
            .collect::<Vec<_>>()
    );
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Variable && n.name == "X"),
        "module variable must be captured"
    );
}

#[test]
fn merges_repeated_module_imports() {
    let pf = parse("from m import a\nfrom m import b\n");
    let imports: Vec<&Node> = pf
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Import)
        .collect();
    assert_eq!(imports.len(), 1, "same module must merge into one node");
    let bindings = imports[0].extra_json["bindings"].as_array().unwrap();
    assert!(bindings.iter().any(|b| b["local"] == "a"), "{bindings:?}");
    assert!(bindings.iter().any(|b| b["local"] == "b"), "{bindings:?}");
}

#[test]
fn self_call_resolves_to_owning_class_method() {
    let pf =
        parse("class Foo:\n    def a(self):\n        self.b()\n\n    def b(self):\n        pass\n");
    assert!(
        pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls && edge.target_qn == "src/example.py::method::Foo.b"
        }),
        "self call must target the owning class: {:?}",
        pf.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| &e.target_qn)
            .collect::<Vec<_>>()
    );
}

#[test]
fn query_extracts_python_syntax_facts() {
    let mut parser = tree_sitter::Parser::new();
    let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
    parser
        .set_language(&language)
        .expect("tree-sitter-python grammar failed to load");
    let source = b"import os\nfrom pkg import helper\n@decorator\nclass Foo:\n    value = 1\n\n    @trace\n    def bar(self):\n        helper()\n\ndef top():\n    bar()\n";
    let tree = parser.parse(source, None).expect("fixture should parse");
    let facts = PythonSyntaxFacts::extract(tree.root_node(), source)
        .expect("python query extraction should succeed");

    assert!(!facts.imports.is_empty());
    assert!(!facts.classes.is_empty());
    assert!(!facts.functions.is_empty());
    assert!(!facts.methods.is_empty());
    assert!(!facts._assignments.is_empty());
    assert!(!facts.calls.is_empty());
}

#[test]
fn test_function_detected() {
    let pf = parse("def test_addition():\n    assert 1 + 1 == 2\n");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Test && n.name == "test_addition"),
        "test node not found"
    );
}

#[test]
fn test_method_detected() {
    let pf = parse("class TestFoo:\n    def test_bar(self):\n        pass\n");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Test && n.name == "test_bar"),
        "test method node not found"
    );
}

#[test]
fn import_statement_edges() {
    let pf = parse("import os\n");
    assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Imports));
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Import && n.name == "os")
    );
}

#[test]
fn import_from_statement_edges() {
    let pf = parse("from os.path import join\n");
    assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Imports));
}

#[test]
fn decorated_function_extracted() {
    let pf = parse("@staticmethod\ndef compute():\n    pass\n");
    let node = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Function && n.name == "compute")
        .expect("decorated function node");
    let decorators = node
        .extra_json
        .get("decorators")
        .and_then(|value| value.as_array())
        .expect("decorators metadata");
    assert_eq!(decorators.len(), 1);
    assert_eq!(decorators[0]["name"], "staticmethod");
}

#[test]
fn decorated_class_extracted() {
    let pf = parse("@dataclass\nclass Example:\n    pass\n");
    let node = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Class && n.name == "Example")
        .expect("decorated class node");
    let decorators = node
        .extra_json
        .get("decorators")
        .and_then(|value| value.as_array())
        .expect("decorators metadata");
    assert_eq!(decorators[0]["name"], "dataclass");
}

#[test]
fn contains_edges_present() {
    let pf = parse("class Foo:\n    def bar(self): pass\n");
    assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Contains));
}

#[test]
fn line_spans_accurate() {
    let pf = parse("def one():\n    pass\n\ndef two():\n    pass\n");
    let one = pf.nodes.iter().find(|n| n.name == "one").unwrap();
    let two = pf.nodes.iter().find(|n| n.name == "two").unwrap();
    assert!(one.line_start < two.line_start, "line ordering wrong");
}

#[test]
fn same_file_call_resolved() {
    let src = "def helper():\n    pass\n\ndef caller():\n    helper()\n";
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| e.kind == EdgeKind::Calls
            && e.source_qn.contains("caller")
            && e.target_qn.contains("helper")),
        "expected Calls edge from caller to helper; edges: {:?}",
        pf.edges
    );
}

#[test]
fn unresolved_call_keeps_text_target() {
    let src = "def caller():\n    imported.helper()\n";
    let pf = parse(src);
    let edge = pf
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::Calls)
        .expect("call edge");
    assert_eq!(edge.target_qn, "imported.helper");
    assert_eq!(edge.confidence_tier.as_deref(), Some("text"));
}

#[test]
fn no_empty_target_qn_in_call_edges() {
    // Parsers must not emit call edges with empty target_qn even when the
    // call target text extracted from the AST is empty.
    let src = "def f():\n    pass\n";
    let pf = parse(src);
    assert!(
        pf.edges.iter().all(|e| !e.target_qn.is_empty()),
        "call edge with empty target_qn found: {:?}",
        pf.edges
    );
}
