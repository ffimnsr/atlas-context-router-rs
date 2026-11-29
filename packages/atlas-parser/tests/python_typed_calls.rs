//! Parser-level typed-receiver tests for Python call resolution.
//!
//! These lock the structural evidence added for the residual capture patch:
//! annotated parameters, `self.<field>` annotations, return-annotation
//! chains, and same-file MRO all resolve before any name-only fallback.

use atlas_core::{EdgeKind, ParsedFile};
use atlas_parser::lang::python::PythonParser;
use atlas_parser::traits::{LangParser, ParseContext};

fn parse(src: &str) -> ParsedFile {
    let (parsed, _) = PythonParser.parse(&ParseContext {
        rel_path: "app.py",
        file_hash: "cafebabe",
        source: src.as_bytes(),
        old_tree: None,
    });
    parsed
}

fn call_targets(parsed: &ParsedFile) -> Vec<String> {
    parsed
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .map(|edge| edge.target_qn.clone())
        .collect()
}

#[test]
fn annotated_parameter_receiver_resolves_same_file_method() {
    let parsed = parse(
        "class Service:\n\
         \x20   def run(self):\n\
         \x20       pass\n\
         \n\
         def use(service: Service):\n\
         \x20   service.run()\n",
    );
    assert!(
        call_targets(&parsed).contains(&"app.py::method::Service.run".to_owned()),
        "edges: {:?}",
        parsed.edges
    );
}

#[test]
fn constructor_parameter_assigned_to_self_resolves_in_other_methods() {
    let parsed = parse(
        "class Client:\n\
         \x20   def execute(self):\n\
         \x20       pass\n\
         \n\
         class Service:\n\
         \x20   def __init__(self, client: Client):\n\
         \x20       self.client = client\n\
         \n\
         \x20   def run(self):\n\
         \x20       self.client.execute()\n",
    );
    assert!(
        call_targets(&parsed).contains(&"app.py::method::Client.execute".to_owned()),
        "edges: {:?}",
        parsed.edges
    );
}

#[test]
fn return_annotation_chain_types_an_assigned_local() {
    let parsed = parse(
        "class Session:\n\
         \x20   def request(self):\n\
         \x20       pass\n\
         \n\
         def build() -> Session:\n\
         \x20   return Session()\n\
         \n\
         def run():\n\
         \x20   session = build()\n\
         \x20   session.request()\n",
    );
    assert!(
        call_targets(&parsed).contains(&"app.py::method::Session.request".to_owned()),
        "edges: {:?}",
        parsed.edges
    );
}

#[test]
fn self_call_walks_same_file_base_chain() {
    let parsed = parse(
        "class Base:\n\
         \x20   def helper(self):\n\
         \x20       pass\n\
         \n\
         class Child(Base):\n\
         \x20   def run(self):\n\
         \x20       self.helper()\n",
    );
    assert!(
        call_targets(&parsed).contains(&"app.py::method::Base.helper".to_owned()),
        "edges: {:?}",
        parsed.edges
    );
}

#[test]
fn unannotated_self_field_receiver_is_never_guessed() {
    // `self.client` has no type evidence; the call must not bind a same-name
    // method of another class. The untyped receiver stays a text edge for the
    // engine, which refuses unknown-receiver guesses.
    let parsed = parse(
        "class Client:\n\
         \x20   def execute(self):\n\
         \x20       pass\n\
         \n\
         class Service:\n\
         \x20   def run(self):\n\
         \x20       self.client.execute()\n",
    );
    let edge = parsed
        .edges
        .iter()
        .find(|edge| edge.kind == EdgeKind::Calls && edge.target_qn.contains("execute"))
        .expect("call edge");
    assert_eq!(edge.target_qn, "self.client.execute");
    assert_eq!(edge.confidence_tier.as_deref(), Some("text"));
}
