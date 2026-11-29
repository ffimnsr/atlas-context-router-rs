use crate::traits::LangParser;
use atlas_core::{EdgeKind, NodeKind, ParsedFile};

use super::*;
use crate::traits::ParseContext;

fn parse(src: &str) -> ParsedFile {
    let p = GoParser;
    let (pf, _) = p.parse(&ParseContext {
        rel_path: "cmd/main.go",
        file_hash: "cafebabe",
        source: src.as_bytes(),
        old_tree: None,
    });
    pf
}

#[test]
fn file_node_present() {
    let pf = parse("package main\n");
    assert!(pf.nodes.iter().any(|n| n.kind == NodeKind::File));
}

#[test]
fn package_node_present() {
    let pf = parse("package widgets\nfunc Hello() {}\n");
    let package = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Package)
        .expect("package node");
    assert_eq!(package.name, "widgets");
    assert_eq!(package.qualified_name, "cmd/main.go::package::widgets");
    assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Contains
        && e.source_qn == "cmd/main.go"
        && e.target_qn == package.qualified_name));
    assert!(
        pf.nodes.iter().any(|n| n.name == "Hello"
            && n.parent_name.as_deref() == Some(package.qualified_name.as_str()))
    );
}

#[test]
fn extracts_function() {
    let pf = parse("package main\nfunc Hello() string { return \"\" }");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Function && n.name == "Hello")
    );
}

#[test]
fn extracts_struct() {
    let pf = parse("package main\ntype Foo struct { x int }");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Struct && n.name == "Foo")
    );
}

#[test]
fn extracts_interface() {
    let pf = parse("package main\ntype Reader interface { Read(p []byte) (int, error) }");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Interface && n.name == "Reader")
    );
}

#[test]
fn extracts_method() {
    let pf = parse("package main\ntype Foo struct{}\nfunc (f *Foo) Bar() {}");
    let method = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Method && n.name == "Bar")
        .expect("method node");
    assert_eq!(method.qualified_name, "cmd/main.go::method::Foo.Bar");
    assert_eq!(
        method.parent_name.as_deref(),
        Some("cmd/main.go::package::main")
    );
}

#[test]
fn test_function_detected() {
    let pf = parse("package main\nfunc TestFoo(t *testing.T) {}");
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Test && n.name == "TestFoo")
    );
}

#[test]
fn import_edges() {
    let pf = parse("package main\nimport \"fmt\"\nfunc main() {}");
    assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Imports));
}

#[test]
fn same_file_call_resolved() {
    let src = "package main\nfunc helper() {}\nfunc caller() { helper() }";
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| e.kind == EdgeKind::Calls
            && e.source_qn.contains("caller")
            && e.target_qn.contains("helper")),
        "expected Calls edge; edges: {:?}",
        pf.edges
    );
}

#[test]
fn unresolved_call_keeps_text_target() {
    let src = "package main\nfunc caller() { helpers.Run() }";
    let pf = parse(src);
    let edge = pf
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::Calls)
        .expect("call edge");
    assert_eq!(edge.target_qn, "helpers.Run");
    assert_eq!(edge.confidence_tier.as_deref(), Some("text"));
}

#[test]
fn extracts_const_and_var_nodes() {
    let src = "package main\nconst (\nA = 1\nB = 2\n)\nvar c string\n";
    let pf = parse(src);
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Constant && n.name == "A")
    );
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Constant && n.name == "B")
    );
    let var = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Variable && n.name == "c")
        .expect("variable node");
    assert_eq!(var.return_type.as_deref(), Some("string"));
    assert_eq!(
        var.parent_name.as_deref(),
        Some("cmd/main.go::package::main")
    );
}

#[test]
fn resolves_method_call_on_receiver_scope() {
    let src = r#"
package main
type Foo struct{}
func (f *Foo) A() { f.B() }
func (f *Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::method::Foo.A"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_receiver_alias() {
    let src = r#"
package main
type Foo struct{}
func (f *Foo) A() { alias := f; alias.B() }
func (f *Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::method::Foo.A"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_typed_local_variable() {
    let src = r#"
package main
type Foo struct{}
func caller() { var local Foo; local.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_function_return_local() {
    let src = r#"
package main
type Foo struct{}
func NewFoo() Foo { return Foo{} }
func caller() { local := NewFoo(); local.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_method_return_local() {
    let src = r#"
package main
type Foo struct{}
func (f Foo) Clone() Foo { return f }
func caller(seed Foo) { local := seed.Clone(); local.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_function_return_chain() {
    let src = r#"
package main
type Foo struct{}
func NewFoo() Foo { return Foo{} }
func caller() { NewFoo().B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_method_return_chain() {
    let src = r#"
package main
type Foo struct{}
func (f Foo) Clone() Foo { return f }
func caller(seed Foo) { seed.Clone().B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_struct_field_receiver() {
    let src = r#"
package main
type Foo struct{}
type Holder struct{ foo Foo }
func caller(holder Holder) { holder.foo.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_returned_struct_field_chain() {
    let src = r#"
package main
type Foo struct{}
type Holder struct{ foo Foo }
func NewHolder() Holder { return Holder{} }
func caller() { NewHolder().foo.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_method_call_on_embedded_field_receiver() {
    let src = r#"
package main
type Foo struct{}
type Holder struct{ Foo }
func caller(holder Holder) { holder.Foo.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn resolves_promoted_method_call_on_embedded_receiver() {
    let src = r#"
package main
type Foo struct{}
type Holder struct{ Foo }
func caller(holder Holder) { holder.B() }
func (f Foo) B() {}
"#;
    let pf = parse(src);
    assert!(
        pf.edges.iter().any(|e| {
            e.kind == EdgeKind::Calls
                && e.source_qn == "cmd/main.go::fn::caller"
                && e.target_qn == "cmd/main.go::method::Foo.B"
        }),
        "edges: {:?}",
        pf.edges
    );
}

#[test]
fn query_extracts_go_syntax_facts() {
    let src = r#"package main
import "fmt"
type Foo struct{}
const A = 1
var b string
func helper() {}
func (f *Foo) Baz() { alias := f; alias.Baz(); helper() }"#;
    let p = GoParser;
    let (_, tree) = p.parse(&ParseContext {
        rel_path: "cmd/main.go",
        file_hash: "cafebabe",
        source: src.as_bytes(),
        old_tree: None,
    });
    let tree = tree.expect("go fixture should parse");
    let root = tree.root_node();
    let facts = super::facts::GoSyntaxFacts::extract(root, src.as_bytes())
        .expect("go query extraction should succeed");
    assert_eq!(facts.modules.len(), 1);
    assert_eq!(facts.functions.len(), 1);
    assert_eq!(facts.methods.len(), 1);
    assert_eq!(facts.types.len(), 1);
    assert_eq!(facts.imports.len(), 1);
    assert_eq!(facts.constants.len(), 1);
    assert_eq!(facts.variables.len(), 2);
    assert_eq!(facts.calls.len(), 2);
}

#[test]
fn duplicate_method_names_keep_call_edges() {
    // Two receiver types may declare methods with the same name in one file;
    // both bodies must still attribute their calls (client-go regression).
    let src = "package main\n\
type A struct{}\n\
func (a *A) Run() { helperA() }\n\
type B struct{}\n\
func (b *B) Run() { helperB() }\n\
func helperA() {}\n\
func helperB() {}\n";
    let pf = parse(src);
    let targets: Vec<&str> = pf
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls)
        .map(|e| e.target_qn.as_str())
        .collect();
    assert!(
        targets.contains(&"cmd/main.go::fn::helperA"),
        "{:?}",
        targets
    );
    assert!(
        targets.contains(&"cmd/main.go::fn::helperB"),
        "{:?}",
        targets
    );
    assert_eq!(
        targets
            .iter()
            .filter(|target| target.ends_with("helperA"))
            .count(),
        1
    );
}

#[test]
fn interface_method_specs_are_nodes() {
    let src = "package main\ntype Client interface { Get() *Request; Close() error }";
    let pf = parse(src);
    let get = pf
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Method && n.name == "Get")
        .expect("interface method node");
    assert_eq!(get.qualified_name, "cmd/main.go::method::Client.Get");
    assert_eq!(get.return_type.as_deref(), Some("*Request"));
    assert!(
        pf.nodes
            .iter()
            .any(|n| n.kind == NodeKind::Method && n.name == "Close")
    );
}

#[test]
fn typed_field_receiver_records_receiver_type() {
    // Get lives in another package/file at parse time, so the edge stays a
    // text target and must carry the inferred receiver type for the engine.
    let src = "package main\n\
type RESTClient struct{}\n\
type Client struct { rest *RESTClient }\n\
func (c *Client) Run() { c.rest.Get() }\n";
    let pf = parse(src);
    let edge = pf
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::Calls && e.source_qn.ends_with("Client.Run"))
        .expect("chain call edge");
    assert_eq!(edge.confidence_tier.as_deref(), Some("text"));
    let receiver_type = edge
        .extra_json
        .get("receiver_type")
        .and_then(|value| value.as_str());
    assert_eq!(receiver_type, Some("RESTClient"), "edge: {:?}", edge);
}
