"""ERPNext cross-tool suite: key-fact coverage from Atlas retrieval.

Modeled on graphify's crosstool suite (BENCHMARKS.md): graded questions
about a ~1M-LOC production repo, scored by key-fact coverage
``(covered + 0.5 * partial) / total``. Two modes:

- retrieval-first (default, no LLM): each question's seed queries go through
  `atlas query` and `atlas context`; a key fact counts as covered when any of
  its anchors (file glob, optional symbol) appears in the retrieved nodes or
  files. An optional `--baseline` runs a grep-equivalent keyword floor for
  the graphify-style baseline comparison.
- agent mode (`--agent`, needs LLM): a fixed agent loop over the Atlas MCP
  tools with a turn cap, final answer graded by the judge.

The graded question set ships in ``data/crosstool_erpnext.json`` and is ours,
not graphify's (their set is not redistributable). Anchor globs follow
ERPNext's canonical ``erpnext/<module>/doctype/<docname>/<docname>.py``
layout; run ``--verify-anchors`` on the pinned clone first.
"""

from __future__ import annotations

import fnmatch
import json
import os
import re
import subprocess
import time
from pathlib import Path
from typing import Any

from lib import metrics
from lib.agent import openai_tool_schema, run_agent
from lib.atlas_cli import AtlasCli
from lib.atlas_mcp import McpSession, structured_content
from lib.judge import LlmClient, judge_key_facts

_WORD_RE = re.compile(r"[a-z0-9_]{3,}")
_SKIP_DIRS = {".git", "node_modules", "__pycache__", ".atlas", "target"}


# ---------------------------------------------------------------------------
# Repo plumbing
# ---------------------------------------------------------------------------

def ensure_repo(ctx: dict[str, Any], spec: dict[str, Any]) -> str:
    repo_dir = ctx.get("crosstool_repo") or str(
        Path(ctx["work_dir"]) / "repos" / "erpnext")
    ref = ctx.get("crosstool_ref") or spec.get("default_ref", "version-15")
    if not os.path.isdir(os.path.join(repo_dir, ".git")):
        os.makedirs(os.path.dirname(repo_dir), exist_ok=True)
        url = ctx.get("crosstool_url") or spec.get(
            "url", "https://github.com/frappe/erpnext")
        subprocess.run(["git", "clone", "--depth", "1", "--branch", ref,
                        url, repo_dir], check=True)
    return repo_dir


# ---------------------------------------------------------------------------
# Retrieval-first scoring
# ---------------------------------------------------------------------------

def collect_hits(cli: AtlasCli, queries: list[str],
                 per_query_limit: int) -> dict[str, list[str]]:
    """Union of `atlas query` and `atlas context` hits for the seed queries.

    Shapes verified against the CLI: `query --json` data has
    `matches: [{qn, kind, file, ...}]`; `context --json` data has
    `nodes: [{node: {...}}, ...]` and `files: [{path, ...}]`.
    Returns {"files": [...], "symbols": [...]}.
    """
    files: list[str] = []
    symbols: list[str] = []
    for query in queries:
        try:
            data = cli.query_json(
                query, limit=per_query_limit,
                extra=["--include-files"]).data()
        except Exception:  # noqa: BLE001 - one bad seed must not sink a run
            data = None
        if isinstance(data, dict):
            for record in data.get("matches") or []:
                _harvest(record, files, symbols)
        try:
            data = cli.context_json(query).data()
        except Exception:  # noqa: BLE001 - context can reject odd queries
            data = None
        if isinstance(data, dict):
            for record in data.get("nodes") or []:
                _harvest(record.get("node") or record, files, symbols)
            for record in data.get("files") or []:
                _harvest(record, files, symbols)
            for record in data.get("ranked_symbols") or []:
                _harvest(record, files, symbols)
            for record in data.get("ranked_files") or []:
                _harvest(record, files, symbols)
    return {"files": sorted(set(files)), "symbols": sorted(set(symbols))}


def _harvest(record: dict[str, Any], files: list[str],
             symbols: list[str]) -> None:
    # `context --json` node rows nest the Node under "node".
    record = record.get("node") or record
    path = (record.get("file_path") or record.get("path")
            or record.get("file"))
    if isinstance(path, str) and path:
        files.append(path)
    name = record.get("name")
    if isinstance(name, str) and name:
        symbols.append(name)
    # query_graph match items carry `qn`, not `name`/`file_path`.
    qn = record.get("qn") or record.get("qualified_name")
    if isinstance(qn, str) and "::" in qn:
        head, _, tail = qn.partition("::")
        if head:
            files.append(head)
        symbol = tail.rsplit("::", 1)[-1].rsplit(".", 1)[-1]
        if symbol:
            symbols.append(symbol)


def fact_covered(fact: dict[str, Any], hits: dict[str, list[str]]) -> bool:
    """True when one anchor matches all of its constraints.

    Multiple anchors are OR alternatives. A single anchor with both ``file``
    and ``symbol`` requires both: a retrieved file alone must not satisfy a
    fact whose required function lives elsewhere.
    """
    for anchor in fact.get("anchors", []):
        glob = anchor.get("file", "")
        symbol = anchor.get("symbol")
        file_ok = (not glob
                   or any(fnmatch.fnmatch(f, glob) for f in hits["files"]))
        if not file_ok:
            continue
        if not symbol:
            return True
        wanted = symbol.lower()
        if any(wanted in s.lower() for s in hits["symbols"]):
            return True
        # Symbol may only appear inside a qualified-name string harvested from
        # a file path.
        if glob and any(fnmatch.fnmatch(f, glob) and wanted in f.lower()
                        for f in hits["files"]):
            return True
    return False


def verify_anchors(spec: dict[str, Any], repo: str) -> dict[str, Any]:
    """Check anchor globs resolve and symbol anchors appear in a matched file."""
    repo_files = _walk_repo(repo)
    unresolved: list[dict[str, Any]] = []
    for question in spec["questions"]:
        for fact in question["key_facts"]:
            for anchor in fact["anchors"]:
                glob = anchor.get("file", "")
                symbol = anchor.get("symbol")
                matches = [f for f in repo_files
                           if not glob or fnmatch.fnmatch(f, glob)]
                if glob and not matches:
                    unresolved.append({"question": question["id"],
                                       "fact": fact["id"], "glob": glob,
                                       "kind": "glob"})
                    continue
                if symbol and glob and not any(
                        _file_contains_symbol(repo, rel, symbol)
                        for rel in matches):
                    unresolved.append({"question": question["id"],
                                       "fact": fact["id"], "glob": glob,
                                       "symbol": symbol, "kind": "symbol"})
    return {"checked": len(repo_files), "unresolved": unresolved}


def _file_contains_symbol(repo: str, rel: str, symbol: str,
                          max_bytes: int = 2_000_000) -> bool:
    path = os.path.join(repo, rel)
    try:
        if os.path.getsize(path) > max_bytes:
            return False
        with open(path, errors="ignore") as handle:
            text = handle.read()
    except OSError:
        return False
    pattern = re.compile(
        rf"(?<![A-Za-z0-9_]){re.escape(symbol)}(?![A-Za-z0-9_])")
    return bool(pattern.search(text))


def _walk_repo(repo: str, cap: int = 60_000) -> list[str]:
    out: list[str] = []
    for root, dirs, names in os.walk(repo):
        dirs[:] = [d for d in dirs if d not in _SKIP_DIRS]
        for name in names:
            rel = os.path.relpath(os.path.join(root, name), repo)
            out.append(rel)
            if len(out) >= cap:
                return out
    return out


# ---------------------------------------------------------------------------
# Grep/read baseline (graphify's 70.8% row)
# ---------------------------------------------------------------------------

def baseline_coverage(spec: dict[str, Any], repo: str,
                       scan_cap: int = 1500) -> float:
    """Keyword floor: a fact is 'covered' when one .py file holds all its
    salient keywords. Mirrors the grep/read baseline graphify reports.
    Bounded to the first ``scan_cap`` files so the floor stays cheap."""
    files = [f for f in _walk_repo(repo) if f.endswith(".py")][:scan_cap]
    token_cache: dict[str, set[str]] = {}

    def file_tokens(rel: str) -> set[str]:
        if rel not in token_cache:
            try:
                with open(os.path.join(repo, rel), errors="ignore") as fh:
                    token_cache[rel] = set(_WORD_RE.findall(fh.read().lower()))
            except OSError:
                token_cache[rel] = set()
        return token_cache[rel]

    stop_words = {"the", "and", "for", "via", "through", "which", "when",
                  "does", "are", "its", "into", "from", "with", "own",
                  "instead", "re", "implementing"}
    covered = 0
    total = 0
    for question in spec["questions"]:
        for fact in question["key_facts"]:
            total += 1
            keywords = set(_WORD_RE.findall(fact["fact"].lower())) - stop_words
            keywords = set(sorted(keywords)[:6])
            for rel in files:
                if keywords and keywords.issubset(file_tokens(rel)):
                    covered += 1
                    break
    return covered / total if total else 0.0


# ---------------------------------------------------------------------------
# Agent mode
# ---------------------------------------------------------------------------

def agent_coverage(cli_repo: str, cli_db: str, ctx: dict[str, Any],
                    spec: dict[str, Any], llm: LlmClient) -> dict[str, Any]:
    binary = ctx["atlas"]
    questions = spec["questions"]
    system = (
        "You answer questions about a large ERPNext checkout using ONLY the "
        "provided Atlas code-graph tools. Cite file paths in your answer. "
        "Answer concisely; stop when you can state each requested fact."
    )
    tools = [
        openai_tool_schema(
            "atlas_query", "Full-text search of the code graph by symbol name or phrase.",
            {"text": {"type": "string"}, "limit": {"type": "integer"}},
            ["text"]),
        openai_tool_schema(
            "atlas_context", "Bounded ranked context around a symbol or query.",
            {"query": {"type": "string"}}, ["query"]),
        openai_tool_schema(
            "atlas_symbol_neighbors",
            "Direct callers, callees, and tests of one symbol.",
            {"qname": {"type": "string"}}, ["qname"]),
        openai_tool_schema(
            "atlas_trace", "Directional call chain from a symbol.",
            {"from": {"type": "string"}, "direction": {"type": "string"}},
            ["from"]),
        openai_tool_schema(
            "atlas_read", "Read a file excerpt around a line.",
            {"file": {"type": "string"}, "line": {"type": "integer"}},
            ["file"]),
    ]
    rows: list[dict[str, Any]] = []
    with McpSession(binary=binary, repo=cli_repo, db=cli_db,
                     timeout_s=60) as session:
        def dispatch(name: str, arguments: dict[str, Any]) -> str:
            tool = resolve_tool(session, name)
            if tool is None:
                raise RuntimeError(
                    f"tool {name} not in server list: {session.tool_names()}")
            mapped = _map_tool_args(name, arguments)
            return _stringify(structured_content(
                session.call_tool(tool["name"], mapped, timeout_s=90)))

        for question in questions:
            facts = {f["id"]: f["fact"] for f in question["key_facts"]}
            answer, trace = run_agent(
                llm, system, question["question"], tools, dispatch,
                max_turns=ctx.get("agent_max_turns", 14))
            graded = judge_key_facts(llm, question["question"], answer, facts)
            rows.append({
                "id": question["id"],
                "answer": answer,
                "coverage": graded["coverage"],
                "verdicts": graded["verdicts"],
                "trace": trace.as_dict(),
            })
    return {
        "mode": "agent",
        "n": len(rows),
        "coverage_mean": metrics.mean([r["coverage"] for r in rows]),
        "token_ledger": llm.ledger.as_dict(),
        "per_question": rows,
    }


_MCP_TOOL_ALIASES = {
    "atlas_query": "query_graph",
    "atlas_context": "get_context",
    "atlas_symbol_neighbors": "symbol_neighbors",
    "atlas_trace": "trace_calls",
    "atlas_read": "read_file_excerpt",
}


def resolve_tool(session: McpSession, name: str) -> dict[str, Any] | None:
    """Map an agent-facing tool name onto the server registry.

    The LLM sees ``atlas_*`` aliases while the MCP server exposes canonical
    names such as ``query_graph``; accept either shape if the server happens
    to list it directly.
    """
    target = _MCP_TOOL_ALIASES.get(name, name)
    return session.find_tool(target) or session.find_tool(name)


def _map_tool_args(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
    target = _MCP_TOOL_ALIASES.get(name, name)
    text = arguments.get("text") or arguments.get("query") or arguments.get("from")
    args: dict[str, Any] = {}
    if target == "query_graph":
        args = {"text": str(text),
                "limit": int(arguments.get("limit") or 20),
                "include_files": True}
    elif target == "get_context":
        args = {"target": {"kind": "query", "query": str(text)}}
    elif target == "symbol_neighbors":
        args = {"qname": str(arguments.get("qname", ""))}
    elif target == "trace_calls":
        args = {"from": str(text),
                "direction": arguments.get("direction", "both")}
    elif target == "read_file_excerpt":
        line = int(arguments.get("line", 1) or 1)
        args = {"file": str(arguments.get("file", "")),
                "selector": {"kind": "context", "line": line,
                             "before": 5, "after": 30}}
    return args


def _stringify(payload: Any) -> str:
    return json.dumps(payload)[:8000] if not isinstance(payload, str) else payload[:8000]


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def run(ctx: dict[str, Any]) -> dict[str, Any]:
    data_path = ctx.get("crosstool_data") or str(
        Path(ctx.get("benchmarks_root", ".")) / "data" / "crosstool_erpnext.json")
    with open(data_path) as handle:
        spec = json.load(handle)

    repo = ensure_repo(ctx, spec.get("repo", {}))

    if ctx.get("verify_anchors"):
        return {"suite": "crosstool", "anchor_verification":
                verify_anchors(spec, repo)}

    work_dir = Path(ctx["work_dir"])
    work_dir.mkdir(parents=True, exist_ok=True)
    db = str(work_dir / "crosstool-worldtree.db")
    cli = AtlasCli(binary=ctx["atlas"], repo=repo, db=db,
                   timeout_s=ctx.get("timeout_s", 1800),
                   debug=ctx.get("debug", False))
    if not ctx.get("skip_build"):
        print(f"[crosstool] building graph for {repo}", flush=True)
        cli.build()
        print("[crosstool] build done", flush=True)
    per_query_limit = int(ctx.get("per_query_limit", 20))

    rows: list[dict[str, Any]] = []
    coverages: list[float] = []
    started = time.monotonic()
    for index, question in enumerate(spec["questions"], start=1):
        print(f"[crosstool] question {index}/{len(spec['questions'])} "
              f"{question['id']}", flush=True)
        hits = collect_hits(cli, question.get("queries", [question["id"]]),
                            per_query_limit)
        covered = [f["id"] for f in question["key_facts"]
                   if fact_covered(f, hits)]
        coverage = len(covered) / len(question["key_facts"])
        coverages.append(coverage)
        rows.append({
            "id": question["id"],
            "question": question["question"],
            "coverage": coverage,
            "covered_facts": covered,
            "hit_files": hits["files"][:40],
            "hit_symbols": hits["symbols"][:40],
        })
    retrieval_seconds = time.monotonic() - started

    report: dict[str, Any] = {
        "suite": "crosstool",
        "repo": repo,
        "ref": ctx.get("crosstool_ref") or spec.get(
            "repo", {}).get("default_ref"),
        "n_questions": len(spec["questions"]),
        "mode": "retrieval-first",
        "key_fact_coverage": metrics.mean(coverages),
        "per_question": rows,
        "retrieval_seconds": round(retrieval_seconds, 3),
        "note": ("Anchor-glob matching; run --verify-anchors before "
                 "trusting scores. Question set is ours, modeled on "
                 "graphify's ERPNext crosstool suite."),
    }

    if ctx.get("baseline"):
        print("[crosstool] computing grep baseline", flush=True)
        report["baseline_grep_coverage"] = baseline_coverage(spec, repo)

    if ctx.get("agent"):
        llm = ctx.get("llm")
        if llm is None or not llm.available():
            report["agent"] = {"skipped": "agent mode needs --llm flags/env"}
        else:
            report["agent"] = agent_coverage(repo, db, ctx, spec, llm)

    return report
