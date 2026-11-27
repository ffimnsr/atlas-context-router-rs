"""Performance suite (codegraph-bench B2/B3 style), LLM-free.

Measures, against a scratch checkout and scratch DB:

1. build: wall time, peak RSS (via /usr/bin/time -v when present), graph
   size (node/edge counts by kind);
2. query latency: `atlas query` and `atlas context` p50/p95 over a sampled
   node-name query set;
3. incremental update: apply three scripted edits (modify, add, delete) on
   a git-clean checkout, `atlas update --working-tree`, then compare the
   updated graph's edge set against a fresh rebuild (B3b drift metric:
   edges missing / extra);
4. MCP tool latency (optional): tools/call over `atlas serve --direct-stdio`.

The repo is restored with git at the end. Never run this against a checkout
with uncommitted work you care about.
"""

from __future__ import annotations

import os
import random
import re
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any

from lib import atlas_db, metrics
from lib.atlas_cli import AtlasCli
from lib.atlas_mcp import McpSession, structured_content

RSS_RE = re.compile(r"Maximum resident set size \(kbytes\): (\d+)")


def _run(cmd: list[str], cwd: str, timeout_s: int = 120) -> str:
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                          timeout=timeout_s)
    if proc.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd)} failed: {proc.stderr[:300]}")
    return proc.stdout


def _peak_rss_kb(atlas: str, args: list[str], cwd: str) -> tuple[float, int | None]:
    time_bin = shutil.which("time") or "/usr/bin/time"
    cmd = [time_bin, "-v"] + [atlas] + args
    started = time.monotonic()
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                          timeout=7200)
    elapsed = time.monotonic() - started
    if proc.returncode != 0:
        raise RuntimeError(f"build failed: {proc.stderr[:500]}")
    match = RSS_RE.search(proc.stderr)
    peak_kb = int(match.group(1)) if match else None
    return elapsed, peak_kb


def _git_clean(repo: str) -> None:
    _run(["git", "checkout", "--", "."], repo)
    _run(["git", "clean", "-fdq"], repo)


def sample_query_names(db_path: str, count: int, seed: int) -> list[str]:
    snapshot = atlas_db.load_snapshot(db_path)
    symbols = [n["name"] for n in snapshot.nodes
               if n["kind"] in ("function", "method", "class", "struct",
                                "trait", "interface", "enum")]
    rng = random.Random(seed)
    if not symbols:
        return []
    if len(symbols) <= count:
        return symbols
    return rng.sample(symbols, count)


def run(ctx: dict[str, Any]) -> dict[str, Any]:
    repo = ctx.get("perf_repo") or str(Path(ctx["work_dir"]) / "repos" / "self")
    if not os.path.isdir(repo):
        source = ctx.get("perf_source_repo", "")
        if not source:
            raise SystemExit(
                "perf suite needs --perf-repo <checkout> (scratch copy) or "
                "--perf-source-repo <repo to clone)")
        parent = Path(repo).parent
        parent.mkdir(parents=True, exist_ok=True)
        _run(["git", "clone", "--depth", "1", source, repo], str(parent))
    repo = os.path.abspath(repo)

    db = str(Path(ctx["work_dir"]) / "perf-worldtree.db")
    if os.path.exists(db):
        os.remove(db)
    cli = AtlasCli(binary=ctx["atlas"], repo=repo, db=db,
                   timeout_s=ctx.get("timeout_s", 7200),
                   debug=ctx.get("debug", False))
    atlas = shutil.which(ctx["atlas"]) or ctx["atlas"]
    n_queries = int(ctx.get("perf_queries", 40))
    seed = ctx.get("seed", 42)

    # 1. fresh build -------------------------------------------------------
    print(f"[perf] fresh build of {repo}", flush=True)
    build_args = cli.base_args() + ["build", "--no-backup"]
    build_seconds, peak_kb = _peak_rss_kb(atlas, build_args[1:], repo)
    counts = atlas_db.counts_only(db)
    print(f"[perf] build done in {build_seconds:.1f}s "
          f"({counts.get('nodes', 0)} nodes, {counts.get('edges', 0)} edges)",
          flush=True)

    # 2. query latency ------------------------------------------------------
    names = sample_query_names(db, n_queries, seed)
    query_ms: list[float] = []
    context_ms: list[float] = []
    print(f"[perf] timing {len(names)} query/context calls", flush=True)
    for index, name in enumerate(names, start=1):
        result = cli.query_json(name, limit=10, check=False)
        query_ms.append(result.duration_ms)
        result = cli.context_json(name, check=False)
        context_ms.append(result.duration_ms)
        if index % max(1, len(names) // 10) == 0 or index == len(names):
            print(f"[perf] query {index}/{len(names)}", flush=True)

    # 3. incremental update vs fresh rebuild -------------------------------
    print("[perf] measuring incremental update drift", flush=True)
    drift: dict[str, Any] = _incremental_drift(cli, repo, atlas, db, ctx)
    print("[perf] drift done: edges_missing_vs_fresh="
          f"{drift.get('edges_missing_vs_fresh')}", flush=True)

    # 4. MCP tool latency (optional) ---------------------------------------
    mcp: dict[str, Any] = {"skipped": "pass --mcp-latency to enable"}
    if ctx.get("mcp_latency"):
        print("[perf] timing MCP tool latency", flush=True)
        mcp = _mcp_latency(ctx, repo, db, names)

    report = {
        "suite": "perf",
        "repo": repo,
        "atlas_binary": atlas,
        "build": {
            "seconds": round(build_seconds, 3),
            "peak_rss_kb": peak_kb,
            "graph": counts,
        },
        "query_latency": metrics.latency_summary(query_ms),
        "context_latency": metrics.latency_summary(context_ms),
        "incremental": drift,
        "mcp_tool_latency": mcp,
    }
    return report


def _incremental_drift(cli: AtlasCli, repo: str, atlas: str, db: str,
                       ctx: dict[str, Any]) -> dict[str, Any]:
    _git_clean(repo)
    py_files = sorted(Path(repo).rglob("*.py")) or \
        sorted(Path(repo).rglob("*.rs")) or \
        sorted(p for p in Path(repo).rglob("*") if p.suffix in
               (".go", ".ts", ".js", ".java"))
    if not py_files:
        return {"skipped": "no source files to edit"}
    target = py_files[len(py_files) // 2]

    # modify: append a parse-safe comment marker; the reparses and edge
    # churn this causes is what the update path is timed on.
    original = target.read_text(errors="ignore")
    comment = "#" if target.suffix in (".py", ".rs", ".go", ".ts", ".js",
                                      ".java", ".rb", ".sh") else "//"
    target.write_text(original + f"\n{comment} atlas-bench synthetic marker\n",
                      encoding="utf-8")
    # add
    new_file = Path(repo) / "atlas_bench_synth.py"
    new_file.write_text("def atlas_bench_new_synthetic():\n    return 2\n",
                        encoding="utf-8")
    # update 1: modify + add flow through the graph
    update_started = time.monotonic()
    cli.update_working_tree()
    update1_seconds = time.monotonic() - update_started
    # delete, then update again so the deletion flows through the graph
    new_file.unlink()
    update_started = time.monotonic()
    cli.update_working_tree()
    update2_seconds = time.monotonic() - update_started

    updated = atlas_db.load_snapshot(db)
    updated_edges = updated.edge_tuples()

    fresh_db = str(Path(db).with_name("perf-fresh-worldtree.db"))
    if os.path.exists(fresh_db):
        os.remove(fresh_db)
    fresh_args = ["--repo", repo, "--db", fresh_db, "build", "--no-backup"]
    _peak_rss_kb(atlas, fresh_args, repo)
    fresh = atlas_db.load_snapshot(fresh_db)
    fresh_edges = fresh.edge_tuples()

    _git_clean(repo)
    return {
        "update1_seconds": round(update1_seconds, 3),
        "update2_seconds": round(update2_seconds, 3),
        "edits": ["modify", "add", "delete"],
        "edges_updated": len(updated_edges),
        "edges_fresh": len(fresh_edges),
        "edges_missing_vs_fresh": len(fresh_edges - updated_edges),
        "edges_extra_vs_fresh": len(updated_edges - fresh_edges),
    }


def _mcp_latency(ctx: dict[str, Any], repo: str, db: str,
                 names: list[str]) -> dict[str, Any]:
    if not names:
        return {"skipped": "no query names sampled"}
    latencies: dict[str, list[float]] = {"query_graph": [], "get_context": []}
    with McpSession(binary=ctx["atlas"], repo=repo, db=db,
                    timeout_s=60) as session:
        for i, name in enumerate(names[:20]):
            for tool_alias, key in (("query_graph", "query_graph"),
                                    ("get_context", "get_context")):
                tool = session.find_tool(tool_alias)
                if tool is None:
                    return {"skipped": f"server lacks {tool_alias}"}
                args = ({"text": name, "limit": 10}
                        if key == "query_graph" else
                        {"target": {"kind": "query", "query": name}})
                started = time.monotonic()
                session.call_tool(tool["name"], args, timeout_s=60)
                latencies[key].append((time.monotonic() - started) * 1000.0)
    return {key: metrics.latency_summary(vals)
            for key, vals in latencies.items()}
