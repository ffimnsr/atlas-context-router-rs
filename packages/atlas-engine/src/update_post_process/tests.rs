use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::build::{BuildOptions, build_graph};
use crate::config::BuildRunBudget;
use crate::update::{UpdateOptions, UpdateTarget, update_graph};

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

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, content).unwrap();
}

type NodeKey = (String, String, String);
type EdgeKey = (String, String, String, String, Option<String>);

fn normalized_graph(db_path: &Path, repo_id: &str) -> (Vec<NodeKey>, Vec<EdgeKey>) {
    let store = Store::open(db_path.to_str().unwrap()).unwrap();
    let mut nodes: Vec<NodeKey> = store
        .all_nodes_by_file_for_repo(repo_id)
        .unwrap()
        .into_values()
        .flatten()
        .filter(|node| !node.file_path.starts_with(".atlas/synthetic/"))
        .map(|node| {
            (
                node.file_path,
                node.kind.as_str().to_owned(),
                node.qualified_name,
            )
        })
        .collect();
    nodes.sort();

    let mut edges: Vec<EdgeKey> = store
        .all_edges_by_file_for_repo(repo_id)
        .unwrap()
        .into_values()
        .flatten()
        .filter(|edge| !edge.file_path.starts_with(".atlas/synthetic/"))
        .map(|edge| {
            (
                edge.file_path,
                edge.kind.as_str().to_owned(),
                edge.source_qn,
                edge.target_qn,
                edge.confidence_tier,
            )
        })
        .collect();
    edges.sort();

    (nodes, edges)
}

fn assert_incremental_matches_fresh_build(repo_root: &Path, incremental_db: &Path, label: &str) {
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh_db = fresh_dir.path().join("fresh.db");
    let utf8_root = Utf8Path::from_path(repo_root).unwrap();
    let repo_id = atlas_repo::stable_repo_id(utf8_root);

    build_graph(
        utf8_root,
        fresh_db.to_str().unwrap(),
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

    let (inc_nodes, inc_edges) = normalized_graph(incremental_db, &repo_id);
    let (fresh_nodes, fresh_edges) = normalized_graph(&fresh_db, &repo_id);

    assert_eq!(inc_nodes, fresh_nodes, "{label}: node parity mismatch");
    assert_eq!(inc_edges, fresh_edges, "{label}: edge parity mismatch");
}

fn run_update(repo_root: &Path, db_path: &Path) {
    update_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        db_path.to_str().unwrap(),
        &UpdateOptions {
            fail_fast: true,
            dry_run: false,
            batch_size: 16,
            target: UpdateTarget::WorkingTree,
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
}

#[test]
fn incremental_post_process_matches_full_build_across_add_modify_rename_delete() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path();
    let db_dir = tempfile::tempdir().unwrap();
    let inc_db = db_dir.path().join("inc.db");

    git(repo_root, &["init", "--quiet"]);
    write_file(
        repo_root,
        "base.py",
        "class BaseWidget:\n    def run(self):\n        return 1\n",
    );
    write_file(
        repo_root,
        "child.py",
        "from base import BaseWidget\n\nclass ChildWidget(BaseWidget):\n    def work(self):\n        return self.run()\n",
    );
    write_file(
        repo_root,
        "types.ts",
        "export interface Vector { x: number; y: number; }\n",
    );
    write_file(
        repo_root,
        "math.ts",
        "import { Vector } from './types';\nexport function scaleVector(v: Vector): Vector { return v; }\n",
    );
    write_file(
        repo_root,
        "docs/guide.md",
        "# Overview\n\nUses `BaseWidget` and `ChildWidget`.\n\n# Math\n\nCalls `scaleVector`.\n",
    );
    git(repo_root, &["add", "."]);
    git(repo_root, &["commit", "--quiet", "-m", "initial"]);

    build_graph(
        Utf8Path::from_path(repo_root).unwrap(),
        inc_db.to_str().unwrap(),
        &BuildOptions::default(),
    )
    .unwrap();
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "initial build");

    // 1. Body-only code edit (scoped fast path, no symbol inventory change).
    write_file(
        repo_root,
        "base.py",
        "class BaseWidget:\n    def run(self):\n        return 42\n",
    );
    git(repo_root, &["add", "base.py"]);
    git(repo_root, &["commit", "--quiet", "-m", "body-only edit"]);
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "body-only code edit");

    // 2. Markdown-only edit (scoped doc_mentions refresh, skips code passes).
    write_file(
        repo_root,
        "docs/guide.md",
        "# Overview\n\nUses `BaseWidget` only.\n\n# Math\n\nNo mentions here.\n",
    );
    git(repo_root, &["add", "docs/guide.md"]);
    git(
        repo_root,
        &["commit", "--quiet", "-m", "markdown-only edit"],
    );
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "markdown-only edit");

    // 3. Add new code file and new markdown file.
    write_file(
        repo_root,
        "extra.py",
        "from base import BaseWidget\n\nclass ExtraWidget(BaseWidget):\n    pass\n",
    );
    write_file(
        repo_root,
        "docs/extra.md",
        "# Extra\n\nDocuments `ExtraWidget` and `Vector`.\n",
    );
    git(repo_root, &["add", "extra.py", "docs/extra.md"]);
    git(
        repo_root,
        &["commit", "--quiet", "-m", "add code and markdown"],
    );
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "add code and markdown");

    // 4. Modify symbol inventory & heritage & type reference.
    write_file(
        repo_root,
        "types.ts",
        "export interface Vector { x: number; y: number; }\nexport interface Matrix { rows: number; }\n",
    );
    write_file(
        repo_root,
        "math.ts",
        "import { Vector, Matrix } from './types';\nexport function scaleVector(v: Vector, m: Matrix): Vector { return v; }\n",
    );
    git(repo_root, &["add", "types.ts", "math.ts"]);
    git(
        repo_root,
        &["commit", "--quiet", "-m", "modify types and refs"],
    );
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "modify types and refs");

    // 5a. Stable content-unchanged rename: preserves node QNs while refreshing
    // file-scoped post-process edges for the renamed paths.
    git(repo_root, &["mv", "extra.py", "extra_stable.py"]);
    git(repo_root, &["mv", "docs/extra.md", "docs/extra_stable.md"]);
    git(repo_root, &["commit", "--quiet", "-m", "stable rename"]);
    run_update(repo_root, &inc_db);
    {
        let utf8_root = Utf8Path::from_path(repo_root).unwrap();
        let repo_id = atlas_repo::stable_repo_id(utf8_root);
        let store = Store::open(inc_db.to_str().unwrap()).unwrap();
        let stable_py_edges = store
            .edges_by_file_for_repo(&repo_id, "extra_stable.py")
            .unwrap();
        assert!(
            stable_py_edges
                .iter()
                .any(|e| e.confidence_tier.as_deref() == Some("heritage_import")),
            "stable renamed code file must keep heritage_import edge"
        );
        let stable_md_edges = store
            .edges_by_file_for_repo(&repo_id, "docs/extra_stable.md")
            .unwrap();
        assert!(
            stable_md_edges
                .iter()
                .any(|e| e.confidence_tier.as_deref() == Some("markdown_mention")),
            "stable renamed markdown file must keep markdown_mention edge"
        );
    }

    // 5b. Modified rename (re-parsed at new path): exact parity with fresh build.
    git(repo_root, &["mv", "extra_stable.py", "extra_renamed.py"]);
    write_file(
        repo_root,
        "extra_renamed.py",
        "from base import BaseWidget\n\nclass ExtraWidget(BaseWidget):\n    def ping(self):\n        return 1\n",
    );
    git(
        repo_root,
        &["mv", "docs/extra_stable.md", "docs/extra_renamed.md"],
    );
    write_file(
        repo_root,
        "docs/extra_renamed.md",
        "# Extra Renamed\n\nDocuments `ExtraWidget` and `Vector` in `types.ts`.\n",
    );
    git(repo_root, &["add", "-A"]);
    git(repo_root, &["commit", "--quiet", "-m", "modified rename"]);
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "modified rename code and markdown");

    // 6a. Delete a code file and a markdown file (full node & edge parity).
    git(
        repo_root,
        &["rm", "--quiet", "extra_renamed.py", "docs/extra_renamed.md"],
    );
    git(
        repo_root,
        &["commit", "--quiet", "-m", "delete leaf code and markdown"],
    );
    run_update(repo_root, &inc_db);
    assert_incremental_matches_fresh_build(repo_root, &inc_db, "delete leaf code and markdown");

    // 6b. Delete an imported base module: all derived edges (`import_*`,
    // `heritage_*`, `type_reference`, `markdown_mention*`) must match a fresh build.
    git(repo_root, &["rm", "--quiet", "base.py"]);
    git(
        repo_root,
        &["commit", "--quiet", "-m", "delete imported base module"],
    );
    run_update(repo_root, &inc_db);
    {
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_db = fresh_dir.path().join("fresh_after_base_del.db");
        let utf8_root = Utf8Path::from_path(repo_root).unwrap();
        let repo_id = atlas_repo::stable_repo_id(utf8_root);
        build_graph(
            utf8_root,
            fresh_db.to_str().unwrap(),
            &BuildOptions::default(),
        )
        .unwrap();
        let is_derived = |tier: &Option<String>| {
            tier.as_deref().is_some_and(|t| {
                t.starts_with("import_")
                    || t.starts_with("heritage_")
                    || t == "type_reference"
                    || t.starts_with("markdown_mention")
            })
        };
        let (inc_nodes, inc_edges) = normalized_graph(&inc_db, &repo_id);
        let (fresh_nodes, fresh_edges) = normalized_graph(&fresh_db, &repo_id);
        assert_eq!(
            inc_nodes, fresh_nodes,
            "delete base.py: node parity mismatch"
        );
        let inc_derived: Vec<_> = inc_edges.into_iter().filter(|e| is_derived(&e.4)).collect();
        let fresh_derived: Vec<_> = fresh_edges
            .into_iter()
            .filter(|e| is_derived(&e.4))
            .collect();
        assert_eq!(
            inc_derived, fresh_derived,
            "delete base.py: derived-edge parity mismatch"
        );
    }
}
