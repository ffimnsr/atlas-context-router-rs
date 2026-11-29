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

Residual report modes (analysis-only, never feed scores):

    # FN grouped by truth category plus per-group P/R/F1
    ... --by-cat

    # FP grouped by our confidence tier plus per-group P/R/F1
    ... --fp-tiers

Both flags can be combined; --relation is ignored when either is set. The
report mirrors the scorer key construction exactly (``suites.codegraph``), so
its TP/FP/FN counts reproduce the benchmark decomposition.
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
    predicted_by_group: dict[str, set[tuple[str, str | None, str, str | None]]] = {
        group: set() for group in groups
    }
    for group in groups:
        predicted_by_group[group] |= atlas["groups"][group]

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
        truth_kind_group = cg.truth_group(raw["rel"])
        if truth_kind_group is None:
            continue
        if key in predicted_by_group.get(truth_kind_group, set()):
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


RESIDUAL_GROUPS = ("calls", "imports_symbol", "imports_file", "heritage")


def _ratio(numerator: int, denominator: int) -> float:
    return round(numerator / denominator, 4) if denominator else 0.0


def _f1(precision: float, recall: float) -> float:
    return round(2 * precision * recall / (precision + recall), 4) \
        if precision + recall else 0.0


def residual_report(repo_truth: dict[str, Any],
                    snapshot: atlas_db.GraphSnapshot) -> dict[str, Any]:
    """FN-by-cat, FP-by-tier, and per-group P/R/F1 against scorer keys.

    Mirrors ``suites.codegraph`` key construction exactly: truth endpoints go
    through ``parse_truth_endpoint``/``_truth_key``, predictions through
    ``atlas_edges`` (source-file scoping, import scaffolding excluded,
    unresolvable endpoints dropped). Analysis only: nothing here feeds a
    score.
    """
    truth_dir_keys = set(repo_truth.get("files", []))
    atlas = cg.atlas_edges(snapshot, False, truth_dir_keys)

    truth_by_group: dict[str, set[tuple]] = {
        group: set() for group in RESIDUAL_GROUPS
    }
    truth_cat_of: dict[tuple[str, tuple], str] = {}
    for raw in repo_truth["edges"]:
        group = cg.truth_group(raw.get("rel", ""))
        if group is None:
            continue
        src = cg.parse_truth_endpoint(raw["from"])
        dst = cg.parse_truth_endpoint(raw["to"])
        if src is None or dst is None:
            continue
        key = cg._truth_key(src, dst)
        if key is None or key in truth_by_group[group]:
            continue
        truth_by_group[group].add(key)
        truth_cat_of[(group, key)] = raw.get("cat", "?")

    predicted_per_group: dict[str, set[tuple]] = {
        group: set(atlas["groups"].get(group, set()))
        for group in RESIDUAL_GROUPS
    }

    # FP per (group, tier) keyed like the scorer's deduped prediction set.
    nodes = snapshot.node_by_qn()
    fp_keys: dict[tuple[str, str], set[tuple]] = collections.defaultdict(set)
    for edge in snapshot.edges:
        src = nodes.get(edge["source_qualified"])
        dst = nodes.get(edge["target_qualified"])
        if src is None or dst is None:
            continue
        if src["file_path"] not in truth_dir_keys:
            continue
        kind = edge["kind"]
        if kind == "calls":
            group = "calls"
        elif kind in cg.HERITAGE_ATLAS:
            group = "heritage"
        elif kind == "imports" and dst["kind"] == "import":
            continue
        elif kind == "imports":
            group = "imports_file" if dst["kind"] == "file" else "imports_symbol"
        else:
            continue
        src_key = cg._endpoint_key(src)
        dst_key = cg._endpoint_key(dst)
        fp_keys[(group, edge["confidence_tier"])].add(
            (src_key[0], src_key[1], dst_key[0], dst_key[1]))

    groups_out: dict[str, Any] = {}
    totals = {"tp": 0, "fp": 0, "fn": 0}
    for group in RESIDUAL_GROUPS:
        group_truth = truth_by_group[group]
        predicted = predicted_per_group[group]
        tp = len(group_truth & predicted)
        fn = len(group_truth - predicted)
        fp_by_tier: dict[str, int] = {}
        fp = 0
        for (tier_group, tier), keys in fp_keys.items():
            if tier_group != group:
                continue
            extra = len(keys - group_truth)
            if extra:
                fp_by_tier[tier] = extra
                fp += extra
        truth_by_cat: collections.Counter[str] = collections.Counter()
        fn_by_cat: collections.Counter[str] = collections.Counter()
        for key in group_truth:
            cat = truth_cat_of.get((group, key), "?")
            truth_by_cat[cat] += 1
            if key not in predicted:
                fn_by_cat[cat] += 1
        precision = _ratio(tp, tp + fp)
        recall = _ratio(tp, tp + fn)
        groups_out[group] = {
            "truth": len(group_truth),
            "tp": tp,
            "fp": fp,
            "fn": fn,
            "precision": precision,
            "recall": recall,
            "f1": _f1(precision, recall),
            "truth_by_cat": dict(truth_by_cat.most_common()),
            "fn_by_cat": dict(fn_by_cat.most_common()),
            "fp_by_tier": dict(sorted(fp_by_tier.items(),
                                      key=lambda item: (-item[1], item[0]))),
        }
        totals["tp"] += tp
        totals["fp"] += fp
        totals["fn"] += fn
    return {"groups": groups_out, "totals": totals}


def print_residual(report: dict[str, Any], by_cat: bool,
                   fp_tiers: bool) -> None:
    for group in RESIDUAL_GROUPS:
        data = report["groups"][group]
        print(f"[residual] {group:14s} truth={data['truth']:6d} "
              f"TP={data['tp']:6d} FP={data['fp']:6d} FN={data['fn']:6d} "
              f"P={data['precision']:.3f} R={data['recall']:.3f} "
              f"F1={data['f1']:.3f}")
    if by_cat:
        for group in RESIDUAL_GROUPS:
            data = report["groups"][group]
            for cat, count in data["fn_by_cat"].items():
                total = data["truth_by_cat"].get(cat, 0)
                print(f"[by-cat] {group:14s} {cat:12s} FN={count:6d} "
                      f"truth={total:6d}")
    if fp_tiers:
        for group in RESIDUAL_GROUPS:
            data = report["groups"][group]
            for tier, count in data["fp_by_tier"].items():
                print(f"[fp-tier] {group:14s} {tier:26s} FP={count:6d}")
    totals = report["totals"]
    print(f"[residual] totals TP={totals['tp']} FP={totals['fp']} "
          f"FN={totals['fn']}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--truth-dir", required=True)
    parser.add_argument("--db", required=True)
    parser.add_argument("--relation", default="CALLS", choices=sorted(REL_TO_GROUPS))
    parser.add_argument("--limit", type=int, default=20)
    parser.add_argument("--json", default="")
    parser.add_argument("--by-cat", action="store_true",
                        help="report FN grouped by truth category")
    parser.add_argument("--fp-tiers", action="store_true",
                        help="report FP grouped by Atlas confidence tier")
    args = parser.parse_args(argv)

    truth = cg.load_truth(args.truth_dir)
    snapshot = atlas_db.load_snapshot(args.db)
    if args.by_cat or args.fp_tiers:
        report = residual_report(truth, snapshot)
        report["truth_dir"] = args.truth_dir
        report["db"] = args.db
        print_residual(report, args.by_cat, args.fp_tiers)
        if args.json:
            Path(args.json).parent.mkdir(parents=True, exist_ok=True)
            Path(args.json).write_text(
                json.dumps(report, indent=2, sort_keys=True) + "\n")
        return 0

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
