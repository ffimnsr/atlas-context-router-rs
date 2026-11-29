use super::*;
use crate::build::{BuildOptions, build_graph};
use crate::config::BuildRunBudget;
use crate::update::{UpdateOptions, UpdateTarget, update_graph};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Atlas Test")
        .env("GIT_AUTHOR_EMAIL", "test@atlas")
        .env("GIT_COMMITTER_NAME", "Atlas Test")
        .env("GIT_COMMITTER_EMAIL", "test@atlas")
        .status()
        .expect("git command");
    assert!(status.success(), "git {args:?} failed");
}

fn repo(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "--quiet"]);
    for (path, contents) in files {
        let full = dir.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, contents).unwrap();
    }
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "--quiet", "-m", "init"]);
    dir
}

fn build(dir: &TempDir) -> Store {
    let db = dir.path().join("worldtree.db");
    build_graph(
        Utf8Path::from_path(dir.path()).unwrap(),
        db.to_str().unwrap(),
        &BuildOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            budget: BuildRunBudget::default(),
            source_repo_id: None,
            namespace_qualified_names: false,
            external_parsers: Vec::new(),
            extension_language: BTreeMap::new(),
            backup: crate::backup::BackupPolicy::default(),
            progress: None,
        },
    )
    .unwrap();
    Store::open(db.to_str().unwrap()).unwrap()
}

#[test]
fn python_annotated_parameter_resolves_cross_file_method() {
    let dir = repo(&[
        (
            "lib.py",
            "class Store:\n    def load(self):\n        pass\n",
        ),
        (
            "app.py",
            "from lib import Store\n\ndef run(store: Store):\n    store.load()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::run"
                && edge.target_qn == "lib.py::method::Store.load"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "missing typed parameter target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_constructor_return_annotation_chain_resolves() {
    let dir = repo(&[
        (
            "lib.py",
            "class Session:\n    def request(self):\n        pass\n\n\ndef build() -> Session:\n    return Session()\n",
        ),
        (
            "app.py",
            "from lib import build\n\ndef run():\n    session = build()\n    session.request()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::run"
                && edge.target_qn == "lib.py::method::Session.request"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "missing return-annotation chain target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_await_factory_chain_resolves_through_class_field() {
    let dir = repo(&[
        (
            "http.py",
            "class HTTPResponse:\n    def json(self):\n        pass\n\n\nclass HTTPClient:\n    async def execute(self, request) -> HTTPResponse:\n        return HTTPResponse()\n",
        ),
        (
            "zoom.py",
            "from http import HTTPClient\n\n\nclass ZoomClient:\n    def get_client(self) -> HTTPClient:\n        return HTTPClient()\n\n\nclass ZoomDataSource:\n    def __init__(self, client: ZoomClient):\n        self.http = client.get_client()\n\n    async def run(self):\n        response = await self.http.execute(None)\n        return response.json()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "zoom.py").unwrap();
    let targets: Vec<(&str, Option<&str>)> = edges
        .iter()
        .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    for expected in [
        "http.py::method::HTTPClient.execute",
        "http.py::method::HTTPResponse.json",
    ] {
        assert!(
            targets.contains(&(expected, Some("python_method"))),
            "missing {expected}: {targets:?}"
        );
    }
}

#[test]
fn python_class_field_alias_types_receiver_in_earlier_file() {
    let dir = repo(&[
        (
            "app.py",
            "from base import SimpleTestCase\n\n\nclass MyTest(SimpleTestCase):\n    def test_view(self):\n        self.client.get('/')\n",
        ),
        (
            "base.py",
            "class Client:\n    def get(self, path):\n        pass\n\n\nclass SimpleTestCase:\n    client_class = Client\n\n    @classmethod\n    def _pre_setup(cls):\n        cls.client = cls.client_class()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let app_edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        app_edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::test::MyTest.test_view"
                && edge.target_qn == "base.py::method::Client.get"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "inherited class-field alias did not type the receiver: {:?}",
        app_edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
    let base_edges = store.edges_by_file_for_repo(&id, "base.py").unwrap();
    assert!(
        base_edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "base.py::method::SimpleTestCase._pre_setup"
                && edge.target_qn == "base.py::class::Client"
        }),
        "class-body constructor alias did not resolve: {:?}",
        base_edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_super_method_resolves_across_files() {
    let dir = repo(&[
        (
            "base.py",
            "class LazyObject:\n    def __setattr__(self, name, value):\n        pass\n",
        ),
        (
            "app.py",
            "from base import LazyObject\n\n\nclass Settings(LazyObject):\n    def __setattr__(self, name, value):\n        super().__setattr__(name, value)\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::method::Settings.__setattr__"
                && edge.target_qn == "base.py::method::LazyObject.__setattr__"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "cross-file super method did not resolve: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_class_alias_factory_result_receiver_resolves() {
    let dir = repo(&[
        (
            "checks.py",
            "class Checks:\n    def check(self, obj):\n        pass\n",
        ),
        (
            "admin.py",
            "from checks import Checks\n\n\nclass Admin:\n    checks_class = Checks\n\n    def check(self):\n        self.checks_class().check(self)\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "admin.py").unwrap();
    let check_edges: Vec<(&str, Option<&str>)> = edges
        .iter()
        .filter(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "admin.py::method::Admin.check"
        })
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    assert!(
        check_edges.contains(&("checks.py::method::Checks.check", Some("python_method"))),
        "class-alias factory receiver did not type: {check_edges:?}"
    );
}

#[test]
fn python_incremental_update_keeps_inherited_field_typing() {
    let dir = repo(&[
        (
            "app.py",
            "from base import SimpleTestCase\n\n\nclass MyTest(SimpleTestCase):\n    def test_view(self):\n        self.client.get('/')\n",
        ),
        (
            "base.py",
            "class Client:\n    def get(self, path):\n        pass\n\n\nclass SimpleTestCase:\n    client_class = Client\n\n    @classmethod\n    def _pre_setup(cls):\n        cls.client = cls.client_class()\n",
        ),
    ]);
    let store = build(&dir);
    drop(store);
    std::fs::write(
        dir.path().join("app.py"),
        "from base import SimpleTestCase\n\n\nclass MyTest(SimpleTestCase):\n    def test_view(self):\n        # touched\n        self.client.get('/')\n",
    )
    .unwrap();
    let db = dir.path().join("worldtree.db");
    update_graph(
        Utf8Path::from_path(dir.path()).unwrap(),
        db.to_str().unwrap(),
        &UpdateOptions {
            fail_fast: true,
            batch_size: 16,
            target: UpdateTarget::Files(vec!["app.py".to_owned()]),
            ..UpdateOptions::default()
        },
    )
    .unwrap();
    let store = Store::open(db.to_str().unwrap()).unwrap();
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::test::MyTest.test_view"
                && edge.target_qn == "base.py::method::Client.get"
        }),
        "incremental update dropped the inherited field type: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_module_level_singleton_types_receiver() {
    let dir = repo(&[
        ("pkg/__init__.py", "from .registry import apps\n"),
        (
            "pkg/registry.py",
            "class Apps:\n    def populate(self, installed):\n        pass\n\n\napps = Apps(installed_apps=None)\n",
        ),
        (
            "setup.py",
            "from pkg import apps\n\n\ndef setup():\n    apps.populate([])\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "setup.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "setup.py::fn::setup"
                && edge.target_qn == "pkg/registry.py::method::Apps.populate"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "module-level singleton receiver did not resolve: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_untyped_field_receiver_is_never_guessed() {
    let dir = repo(&[(
        "app.py",
        "class Runner:\n    def open(self):\n        pass\n\n    def run(self):\n        self.unknown.open()\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    let guessed: Vec<&str> = edges
        .iter()
        .filter(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::method::Runner.run"
                && edge.target_qn == "app.py::method::Runner.open"
        })
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert!(
        guessed.is_empty(),
        "untyped self field must never bind the enclosing class: {guessed:?}"
    );
}

#[test]
fn reference_edges_emit_type_references_and_toggle_off() {
    let dir = repo(&[
        ("src/scene.ts", "export class Scene {\n  run() {}\n}\n"),
        (
            "src/editor.ts",
            "import { Scene } from './scene';\n\nexport function runWith(scene: Scene): Scene {\n  return scene;\n}\n",
        ),
    ]);
    let mut store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    crate::reference_edges::apply_reference_edges(
        &mut store,
        Utf8Path::from_path(dir.path()).unwrap(),
        &id,
        true,
    )
    .unwrap();
    let count = |store: &Store| -> usize {
        store
            .edges_by_file_for_repo(&id, "src/editor.ts")
            .unwrap()
            .iter()
            .filter(|edge| edge.confidence_tier.as_deref() == Some("type_reference"))
            .count()
    };
    let enabled = count(&store);
    assert!(enabled >= 1, "reference edges missing: {enabled}");
    let edges = store.edges_by_file_for_repo(&id, "src/editor.ts").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.confidence_tier.as_deref() == Some("type_reference")
                && edge.source_qn == "src/editor.ts::fn::runWith"
                && edge.target_qn == "src/scene.ts::class::Scene"
        }),
        "annotation reference must target the imported type"
    );
    crate::reference_edges::apply_reference_edges(
        &mut store,
        Utf8Path::from_path(dir.path()).unwrap(),
        &id,
        false,
    )
    .unwrap();
    assert_eq!(
        count(&store),
        0,
        "disabling must remove every reference edge"
    );
    crate::reference_edges::apply_reference_edges(
        &mut store,
        Utf8Path::from_path(dir.path()).unwrap(),
        &id,
        true,
    )
    .unwrap();
    assert_eq!(count(&store), enabled, "re-enabling must be deterministic");
}

#[test]
fn python_import_backed_target_beats_same_package_guess() {
    let dir = repo(&[
        ("a/__init__.py", ""),
        ("b/__init__.py", ""),
        (
            "a/first.py",
            "class Service:\n    def run(self):\n        pass\n",
        ),
        (
            "b/other.py",
            "class Service:\n    def run(self):\n        pass\n",
        ),
        (
            "app.py",
            "from a.first import Service\n\n\ndef go(service: Service):\n    service.run()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    let run_edges: Vec<&str> = edges
        .iter()
        .filter(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::go"
                && edge.confidence_tier.as_deref() != Some("type_reference")
        })
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert_eq!(
        run_edges,
        vec!["a/first.py::method::Service.run"],
        "the imported declaration must win and no weak guess may replace it"
    );
}

#[test]
fn python_inherited_method_resolves_through_cross_file_base() {
    let dir = repo(&[
        ("base.py", "class Base:\n    def run(self):\n        pass\n"),
        (
            "app.py",
            "from base import Base\n\nclass Child(Base):\n    def go(self):\n        self.run()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::method::Child.go"
                && edge.target_qn == "base.py::method::Base.run"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "missing inherited target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_reexport_with_trailing_comment_resolves() {
    let dir = repo(&[
        ("pkg/__init__.py", ""),
        (
            "pkg/models/__init__.py",
            "from pkg.models.related import (  # isort:skip\n    ForeignKey,\n)\n",
        ),
        ("pkg/models/related.py", "class ForeignKey:\n    pass\n"),
        (
            "app.py",
            "from pkg import models\n\nclass E:\n    employer = models.ForeignKey()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::field::E.employer"
                && edge.target_qn == "pkg/models/related.py::class::ForeignKey"
        }),
        "commented re-export did not resolve: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_constructor_receiver_chain_resolves() {
    let dir = repo(&[
        (
            "lib.py",
            "class F:\n    def __init__(self, name):\n        pass\n\n    def asc(self):\n        pass\n",
        ),
        (
            "app.py",
            "from lib import F\n\ndef run():\n    F(\"x\").asc()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::run"
                && edge.target_qn == "lib.py::method::F.asc"
                && edge.confidence_tier.as_deref() == Some("python_method")
        }),
        "missing constructor chain target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_constructor_var_receiver_resolves_across_files() {
    let dir = repo(&[
        (
            "lib.py",
            "class Session:\n    def request(self):\n        pass\n",
        ),
        (
            "app.py",
            "from lib import Session\n\ndef run():\n    s = Session()\n    s.request()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::run"
                && edge.target_qn == "lib.py::method::Session.request"
        }),
        "missing typed receiver target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

fn go_edges(store: &Store, id: &str, path: &str) -> Vec<(String, String, String)> {
    store
        .edges_by_file_for_repo(id, path)
        .unwrap()
        .into_iter()
        .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
        .map(|edge| {
            (
                edge.source_qn,
                edge.target_qn,
                edge.confidence_tier.unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn ts_typed_receiver_resolves_cross_file_method() {
    let dir = repo(&[
        (
            "src/scene.ts",
            "export class Scene {\n  getSelectedElements() {\n    return [];\n  }\n}\n",
        ),
        (
            "src/editor.ts",
            "import { Scene } from './scene';\n\nexport class Editor {\n  private scene: Scene;\n\n  run() {\n    return this.scene.getSelectedElements();\n  }\n}\n\nexport function runWith(scene: Scene) {\n  return scene.getSelectedElements();\n}\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "src/editor.ts").unwrap();
    let sources: Vec<(&str, &str, Option<&str>)> = edges
        .iter()
        .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
        .map(|edge| {
            (
                edge.source_qn.as_str(),
                edge.target_qn.as_str(),
                edge.confidence_tier.as_deref(),
            )
        })
        .collect();
    for source in [
        "src/editor.ts::method::Editor.run",
        "src/editor.ts::fn::runWith",
    ] {
        assert!(
            sources.contains(&(
                source,
                "src/scene.ts::method::Scene.getSelectedElements",
                Some("ts_method")
            )),
            "typed TS receiver did not resolve for {source}: {sources:?}"
        );
    }
}

#[test]
fn ts_new_expression_resolves_cross_file_constructor() {
    let dir = repo(&[
        (
            "src/heap.ts",
            "export class BinaryHeap {\n  constructor() {}\n}\n",
        ),
        (
            "src/use.ts",
            "import { BinaryHeap } from './heap';\n\nexport function make() {\n  return new BinaryHeap();\n}\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "src/use.ts").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "src/use.ts::fn::make"
                && edge.target_qn == "src/heap.ts::method::BinaryHeap.<constructor>"
        }),
        "cross-file new-expression ctor missing: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn java_recursive_call_is_not_a_self_edge() {
    let dir = repo(&[(
        "src/p/Recursive.java",
        "package p;\n\nclass Recursive {\n  void run() { run(); }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Recursive.java")
        .unwrap();
    assert!(
        edges.iter().all(|edge| {
            !(edge.kind == atlas_core::EdgeKind::Calls && edge.source_qn == edge.target_qn)
        }),
        "self-loop call must be dropped: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn java_method_return_chain_resolves_same_file() {
    let dir = repo(&[(
        "src/p/Chain.java",
        "package p;\n\nclass Builder {\n  Builder setDaemon(boolean d) { return this; }\n  String build() { return \"\"; }\n}\n\nclass Holder {\n  String run() { return new Builder().setDaemon(true).build(); }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Chain.java")
        .unwrap();
    let targets: Vec<&str> = edges
        .iter()
        .filter(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "src/p/Chain.java::method::Holder.run"
        })
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert!(
        targets.contains(&"src/p/Chain.java::method::Builder.build")
            && targets.contains(&"src/p/Chain.java::method::Builder.setDaemon"),
        "method-return chain did not resolve: {targets:?}"
    );
}

#[test]
fn java_super_constructor_resolves_to_superclass() {
    let dir = repo(&[(
        "src/p/Child.java",
        "package p;\n\nclass Base {\n  Base(int x) {}\n}\n\nclass Child extends Base {\n  Child() { super(1); }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Child.java")
        .unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "src/p/Child.java::method::Child.<init>"
                && edge.target_qn == "src/p/Child.java::class::Base"
        }),
        "super() delegation did not target the superclass: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn java_qualified_this_resolves_outer_method() {
    let dir = repo(&[(
        "src/p/Outer.java",
        "package p;\n\nclass Outer {\n  void run() {}\n\n  class Inner {\n    void go() { Outer.this.run(); }\n  }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Outer.java")
        .unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "src/p/Outer.java::method::Outer.Inner.go"
                && edge.target_qn == "src/p/Outer.java::method::Outer.run"
        }),
        "qualified-this receiver did not resolve: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn java_nested_class_resolves_outer_static_method() {
    let dir = repo(&[(
        "src/p/Maps.java",
        "package p;\n\nclass Maps {\n  static Object snapshotFirstMatching() { return null; }\n\n  static class FilteredMap {\n    Object first() { return snapshotFirstMatching(); }\n  }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Maps.java")
        .unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "src/p/Maps.java::method::Maps.FilteredMap.first"
                && edge.target_qn == "src/p/Maps.java::method::Maps.snapshotFirstMatching"
        }),
        "owner-chain static did not resolve: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn))
            .collect::<Vec<_>>()
    );
}

#[test]
fn java_anonymous_body_attributes_to_enclosing_method_and_types_receiver() {
    let dir = repo(&[(
        "src/p/Holder.java",
        "package p;\n\nabstract class Base {\n  void call() {}\n}\n\nclass Holder {\n  void helper() {}\n\n  Base make() {\n    return new Base() {\n      void run() {\n        helper();\n        call();\n      }\n    };\n  }\n}\n",
    )]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store
        .edges_by_file_for_repo(&id, "src/p/Holder.java")
        .unwrap();
    let sources: Vec<(&str, &str)> = edges
        .iter()
        .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
        .map(|edge| (edge.source_qn.as_str(), edge.target_qn.as_str()))
        .collect();
    for expected in [
        (
            "src/p/Holder.java::method::Holder.make",
            "src/p/Holder.java::method::Holder.helper",
        ),
        (
            "src/p/Holder.java::method::Holder.make",
            "src/p/Holder.java::method::Base.call",
        ),
    ] {
        assert!(
            sources.contains(&expected),
            "missing anonymous-body edge {expected:?}: {sources:?}"
        );
    }
}

#[test]
fn go_cross_file_chain_resolves_through_typed_receivers() {
    let dir = repo(&[
        (
            "rest/client.go",
            "package rest\n\n\
                 type Interface interface {\n\tGet() *Request\n}\n\n\
                 type Request struct{}\n\
                 type Result struct{}\n\n\
                 func (r *Request) AbsPath(p string) *Request { return r }\n\
                 func (r *Request) Do() *Result { return &Result{} }\n\
                 func (r *Result) Raw() ([]byte, error) { return nil, nil }\n",
        ),
        (
            "discovery/discovery.go",
            "package discovery\n\n\
                 import \"probe/rest\"\n\n\
                 type Client struct { rest rest.Interface }\n\n\
                 func (d *Client) Download() {\n\
                 \td.rest.Get().AbsPath(\"/api\").Do().Raw()\n\
                 }\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = go_edges(&store, &id, "discovery/discovery.go");
    let targets: Vec<&str> = edges.iter().map(|edge| edge.1.as_str()).collect();
    // The interface hop resolves to a declaration; truth keys never score
    // interface method endpoints, so only concrete hops become edges.
    assert!(
        !targets.contains(&"rest/client.go::method::Interface.Get"),
        "interface declaration target emitted: {edges:?}"
    );
    for expected in [
        "rest/client.go::method::Request.AbsPath",
        "rest/client.go::method::Request.Do",
        "rest/client.go::method::Result.Raw",
    ] {
        assert!(targets.contains(&expected), "missing {expected}: {edges:?}");
        let tier = &edges
            .iter()
            .find(|edge| edge.1 == expected)
            .expect("resolved edge")
            .2;
        assert_eq!(tier, "go_method", "tier for {expected}: {edges:?}");
    }
    assert!(
        edges.iter().all(|edge| !edge.1.contains('(')),
        "raw expression target survived: {edges:?}"
    );
}

#[test]
fn go_unknown_receiver_attribute_is_not_guessed() {
    let dir = repo(&[
        (
            "util/node.go",
            "package util\n\ntype Node struct{}\n\nfunc (n *Node) Append() {}\n",
        ),
        (
            "apply/config.go",
            "package apply\n\nfunc Run() {\n\tx.Append()\n}\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = go_edges(&store, &id, "apply/config.go");
    assert!(
        edges.iter().all(|edge| !edge.1.starts_with("util/node.go")),
        "cross-package guess survived: {edges:?}"
    );
    assert!(
        edges.iter().all(|edge| !edge.1.contains("Append")),
        "untyped attribute guess survived: {edges:?}"
    );
}

#[test]
fn go_assigned_constructor_local_resolves_method() {
    let dir = repo(&[
        (
            "pkg/heap.go",
            "package pkg\n\ntype Heap struct{}\n\nfunc New() *Heap { return &Heap{} }\n\nfunc (h *Heap) Pop() {}\n",
        ),
        (
            "pkg/use.go",
            "package pkg\n\nfunc Run() {\n\th := New()\n\th.Pop()\n}\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = go_edges(&store, &id, "pkg/use.go");
    assert!(
        edges
            .iter()
            .any(|edge| edge.1 == "pkg/heap.go::method::Heap.Pop"),
        "constructor local did not propagate: {edges:?}"
    );
}

#[test]
fn go_same_directory_bare_call_still_resolves() {
    let dir = repo(&[
        ("pkg/a.go", "package pkg\n\nfunc Helper() {}\n"),
        ("pkg/b.go", "package pkg\n\nfunc Run() {\n\tHelper()\n}\n"),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = go_edges(&store, &id, "pkg/b.go");
    assert!(
        edges.iter().any(|edge| edge.1 == "pkg/a.go::fn::Helper"),
        "same-package bare call lost: {edges:?}"
    );
}

#[test]
fn python_constructor_resolves_through_package_reexport() {
    let dir = repo(&[
        ("pkg/__init__.py", "from .impl import Thing\n"),
        ("pkg/impl.py", "class Thing:\n    pass\n"),
        (
            "app.py",
            "from pkg import Thing\n\ndef make():\n    return Thing()\n",
        ),
    ]);
    let store = build(&dir);
    let id = atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap());
    let edges = store.edges_by_file_for_repo(&id, "app.py").unwrap();
    assert!(
        edges.iter().any(|edge| {
            edge.kind == atlas_core::EdgeKind::Calls
                && edge.source_qn == "app.py::fn::make"
                && edge.target_qn == "pkg/impl.py::class::Thing"
        }),
        "missing re-exported constructor target: {:?}",
        edges
            .iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .map(|edge| (&edge.source_qn, &edge.target_qn, &edge.confidence_tier))
            .collect::<Vec<_>>()
    );
}
