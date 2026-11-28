#!/usr/bin/env python3
"""Classify missed truth edges for the codegraph-bench B1 suite.

Analysis only: this script never feeds scores. It loads the same truth keys and
graph snapshot the scorer uses and attributes each missed truth edge to one
bucket so call-resolution work can be prioritized with evidence.

Buckets (checked in order):

- ``missing_src_endpoint``  truth source does not exist in the Atlas graph
- ``no_edge_from_src``     source exists but emitted no edge of that relation
- ``same_name_other_file`` resolved to a node with the right name in another file
- ``wrong_target``         resolved to a different symbol in the target file
- ``dangling_target``      edge exists but its target is not a graph node
- ``key_only``             an exact matching edge exists (normalization drift)

Usage:
    python3 benchmarks/scripts/codegraph_misses.py \
        --truth-dir benchmarks/datasets/codegraph-bench/truth/django \
        --db benchmarks/.work/codegraph/work-django/codegraph-worldtree.db \
        --relation CALLS [--limit 20] [--json OUT]
"""

from __future__ import annotations

import argparse
import collections
import json
import sys
from pathlib import Path
from typing import Any

BENCH_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCH_ROOT))

from lib import atlas_db  # noqa: E402
from suites import codegraph as cg  # noqa: E402

REL_TO_GROUPS = {
    "CALLS": ["calls"],
    "IMPORTS": ["imports_symbol", "imports_file"],
    "IMPORTS_FROM": ["imports_file"],
    "HERITAGE": ["heritage"],
}


def classify(repo_truth: dict[str, Any], snapshot: atlas_db.GraphSnapshot,
             relation: str, limit: int) -> dict[str, Any]:
    groups = REL_TO_GROUPS[relation]
    excluded_tests = False
    atlas = cg.atlas_edges(snapshot, excluded_tests, set(repo_truth["files"]))
    predicted: set[tuple[str, str | None, str, str | None]] = set()
    for group in groups:
        predicted |= atlas["groups"][group]

    nodes = snapshot.node_by_qn()
    index: dict[tuple[str, str], str] = {}
    for node in snapshot.nodes:
        if node["kind"] != "file":
            index.setdefault((node["file_path"], node["name"]), node["qualified_name"])
    out_edges: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)
    for edge in snapshot.edges:
        out_edges[edge["source_qualified"]].append(edge)
    edge_kinds = {
        "CALLS": {"calls"},
        "IMPORTS": {"imports"},
        "IMPORTS_FROM": {"imports"},
        "HERITAGE": {"implements", "extends"},
    }[relation]

    counts: collections.Counter[str] = collections.Counter()
    samples: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)
    seen: set[tuple[str, str, str, str]] = set()

    for raw in repo_truth["edges"]:
        if cg.truth_group(raw["rel"]) not in groups:
            continue
        src = cg.parse_truth_endpoint(raw["from"])
        dst = cg.parse_truth_endpoint(raw["to"])
        if dst["type"] != "symbol" and relation != "IMPORTS_FROM":
            continue
        key = cg._truth_key(src, dst)
        if key is None:
            continue
        if key in seen:
            continue
        seen.add(key)
        if key in predicted:
            continue

        src_qn = index.get((src["path"], src["name"])) if src["type"] == "symbol" else None
        if src["type"] == "file":
            src_qn = src["path"]
        dst_qn = index.get((dst["path"], dst["name"])) if dst["type"] == "symbol" else None
        if dst["type"] == "file":
            dst_qn = dst["path"]
        dst_name = dst.get("name")
        edges = [e for e in out_edges.get(src_qn or "", ())
                 if e["kind"] in edge_kinds] if src_qn else []
        resolved = [e for e in edges if e["target_qualified"] in nodes]
        dangling = len(edges) - len(resolved)

        if src_qn is None or dst_qn is None:
            bucket = "missing_src_endpoint" if src_qn is None else "missing_dst_endpoint"
        elif not edges:
            bucket = "no_edge_from_src"
        elif any(nodes[e["target_qualified"]]["name"] == dst_name
                 and nodes[e["target_qualified"]]["file_path"] != dst["path"]
                 for e in resolved):
            bucket = "same_name_other_file"
        elif any(e["target_qualified"] == dst_qn for e in edges):
            bucket = "key_only"
        elif any(nodes[e["target_qualified"]]["file_path"] == dst["path"]
                 for e in resolved):
            bucket = "wrong_target"
        elif dangling:
            bucket = "dangling_target"
        else:
            bucket = "wrong_target"

        counts[bucket] += 1
        if len(samples[bucket]) < limit:
            samples[bucket].append({
                "from": raw["from"],
                "to": raw["to"],
                "resolved_edges": [
                    {"target_qn": e["target_qualified"],
                     "name": nodes[e["target_qualified"]]["name"]}
                    for e in resolved[:3]
                ],
            })

    return {
        "relation": relation,
        "truth_edges": len(seen),
        "counts": dict(counts.most_common()),
        "samples": samples,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--truth-dir", required=True)
    parser.add_argument("--db", required=True)
    parser.add_argument("--relation", default="CALLS", choices=sorted(REL_TO_GROUPS))
    parser.add_argument("--limit", type=int, default=20)
    parser.add_argument("--json", default="")
    args = parser.parse_args(argv)

    truth = cg.load_truth(args.truth_dir)
    snapshot = atlas_db.load_snapshot(args.db)
    report = classify(truth, snapshot, args.relation, args.limit)
    report["truth_dir"] = args.truth_dir
    report["db"] = args.db

    print(f"[misses] {args.relation}: {report['truth_edges']} unique truth edges")
    for bucket, count in report["counts"].items():
        print(f"[misses] {bucket:24s} {count}")
    for bucket, entries in report["samples"].items():
        if not entries:
            continue
        print(f"\n{bucket} samples:")
        for entry in entries[:3]:
            print(f"  {entry['from']} -> {entry['to']}")
            for edge in entry["resolved_edges"]:
                print(f"    resolved: {edge['target_qn']}")

    if args.json:
        Path(args.json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json).write_text(json.dumps(report, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
