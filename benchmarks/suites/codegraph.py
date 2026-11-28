"""Code-graph accuracy suite (codegraph-bench B1 style): edge P/R/F1
against SCIP-derived truth keys.

Consumes the answer-key layout published by pipeshub-ai/codegraph-bench
(`truth/<repo>/edges.jsonl` + `files.jsonl` + `shadowed.json`, from release
``data-v1`` or their ``bench/make_truth.sh``), builds an Atlas graph for the
matching checkout, and scores normalized edge sets:

- CALLS                 <-> atlas ``calls``
- INHERITS/IMPLEMENTS/EXTENDS (one heritage group) <-> ``implements``+``extends``
- IMPORTS (file->symbol) and IMPORTS_FROM (file->file) <-> ``imports``,
  split by whether the atlas import target resolves to a symbol or a file.

Conventions follow docs/answer-key.md: endpoint identity is
``(path, name)``; a kind difference is reported on its own and is not counted
as a missed edge; shadowed names are dropped on both sides; tests can be
excluded with ``--exclude-tests``.

``--export-atlas-edges`` writes the Atlas edge dump in the codegraph-bench
common format so it can be dropped into their harness as an adapter output.
"""

from __future__ import annotations

import sys
from pathlib import Path as _Path

if __package__ in (None, ""):
    # Standalone invocation: make `lib` importable from benchmarks root.
    sys.path.insert(0, str(_Path(__file__).resolve().parent.parent))

import argparse
import json
import re
from pathlib import Path
from typing import Any

from lib import metrics
from lib.atlas_cli import AtlasCli
from lib import atlas_db

TEST_PATH_RE = re.compile(
    r"(^|/)(tests?|spec|__tests__)(/|$)|(^|/)(test_|_test\b)|(\btest\.py$|_spec\.(ts|js)$)")
HERITAGE_TRUTH = {"INHERITS", "IMPLEMENTS", "EXTENDS"}
HERITAGE_ATLAS = {"implements", "extends"}
TRUTH_KIND_TO_ATLAS = {
    "function": "function", "method": "method", "class": "class",
    "interface": "interface", "struct": "struct", "trait": "trait",
    "enum": "enum", "field": "variable",
    # "module" endpoints never appear as symbol endpoints in the key;
    # "type_alias" has no Atlas kind: skipped and reported.
}


# ---------------------------------------------------------------------------
# Truth loading
# ---------------------------------------------------------------------------

def parse_truth_endpoint(endpoint: str) -> dict[str, Any] | None:
    """``path`` or ``path::kind:A.B.c`` -> normalized endpoint dict."""
    if "::" not in endpoint:
        return {"type": "file", "path": endpoint}
    path, _, tail = endpoint.partition("::")
    kind, _, dotted = tail.partition(":")
    name = dotted.rsplit(".", 1)[-1]
    return {"type": "symbol", "path": path, "kind": kind.lower(),
            "dotted": dotted, "name": name}


_REPEAT_SUFFIX = re.compile(r"#\d+(?=\.|$)")


def normalize_tail(path: str, tail: str) -> str:
    """Mirror the official scorer's endpoint normalization.

    Repeated-definition suffixes are dropped; a Java constructor written as
    ``C.C`` becomes ``C.<init>`` so it matches SCIP's naming.
    """
    tail = _REPEAT_SUFFIX.sub("", tail)
    if path.endswith(".java"):
        parts = tail.split(".")
        if len(parts) >= 2 and parts[-1] == parts[-2]:
            tail = ".".join(parts[:-1] + ["<init>"])
    return tail


def is_test_path(path: str) -> bool:
    return bool(TEST_PATH_RE.search(path))


def load_truth(truth_dir: str) -> dict[str, Any]:
    root = Path(truth_dir)
    edges = []
    with open(root / "edges.jsonl") as handle:
        for line in handle:
            line = line.strip()
            if line:
                edges.append(json.loads(line))
    shadowed: list[str] = []
    shadow_path = root / "shadowed.json"
    if shadow_path.exists():
        shadowed = json.loads(shadow_path.read_text())
    files: list[str] = []
    files_path = root / "files.jsonl"
    if files_path.exists():
        with open(files_path) as handle:
            files = [json.loads(line)["path"] for line in handle if line.strip()]
    return {"edges": edges, "shadowed": set(shadowed), "files": files}


def truth_group(rel: str) -> str | None:
    if rel == "CALLS":
        return "calls"
    if rel in HERITAGE_TRUTH:
        return "heritage"
    if rel == "IMPORTS":
        return "imports_symbol"
    if rel == "IMPORTS_FROM":
        return "imports_file"
    return None  # RE_EXPORTS / EXPORTS / OVERRIDES: not in the B1 headline


# ---------------------------------------------------------------------------
# Atlas side normalization
# ---------------------------------------------------------------------------

def atlas_edges(snapshot: atlas_db.GraphSnapshot,
                exclude_tests: bool,
                keyed_files: set[str] | None = None) -> dict[str, Any]:
    """Grouped normalized atlas edges: group -> {(src_path, src_name, ...)}.

    Symbol endpoints are matched by (path, name); file endpoints carry
    name=None. Unresolvable endpoints are dropped and counted. Also builds
    a (path, name) -> kinds index for the kind-mismatch diagnostic.
    """
    nodes = snapshot.node_by_qn()
    unresolved = 0
    import_node_targets = 0
    groups: dict[str, set[tuple[str, str | None, str, str | None]]] = {
        "calls": set(), "heritage": set(), "imports_symbol": set(),
        "imports_file": set(),
    }
    kinds: dict[tuple[str, str | None], set[str]] = {}
    for node in snapshot.nodes:
        if node["kind"] != "file":
            kinds.setdefault((node["file_path"], node["name"]), set()).add(
                node["kind"])
    for edge in snapshot.edges:
        kind = edge["kind"]
        src = nodes.get(edge["source_qualified"])
        dst = nodes.get(edge["target_qualified"])
        if src is None or dst is None:
            unresolved += 1
            continue
        if exclude_tests and (
                _node_is_test(src) or _node_is_test(dst)):
            continue
        # The official scorer only counts predictions whose source file is in
        # the answer key. Without this, indexing extra files (tests, generated
        # trees) manufactures false positives the key never asked about.
        if keyed_files is not None and src["file_path"] not in keyed_files:
            continue
        if kind == "calls":
            group = "calls"
        elif kind in HERITAGE_ATLAS:
            group = "heritage"
        elif kind == "imports":
            if dst["kind"] == "import":
                # Import scaffolding nodes are not comparable to the truth
                # key's file/symbol endpoints; never charged as a miss.
                import_node_targets += 1
                continue
            group = ("imports_file" if dst["kind"] == "file"
                     else "imports_symbol")
        else:
            continue
        src_key = _endpoint_key(src)
        dst_key = _endpoint_key(dst)
        groups[group].add((src_key[0], src_key[1], dst_key[0], dst_key[1]))
    return {"groups": groups, "unresolved_endpoints": unresolved,
            "import_node_targets": import_node_targets, "kinds": kinds}


def _endpoint_key(node: dict[str, Any]) -> tuple[str, str | None]:
    if node["kind"] == "file":
        return (node["file_path"], None)
    tail = node["qualified_name"].partition("::")[2].partition("::")[2]
    if not tail:
        tail = node["name"]
    return (node["file_path"], normalize_tail(node["file_path"], tail))


def _node_is_test(node: dict[str, Any]) -> bool:
    if node.get("is_test"):
        return True
    return is_test_path(node["file_path"])


# ---------------------------------------------------------------------------
# Scoring
# ---------------------------------------------------------------------------

def score(truth: dict[str, Any], atlas: dict[str, Any],
          exclude_tests: bool) -> dict[str, Any]:
    shadowed = truth["shadowed"]
    truth_groups: dict[str, set[tuple[str, str | None, str, str | None]]] = {
        "calls": set(), "heritage": set(), "imports_symbol": set(),
        "imports_file": set(),
    }
    skipped_unmapped: list[str] = []
    kind_mismatch = 0
    atlas_kinds: dict[tuple[str, str | None], set[str]] = atlas["kinds"]

    for edge in truth["edges"]:
        group = truth_group(edge["rel"])
        if group is None:
            continue
        src = parse_truth_endpoint(edge["from"])
        dst = parse_truth_endpoint(edge["to"])
        if src is None or dst is None:
            continue
        if exclude_tests and (is_test_path(src["path"]) or is_test_path(dst["path"])):
            continue
        if _shadowed(src, shadowed) or _shadowed(dst, shadowed):
            continue
        key = _truth_key(src, dst)
        if key is None:
            skipped_unmapped.append(edge["rel"] + ":" + edge["to"])
            continue
        truth_groups[group].add(key)
        # Kind mismatch diagnostic: same (path,name) present in atlas with a
        # different canonical kind. Reported, never counted as a miss.
        for endpoint in (src, dst):
            if endpoint["type"] == "symbol":
                expected = TRUTH_KIND_TO_ATLAS.get(endpoint["kind"])
                if expected is None:
                    continue
                actual = atlas_kinds.get((endpoint["path"], endpoint["name"]))
                if actual and expected not in actual:
                    kind_mismatch += 1

    per_group = {}
    all_pred: set[tuple[str, str | None, str, str | None]] = set()
    all_truth: set[tuple[str, str | None, str, str | None]] = set()
    for group, truth_set in truth_groups.items():
        pred = {key for key in atlas["groups"][group]
                if not _key_shadowed(key, shadowed)}
        per_group[group] = metrics.prf(pred, truth_set)
        all_pred |= pred
        all_truth |= truth_set
    overall = metrics.prf(all_pred, all_truth)
    return {
        "per_relation": per_group,
        "overall": overall,
        "kind_mismatch_endpoints": kind_mismatch,
        "unmapped_truth_endpoints": len(skipped_unmapped),
        "unmapped_examples": skipped_unmapped[:10],
        "atlas_unresolved_endpoints": atlas["unresolved_endpoints"],
        "atlas_import_node_targets_skipped": atlas["import_node_targets"],
    }


def _truth_key(src: dict[str, Any], dst: dict[str, Any]):
    if src["type"] == "symbol" and src["kind"] not in TRUTH_KIND_TO_ATLAS:
        return None
    if dst["type"] == "symbol" and dst["kind"] not in TRUTH_KIND_TO_ATLAS:
        return None
    src_name = (normalize_tail(src["path"], src["dotted"])
                if src["type"] == "symbol" else None)
    dst_name = (normalize_tail(dst["path"], dst["dotted"])
                if dst["type"] == "symbol" else None)
    return (src["path"], src_name, dst["path"], dst_name)


def _shadowed(endpoint: dict[str, Any], shadowed: set[str]) -> bool:
    return endpoint["type"] == "symbol" and endpoint["name"] in shadowed


def _key_shadowed(key: tuple[str, str | None, str, str | None],
                  shadowed: set[str]) -> bool:
    """Drop predictions that touch a shadowed name, matching truth filtering."""
    if not shadowed:
        return False
    for name in (key[1], key[3]):
        if name and name.rsplit(".", 1)[-1] in shadowed:
            return True
    return False


# ---------------------------------------------------------------------------
# Export for the codegraph-bench harness
# ---------------------------------------------------------------------------

EXPORT_REL = {"calls": "CALLS", "implements": "INHERITS", "extends": "INHERITS"}


def export_edges(snapshot: atlas_db.GraphSnapshot, out_path: str) -> int:
    nodes = snapshot.node_by_qn()
    written = 0
    with open(out_path, "w") as handle:
        for edge in snapshot.edges:
            rel = EXPORT_REL.get(edge["kind"])
            if rel is None:
                continue
            src = nodes.get(edge["source_qualified"])
            dst = nodes.get(edge["target_qualified"])
            if src is None or dst is None:
                continue
            handle.write(json.dumps({
                "rel": rel,
                "from": _export_endpoint(src),
                "to": _export_endpoint(dst),
                "cat": "atlas",
                "note": "atlas-export",
            }) + "\n")
            written += 1
    return written


def _export_endpoint(node: dict[str, Any]) -> str:
    if node["kind"] == "file":
        return node["file_path"]
    return f"{node['file_path']}::{node['kind']}:{node['name']}"


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def run(ctx: dict[str, Any]) -> dict[str, Any]:
    repo = ctx.get("codegraph_repo", "")
    truth_dir = ctx.get("truth_dir", "")
    if not repo or not truth_dir:
        raise SystemExit(
            "codegraph suite needs --codegraph-repo and --truth-dir "
            "(truth dir = codegraph-bench truth/<repo> with edges.jsonl)")
    exclude_tests = bool(ctx.get("exclude_tests"))

    truth = load_truth(truth_dir)
    print(f"[codegraph] truth: {len(truth['edges'])} edges from {truth_dir}",
          flush=True)
    # The db lives under the work dir; a missing parent surfaces as a bogus
    # "store is physically corrupt" error from the CLI. Create it up front.
    work_dir = Path(ctx["work_dir"])
    work_dir.mkdir(parents=True, exist_ok=True)
    db = str(work_dir / "codegraph-worldtree.db")
    cli = AtlasCli(binary=ctx["atlas"], repo=repo, db=db,
                   timeout_s=ctx.get("timeout_s", 7200),
                   debug=ctx.get("debug", False))
    if not ctx.get("skip_build"):
        print(f"[codegraph] building graph for {repo}", flush=True)
        cli.build()
    print("[codegraph] loading graph snapshot", flush=True)
    snapshot = atlas_db.load_snapshot(db)

    if ctx.get("export_atlas_edges"):
        out = str(Path(ctx["out_dir"]) / "atlas-edges.jsonl")
        return {"suite": "codegraph", "exported_edges": export_edges(snapshot, out),
                "path": out}

    atlas = atlas_edges(snapshot, exclude_tests, set(truth["files"]))
    print(f"[codegraph] scoring {sum(len(g) for g in atlas['groups'].values())} "
          "atlas edges", flush=True)
    result = score(truth, atlas, exclude_tests)
    snapshot_counts = snapshot.counts()

    report = {
        "suite": "codegraph",
        "repo": repo,
        "truth_dir": truth_dir,
        "exclude_tests": exclude_tests,
        "truth_edges_loaded": len(truth["edges"]),
        "atlas_graph": snapshot_counts,
        **result,
    }
    return report


def format_table(report: dict[str, Any]) -> str:
    lines = ["| relation | precision | recall | f1 |", "| --- | --- | --- | --- |"]
    for group, stats in report["per_relation"].items():
        lines.append(f"| {group} | {stats['precision']:.3f} | "
                     f"{stats['recall']:.3f} | {stats['f1']:.3f} |")
    overall = report["overall"]
    lines.append(f"| **micro** | {overall['precision']:.3f} | "
                 f"{overall['recall']:.3f} | {overall['f1']:.3f} |")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    """Standalone usage: python suites/codegraph.py --truth-dir ... --repo ...

    Kept for smoke-testing the scorer without the full benchmark runner.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--atlas", default="atlas")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--truth-dir", required=True)
    parser.add_argument("--exclude-tests", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args(argv)
    ctx = {
        "atlas": args.atlas, "codegraph_repo": args.repo,
        "truth_dir": args.truth_dir, "exclude_tests": args.exclude_tests,
        "skip_build": args.skip_build, "work_dir": ".bench-work",
        "out_dir": ".bench-work", "debug": False, "timeout_s": 7200,
    }
    report = run(ctx)
    print(format_table(report))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
