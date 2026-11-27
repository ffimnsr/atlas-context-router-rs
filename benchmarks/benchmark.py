#!/usr/bin/env python3
"""External benchmark harness for Atlas.

Runs reproducible suites against the installed `atlas` binary (CLI and MCP
stdio server) and writes JSON ledgers under benchmarks/results/. Every suite
uses a scratch repository and scratch database; the developer's `.atlas/`
state is never opened.

Suites
    locomo        LOCOMO recall@10 + optional QA accuracy (graphify metric)
    longmemeval   LongMemEval-S needle recall + optional QA accuracy
    personamem    PersonaMem 32k session recall + optional MCQ accuracy
    crosstool     ERPNext cross-tool key-fact coverage (ours, graphify-style)
    codegraph     edge precision/recall/F1 vs codegraph-bench SCIP truth
    rag           Qasper / FinanceBench RAG metrics (OpenViking style)
    perf          build/update/query latency + incremental drift (no LLM)

Deterministic by default: without `--with-qa` no suite calls a model.

QA credentials load from `benchmarks/.env` (see `.env.example`); variables
already present in the shell environment win.

Examples
    python3 benchmarks/benchmark.py datasets --dataset locomo
    python3 benchmarks/benchmark.py run --suite locomo --n 300 --topk 10
    python3 benchmarks/benchmark.py run --suite perf --perf-repo /tmp/requests
    python3 benchmarks/benchmark.py run --suite codegraph \\
        --codegraph-repo /tmp/django --truth-dir ~/codegraph-bench/bench/truth/django
    python3 benchmarks/benchmark.py run --suite all
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

BENCHMARKS_ROOT = Path(__file__).resolve().parent
ENV_FILE = BENCHMARKS_ROOT / ".env"
sys.path.insert(0, str(BENCHMARKS_ROOT))

from lib import datasets  # noqa: E402
from lib.envfile import load_env_file  # noqa: E402
from lib.judge import LlmClient  # noqa: E402
from lib.metrics import round_report  # noqa: E402
from suites import SUITES, load  # noqa: E402


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="benchmark.py",
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--atlas", default="atlas",
                        help="atlas binary to benchmark (default: atlas on PATH)")
    parser.add_argument("--work", default=str(BENCHMARKS_ROOT / ".work"),
                        help="scratch dir for clones and scratch DBs")
    parser.add_argument("--out", default=str(BENCHMARKS_ROOT / "results"),
                        help="results dir")
    parser.add_argument("--datasets-dir", default=str(BENCHMARKS_ROOT / "datasets"),
                        help="dataset root (downloaded, gitignored)")
    parser.add_argument("--debug", action="store_true",
                        help="print every atlas invocation")

    sub = parser.add_subparsers(dest="command", required=True)

    run_parser = sub.add_parser("run", help="run one or more suites")
    run_parser.add_argument("--suite", default="all",
                            help="all (default) or " + "|".join(sorted(SUITES)))
    run_parser.add_argument("--n", type=int, default=None,
                            help="question/item cap (omit = suite default; "
                                 "0 = all; locomo 300, longmemeval 50, "
                                 "personamem all)")
    run_parser.add_argument("--topk", type=int, default=10)
    run_parser.add_argument("--seed", type=int, default=42)
    run_parser.add_argument("--timeout", type=int, default=900,
                            help="per-invocation atlas timeout (s)")
    # LLM / QA
    run_parser.add_argument("--with-qa", action="store_true",
                            help="enable LLM answer + judge steps")
    run_parser.add_argument("--llm-model", default=os.environ.get(
        "ATLAS_BENCH_LLM_MODEL", ""))
    run_parser.add_argument("--judge-model", default=os.environ.get(
        "ATLAS_BENCH_JUDGE_MODEL", ""))
    run_parser.add_argument("--hybrid", action="store_true",
                            help="use hybrid recall where supported "
                                 "(requires an embedding backend)")
    # locomo
    run_parser.add_argument("--locomo-ingest-surface", default="mcp",
                            choices=["mcp", "cli"],
                            help="memory ingest surface: persistent MCP stdio "
                                 "session (default, fast) or one CLI process per "
                                 "turn (slow)")
    # longmemeval
    run_parser.add_argument("--longmemeval-ingest-surface", default="mcp",
                            choices=["mcp", "cli"],
                            help="LongMemEval memory ingest surface "
                                 "(default: persistent MCP session)")
    # personamem
    run_parser.add_argument("--personamem-ingest-surface", default="mcp",
                            choices=["mcp", "cli"],
                            help="PersonaMem memory ingest surface "
                                 "(default: persistent MCP session)")
    # crosstool
    run_parser.add_argument("--crosstool-repo", default="")
    run_parser.add_argument("--crosstool-ref", default="")
    run_parser.add_argument("--crosstool-url", default="")
    run_parser.add_argument("--crosstool-data", default="")
    run_parser.add_argument("--verify-anchors", action="store_true")
    run_parser.add_argument("--baseline", action="store_true",
                            help="also compute the grep-equivalent baseline")
    run_parser.add_argument("--agent", action="store_true",
                            help="agent mode over the Atlas MCP server (needs LLM)")
    run_parser.add_argument("--agent-max-turns", type=int, default=14)
    # codegraph
    run_parser.add_argument("--codegraph-repo", default="")
    run_parser.add_argument("--truth-dir", default="")
    run_parser.add_argument("--exclude-tests", action="store_true")
    run_parser.add_argument("--skip-build", action="store_true")
    run_parser.add_argument("--export-atlas-edges", action="store_true",
                            help="dump atlas edges in the codegraph-bench format")
    # rag
    run_parser.add_argument("--rag-dataset", default="financebench",
                            choices=["qasper", "financebench"])
    run_parser.add_argument("--max-docs", type=int, default=0)
    # perf
    run_parser.add_argument("--perf-repo", default="")
    run_parser.add_argument("--perf-source-repo", default="")
    run_parser.add_argument("--perf-queries", type=int, default=40)
    run_parser.add_argument("--mcp-latency", action="store_true")
    # dataset refresh
    run_parser.add_argument("--force-datasets", action="store_true")

    data_parser = sub.add_parser("datasets", help="download/verify datasets")
    data_parser.add_argument("--dataset", default="all",
                             help="all or " + "|".join(sorted(datasets.SPECS)))
    data_parser.add_argument("--force", action="store_true")

    sub.add_parser("list", help="list suites and dataset status")
    return parser


def context_from_args(args: argparse.Namespace) -> dict[str, Any]:
    ctx: dict[str, Any] = {
        "atlas": args.atlas,
        "work_dir": args.work,
        "scratch_dir": args.work,
        "datasets_dir": args.datasets_dir,
        "benchmarks_root": str(BENCHMARKS_ROOT),
        "out_dir": args.out,
        "debug": args.debug,
        "timeout_s": args.timeout,
        "topk": args.topk,
        "seed": args.seed,
        "hybrid": args.hybrid,
        "force_datasets": args.force_datasets,
        "with_qa": args.with_qa,
    }
    # None means "suite default" (locomo 300, longmemeval 50); 0 means all.
    # Applied per suite so `--suite all` keeps the graphify sample sizes
    # instead of letting one suite's default leak into the other.
    ctx["n"] = args.n
    # pass-through suite flags
    for key in ("crosstool_repo", "crosstool_ref", "crosstool_url",
                "crosstool_data", "verify_anchors", "baseline", "agent",
                "agent_max_turns", "codegraph_repo", "truth_dir",
                "exclude_tests", "skip_build", "export_atlas_edges",
                "rag_dataset", "max_docs", "perf_repo", "perf_source_repo",
                "perf_queries", "mcp_latency", "locomo_ingest_surface",
                "longmemeval_ingest_surface", "personamem_ingest_surface"):
        ctx[key] = getattr(args, key)

    if args.with_qa:
        ctx["llm"] = LlmClient(
            base_url=os.environ.get("ATLAS_BENCH_LLM_BASE_URL", ""),
            model=args.llm_model,
            api_key=_api_key_from_env(),
            judge_model_name=args.judge_model or "",
        )
    return ctx


def _api_key_from_env() -> str:
    for name in ("ATLAS_BENCH_LLM_API_KEY", "OPENAI_API_KEY",
                 "MOONSHOT_API_KEY"):
        value = os.environ.get(name, "")
        if value:
            return value
    return ""


def resolve_suites(name: str) -> list[str]:
    if name == "all":
        # Deterministic order; `all` runs what prerequisites allow.
        return ["locomo", "longmemeval", "personamem", "crosstool",
                "codegraph", "rag", "perf"]
    if name not in SUITES:
        raise SystemExit(f"unknown suite: {name}")
    return [name]


def suite_available(name: str, ctx: dict[str, Any]) -> tuple[bool, str]:
    if name == "locomo":
        return True, ""
    if name == "longmemeval":
        return True, ""
    if name == "personamem":
        return True, ""
    if name == "crosstool":
        return True, ""
    if name == "codegraph":
        if not ctx.get("codegraph_repo") or not ctx.get("truth_dir"):
            return False, "needs --codegraph-repo and --truth-dir"
        return True, ""
    if name == "rag":
        return True, ""
    if name == "perf":
        if not (ctx.get("perf_repo") or ctx.get("perf_source_repo")):
            return False, "needs --perf-repo or --perf-source-repo"
        return True, ""
    return False, "unknown"


def write_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as handle:
        json.dump(payload, handle, indent=2, sort_keys=True)


def print_summary(reports: dict[str, Any]) -> None:
    print("\n=== summary ===")
    for name, report in reports.items():
        if "error" in report:
            print(f"{name:14} ERROR: {report['error']}")
            continue
        head = _headline(name, report)
        print(f"{name:14} {head}")


def _headline(name: str, report: dict[str, Any]) -> str:
    if name == "locomo":
        qa = report.get("qa", {})
        line = (f"recall@{report.get('topk', 10)}="
                f"{report.get('recall_at_k_mean', 0):.3f}")
        if qa.get("graded"):
            line += (f"  qa_coverage={qa['accuracy_coverage_mean']:.3f}"
                     f"  token_f1={qa['token_f1_mean']:.3f}")
        else:
            line += "  qa=skipped"
        return line
    if name == "longmemeval":
        qa = report.get("qa", {})
        line = (f"session_recall@{report.get('topk', 10)}="
                f"{report.get('session_recall_at_k_mean', 0):.3f}"
                f"  hit_rate={report.get('session_hit_rate_at_k', 0):.3f}")
        if qa.get("graded"):
            line += f"  qa_accuracy={qa['accuracy']:.3f}"
        else:
            line += "  qa=skipped"
        return line
    if name == "personamem":
        qa = report.get("qa", {})
        line = (f"retrieval_recall@{report.get('topk', 10)}="
                f"{report.get('retrieval_recall_at_k_mean', 0):.3f}"
                f"  hit_rate={report.get('retrieval_hit_rate_at_k', 0):.3f}")
        if qa.get("graded"):
            line += f"  mcq_accuracy={qa['accuracy']:.3f}"
        else:
            line += "  qa=skipped"
        return line
    if name == "crosstool":
        line = f"key_fact_coverage={report.get('key_fact_coverage', 0):.3f}"
        if "baseline_grep_coverage" in report:
            line += f"  grep_baseline={report['baseline_grep_coverage']:.3f}"
        if "agent" in report and "coverage_mean" in report.get("agent", {}):
            line += f"  agent={report['agent']['coverage_mean']:.3f}"
        return line
    if name == "codegraph":
        overall = report.get("overall", {})
        return (f"micro_f1={overall.get('f1', 0):.3f} "
                f"p={overall.get('precision', 0):.3f} "
                f"r={overall.get('recall', 0):.3f}")
    if name == "rag":
        perf = report.get("performance", {})
        if perf.get("graded"):
            return (f"f1={perf['average_f1']:.3f} "
                    f"acc0-4={perf['average_accuracy_0_4']:.2f} "
                    f"norm={perf['average_accuracy_normalized']:.3f}")
        return "retrieval-only (pass --with-qa for accuracy metrics)"
    if name == "perf":
        build = report.get("build", {})
        drift = report.get("incremental", {})
        return (f"build={build.get('seconds', 0):.1f}s "
                f"nodes={build.get('graph', {}).get('nodes', 0)} "
                f"edges={build.get('graph', {}).get('edges', 0)} "
                f"drift_missing={drift.get('edges_missing_vs_fresh', 'n/a')}")
    return json.dumps(report)[:120]


def _describe_ctx(name: str, ctx: dict[str, Any]) -> str:
    """One-line run configuration so progress output is self-explanatory."""
    if name in ("locomo", "longmemeval"):
        n = ctx.get("n")
        surface = (ctx.get("locomo_ingest_surface", "mcp") if name == "locomo"
                   else ctx.get("longmemeval_ingest_surface", "mcp"))
        return (f"n={'all' if n == 0 else n if n is not None else 'suite-default'}"
                f" topk={ctx.get('topk')} seed={ctx.get('seed')}"
                f" qa={'on' if ctx.get('with_qa') else 'off'}"
                f" surface={surface}")
    if name == "crosstool":
        return (f"repo={ctx.get('crosstool_repo') or 'default'}"
                f" baseline={bool(ctx.get('baseline'))}"
                f" agent={bool(ctx.get('agent'))}")
    if name == "codegraph":
        return (f"repo={ctx.get('codegraph_repo')}"
                f" truth={ctx.get('truth_dir')}"
                f" exclude_tests={bool(ctx.get('exclude_tests'))}")
    if name == "rag":
        return (f"dataset={ctx.get('rag_dataset')}"
                f" topk={ctx.get('topk')}"
                f" qa={'on' if ctx.get('with_qa') else 'off'}")
    if name == "personamem":
        n = ctx.get("n")
        return (f"n={'all' if not n else n}"
                f" topk={ctx.get('topk')} seed={ctx.get('seed')}"
                f" qa={'on' if ctx.get('with_qa') else 'off'}"
                f" surface={ctx.get('personamem_ingest_surface', 'mcp')}")
    if name == "perf":
        return (f"repo={ctx.get('perf_repo') or ctx.get('perf_source_repo')}"
                f" queries={ctx.get('perf_queries')}")
    return ""


def cmd_run(args: argparse.Namespace) -> int:
    ctx = context_from_args(args)
    names = resolve_suites(args.suite)
    run_dir = Path(args.out) / datetime.now(timezone.utc).strftime(
        "run-%Y%m%dT%H%M%SZ")
    run_dir.mkdir(parents=True, exist_ok=True)
    # Fresh scratch per run: memory suites re-ingest from zero so reruns
    # cannot double-store turns and silently deflate recall.
    ctx["run_id"] = run_dir.name
    print(f"run dir: {run_dir}", flush=True)
    print(f"atlas  : {args.atlas}", flush=True)

    reports: dict[str, Any] = {}
    failed = 0
    for name in names:
        ok, why = suite_available(name, ctx)
        if not ok:
            print(f"[{name}] skipped: {why}", flush=True)
            reports[name] = {"skipped": why}
            continue
        detail = _describe_ctx(name, ctx)
        print(f"[{name}] running: {detail}", flush=True)
        started = time.monotonic()
        try:
            report = load(name)(ctx)
            report = round_report(report)
            report["suite_seconds"] = round(time.monotonic() - started, 3)
            write_json(run_dir / f"{name}.json", report)
            reports[name] = report
            headline = _headline(name, report)
            print(f"[{name}] done in {report['suite_seconds']}s {headline}",
                  flush=True)
        except Exception as exc:  # noqa: BLE001 - report and continue
            failed += 1
            detail = traceback.format_exc(limit=4) if args.debug else str(exc)
            print(f"[{name}] FAILED: {exc}", file=sys.stderr)
            if args.debug:
                print(detail, file=sys.stderr)
            reports[name] = {"error": str(exc)}

    summary = {
        "run_dir": str(run_dir),
        "atlas": args.atlas,
        "with_qa": args.with_qa,
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "suites": {
            name: _headline_metrics(report)
            for name, report in reports.items()
        },
    }
    write_json(run_dir / "summary.json", summary)
    print_summary(reports)
    return 1 if failed else 0


def _headline_metrics(report: dict[str, Any]) -> dict[str, Any]:
    """Flat headline metrics for the summary file."""
    keep: dict[str, Any] = {}
    if "error" in report:
        return {"error": report["error"]}
    if "skipped" in report:
        return {"skipped": report["skipped"]}
    for key in ("recall_at_k_mean", "needle_recall_at_k",
                "session_recall_at_k_mean", "session_hit_rate_at_k",
                "retrieval_recall_at_k_mean", "retrieval_hit_rate_at_k",
                "key_fact_coverage", "baseline_grep_coverage",
                "retrieval_latency", "build", "incremental"):
        if key in report:
            keep[key] = report[key]
    if "overall" in report:
        keep["overall"] = report["overall"]
    if "performance" in report:
        keep["performance"] = report["performance"]
    if "qa" in report:
        keep["qa"] = report["qa"]
    if "agent" in report:
        keep["agent"] = report["agent"]
    return keep


def cmd_datasets(args: argparse.Namespace) -> int:
    names = (sorted(datasets.SPECS) if args.dataset == "all"
             else [args.dataset])
    for name in names:
        path = datasets.ensure_dataset(name, args.datasets_dir,
                                      force=args.force)
        info = datasets.describe(name, args.datasets_dir)
        digest = ""
        if info.get("manifest"):
            digest = f" sha256={info['manifest']['sha256'][:12]}"
        print(f"{name}: {path}{digest}")
    return 0


def cmd_list(_args: argparse.Namespace) -> int:
    print("suites:")
    for name in sorted(SUITES):
        print(f"  {name}")
    print("datasets:")
    for name in sorted(datasets.SPECS):
        info = datasets.describe(name, str(BENCHMARKS_ROOT / "datasets"))
        state = "present" if info["present"] else "missing"
        print(f"  {name:14} {state}")
    return 0


def main(argv: list[str] | None = None) -> int:
    _applied, malformed = load_env_file(ENV_FILE)
    if malformed:
        lines = ", ".join(str(line) for line in malformed)
        print(f"benchmark: ignored malformed {ENV_FILE.name} line(s): {lines}",
              file=sys.stderr)
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.command == "run":
        return cmd_run(args)
    if args.command == "datasets":
        return cmd_datasets(args)
    if args.command == "list":
        return cmd_list(args)
    parser.error(f"unknown command: {args.command}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
