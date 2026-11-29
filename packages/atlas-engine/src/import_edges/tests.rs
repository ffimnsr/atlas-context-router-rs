use super::*;
use crate::build::{BuildOptions, build_graph};
use crate::config::BuildRunBudget;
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

fn build(dir: &TempDir) -> (atlas_store_sqlite::Store, crate::BuildSummary) {
    let db = dir.path().join("worldtree.db");
    let summary = build_graph(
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
    let store = atlas_store_sqlite::Store::open(db.to_str().unwrap()).unwrap();
    (store, summary)
}

fn import_edges(store: &atlas_store_sqlite::Store, repo_id: &str, path: &str) -> Vec<Edge> {
    store
        .edges_by_file_for_repo(repo_id, path)
        .unwrap()
        .into_iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .collect()
}

fn repo_id(dir: &TempDir) -> String {
    atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap())
}

#[test]
fn python_import_resolves_file_and_symbol_through_reexport() {
    let dir = repo(&[
        ("main.py", "from pkg import Greeter\n\nGreeter()\n"),
        ("pkg/__init__.py", "from pkg.impl import Greeter\n"),
        ("pkg/impl.py", "class Greeter:\n    pass\n"),
    ]);
    let (store, summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.py");
    let targets: Vec<(&str, Option<&str>)> = edges
        .iter()
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    assert!(
        targets.contains(&("pkg/__init__.py", Some("import_file"))),
        "missing file edge: {targets:?}"
    );
    assert!(
        targets.contains(&("pkg/impl.py::class::Greeter", Some("import_symbol"))),
        "missing re-exported symbol edge: {targets:?}"
    );
    assert!(summary.imports.resolved_symbols >= 1);
}

#[test]
fn typescript_import_resolves_symbol() {
    let dir = repo(&[
        ("a.ts", "export function f(): number { return 1; }\n"),
        (
            "b.ts",
            "import { f } from './a';\nexport function g(): number { return f(); }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "b.ts");
    assert!(
        edges.iter().any(|edge| {
            edge.target_qn == "a.ts::fn::f"
                && edge.confidence_tier.as_deref() == Some("import_symbol")
        }),
        "missing TS symbol import: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn typescript_local_export_alias_resolves_symbol() {
    let dir = repo(&[
        (
            "a.ts",
            "function renderApp(): number { return 1; }\nexport { renderApp as render };\n",
        ),
        (
            "b.ts",
            "import { render } from './a';\nexport function g(): number { return render(); }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "b.ts");
    assert!(
        edges.iter().any(|edge| {
            edge.target_qn == "a.ts::fn::renderApp"
                && edge.confidence_tier.as_deref() == Some("import_symbol")
        }),
        "missing local-alias import: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn javascript_import_resolves_symbol() {
    let dir = repo(&[
        ("a.js", "export function f() { return 1; }\n"),
        (
            "b.js",
            "import { f } from './a.js';\nexport function g() { return f(); }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "b.js");
    assert!(
        edges.iter().any(|edge| {
            edge.target_qn == "a.js::fn::f"
                && edge.confidence_tier.as_deref() == Some("import_symbol")
        }),
        "missing JS symbol import: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn typescript_wildcard_barrel_resolves_definition() {
    let dir = repo(&[
        ("a.ts", "export function f(): number { return 1; }\n"),
        ("b.ts", "export function g(): number { return 2; }\n"),
        ("barrel.ts", "export * from './a';\nexport * from './b';\n"),
        (
            "main.ts",
            "import { f, g } from './barrel';\nexport const n = f() + g();\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.ts");
    let targets: Vec<(&str, Option<&str>)> = edges
        .iter()
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    assert!(
        targets.contains(&("a.ts::fn::f", Some("import_symbol"))),
        "wildcard barrel must resolve the definition: {targets:?}"
    );
    assert!(
        targets.contains(&("b.ts::fn::g", Some("import_symbol"))),
        "every barrel branch must be followed: {targets:?}"
    );
    assert!(
        targets.contains(&("barrel.ts", Some("import_file"))),
        "barrel file edge must be emitted: {targets:?}"
    );
}

#[test]
fn typescript_dotted_basename_resolves_extension() {
    let dir = repo(&[
        (
            "constants/upload-batch.constants.ts",
            "export const UPLOAD_BATCH_CONFIG = 3;\n",
        ),
        (
            "utils/batch-files.ts",
            "import { UPLOAD_BATCH_CONFIG } from '../constants/upload-batch.constants';\nexport const n = UPLOAD_BATCH_CONFIG;\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "utils/batch-files.ts");
    let targets: Vec<(&str, Option<&str>)> = edges
        .iter()
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    assert!(
        targets.contains(&("constants/upload-batch.constants.ts", Some("import_file"))),
        "dotted basename must resolve: {targets:?}"
    );
}

#[test]
fn method_with_same_name_does_not_block_import_resolution() {
    let dir = repo(&[
        (
            "a.ts",
            "export function getLineWidth(): number { return 1; }\nexport class Provider { getLineWidth(): number { return 2; } }\n",
        ),
        (
            "main.ts",
            "import { getLineWidth } from './a';\nexport const n = getLineWidth();\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.ts");
    assert!(
        edges.iter().any(|edge| {
            edge.target_qn == "a.ts::fn::getLineWidth"
                && edge.confidence_tier.as_deref() == Some("import_symbol")
        }),
        "module function must win over an unimportable method: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn default_import_resolves_exported_function() {
    let dir = repo(&[
        (
            "a.ts",
            "const Spinner = () => 1;\nexport default Spinner;\n",
        ),
        (
            "main.ts",
            "import Widget from './a';\nexport const n = Widget();\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.ts");
    assert!(
        edges.iter().any(|edge| {
            edge.target_qn == "a.ts::fn::Spinner"
                && edge.confidence_tier.as_deref() == Some("import_symbol")
        }),
        "default import must resolve by recorded default export: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn duplicate_export_from_blocks_merge_bindings() {
    let dir = repo(&[
        (
            "a.ts",
            "export function f(): number { return 1; }\nexport function g(): number { return 2; }\n",
        ),
        (
            "barrel.ts",
            "export { f } from './a';\nexport { g } from './a';\n",
        ),
        (
            "main.ts",
            "import { f, g } from './barrel';\nexport const n = f() + g();\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.ts");
    let targets: Vec<&str> = edges.iter().map(|e| e.target_qn.as_str()).collect();
    assert!(targets.contains(&"a.ts::fn::f"), "{targets:?}");
    assert!(targets.contains(&"a.ts::fn::g"), "{targets:?}");
}

#[test]
fn java_import_resolves_package_class() {
    let dir = repo(&[
        (
            "src/com/acme/Base.java",
            "package com.acme;\npublic class Base {}\n",
        ),
        (
            "src/com/acme/App.java",
            "package com.acme;\nimport com.acme.Base;\nclass App { Base b; }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "src/com/acme/App.java");
    let targets: Vec<(&str, Option<&str>)> = edges
        .iter()
        .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
        .collect();
    assert!(
        targets.contains(&("src/com/acme/Base.java::class::Base", Some("import_symbol"))),
        "missing Java symbol import: {targets:?}"
    );
    assert!(
        !targets.iter().any(|(_, tier)| *tier == Some("import_file")),
        "Java imports must not emit file-level edges: {targets:?}"
    );
}

#[test]
fn java_import_ignores_annotation_pseudo_nodes() {
    let dir = repo(&[
        (
            "src/com/acme/GwtCompatible.java",
            "package com.acme;\n@GwtCompatible\npublic @interface GwtCompatible {}\n",
        ),
        (
            "src/com/acme/User.java",
            "package com.acme;\nimport com.acme.GwtCompatible;\n@GwtCompatible\nclass User {}\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "src/com/acme/User.java");
    let symbol_targets: Vec<&str> = edges
        .iter()
        .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert_eq!(
        symbol_targets,
        vec!["src/com/acme/GwtCompatible.java::annotation_type::GwtCompatible"],
        "annotation marker must not shadow the type"
    );
}

#[test]
fn java_import_does_not_bind_jdk_packages_by_basename() {
    let dir = repo(&[
        (
            "src/com/acme/base/Objects.java",
            "package com.acme.base;\npublic class Objects { public static Object requireNonNull(Object o) { return o; } }\n",
        ),
        (
            "src/com/acme/base/Function.java",
            "package com.acme.base;\npublic interface Function {}\n",
        ),
        (
            "src/com/acme/Use.java",
            "package com.acme;\nimport static java.util.Objects.requireNonNull;\nimport java.util.function.Function;\nclass Use { Object o = requireNonNull(\"x\"); Function f; }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "src/com/acme/Use.java");
    let targets: Vec<&str> = edges
        .iter()
        .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert!(
        targets.is_empty(),
        "JDK imports must not bind repo basenames: {targets:?}"
    );
}

#[test]
fn java_wildcard_and_missing_imports_emit_no_edges() {
    let dir = repo(&[(
        "src/com/acme/App.java",
        "package com.acme;\nimport com.acme.*;\nimport com.nope.Missing;\nclass App {}\n",
    )]);
    let (store, summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "src/com/acme/App.java");
    assert!(
        edges
            .iter()
            .all(|edge| { edge.confidence_tier.as_deref() != Some("import_symbol") }),
        "wildcard/missing imports must not guess: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
    assert!(summary.imports.unresolved_bindings >= 1);
}

#[test]
fn java_static_and_nested_imports_resolve_symbols() {
    let dir = repo(&[
        (
            "src/com/acme/Base.java",
            "package com.acme;\npublic class Base { public static final int VALUE = 1; public static class Inner {} }\n",
        ),
        (
            "src/com/acme/App.java",
            "package com.acme;\nimport static com.acme.Base.VALUE;\nimport com.acme.Base.Inner;\nclass App { Inner inner; int v = VALUE; }\n",
        ),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "src/com/acme/App.java");
    let symbol_targets: Vec<&str> = edges
        .iter()
        .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
        .map(|edge| edge.target_qn.as_str())
        .collect();
    assert!(
        symbol_targets.contains(&"src/com/acme/Base.java::class::Base.Inner"),
        "nested import must resolve the nested type: {symbol_targets:?}"
    );
    assert!(
        symbol_targets.contains(&"src/com/acme/Base.java::class::Base"),
        "static import must resolve the owner type: {symbol_targets:?}"
    );
    assert!(
        edges
            .iter()
            .all(|edge| edge.target_qn != "src/com/acme/App.java::import::java:1"),
        "scaffolding import edge must be replaced: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn go_package_import_emits_no_file_edges() {
    // Go keys model no file-to-file import edges; import bindings still
    // drive call resolution, so the scaffolding must stay and no
    // `import_file` projection may exist.
    let dir = repo(&[
        ("go.mod", "module example.com/m\n\ngo 1.22\n"),
        (
            "main.go",
            "package main\n\nimport \"example.com/m/pkg\"\n\nfunc main() { pkg.F() }\n",
        ),
        ("pkg/f.go", "package pkg\n\nfunc F() {}\n"),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.go");
    assert!(
        !edges
            .iter()
            .any(|edge| edge.confidence_tier.as_deref() == Some("import_file")),
        "unexpected Go file import: {:?}",
        edges
            .iter()
            .map(|e| (&e.target_qn, &e.confidence_tier))
            .collect::<Vec<_>>()
    );
}

#[test]
fn wildcard_import_emits_no_symbol_edge() {
    let dir = repo(&[
        ("main.py", "from pkg import *\n"),
        ("pkg/__init__.py", "class Thing:\n    pass\n"),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.py");
    assert!(
        !edges
            .iter()
            .any(|edge| { edge.confidence_tier.as_deref() == Some("import_symbol") })
    );
}

#[test]
fn ambiguous_symbol_emits_no_symbol_edge() {
    let dir = repo(&[
        ("main.py", "from pkg import X\n"),
        ("pkg.py", "class X:\n    pass\n"),
        ("pkg/__init__.py", "class X:\n    pass\n"),
    ]);
    let (store, _summary) = build(&dir);
    let id = repo_id(&dir);
    let edges = import_edges(&store, &id, "main.py");
    assert!(
        !edges
            .iter()
            .any(|edge| { edge.confidence_tier.as_deref() == Some("import_symbol") })
    );
}

#[test]
fn repeated_build_is_idempotent_and_deterministic() {
    let dir = repo(&[
        ("main.py", "from pkg import Greeter\n"),
        ("pkg/__init__.py", "from pkg.impl import Greeter\n"),
        ("pkg/impl.py", "class Greeter:\n    pass\n"),
    ]);
    let (store, first) = build(&dir);
    let id = repo_id(&dir);
    let first_edges: Vec<(String, String)> = import_edges(&store, &id, "main.py")
        .into_iter()
        .map(|edge| (edge.target_qn, edge.confidence_tier.unwrap_or_default()))
        .collect();
    drop(store);
    let (store, second) = build(&dir);
    let second_edges: Vec<(String, String)> = import_edges(&store, &id, "main.py")
        .into_iter()
        .map(|edge| (edge.target_qn, edge.confidence_tier.unwrap_or_default()))
        .collect();
    assert_eq!(first_edges, second_edges);
    assert_eq!(first.imports.resolved_files, second.imports.resolved_files);
    assert_eq!(
        first.imports.resolved_symbols,
        second.imports.resolved_symbols
    );
}
