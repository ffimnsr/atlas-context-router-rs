"""LongMemEval-S suite: session-level recall@k + optional QA over Atlas memory.

Dataset facts verified against the upstream ``longmemeval_s`` file:

- the top level is a list of 500 question items;
- ``haystack_session_ids``, ``haystack_sessions``, and ``haystack_dates`` are
  parallel lists;
- gold evidence is ``answer_session_ids`` (1-6 sessions), not a single
  synthetic ``needle_session_id``;
- every session is a list of ``{role, content}`` turns, and some turns carry a
  ``has_answer`` flag that must not leak into the stored memory.

Each haystack session is ingested as one memory row (topic ``lme-<question
id>``), so ``memory recall --limit k`` returns k sessions and recall@k is
measured at the session level the dataset defines. QA accuracy needs one
OpenAI-compatible model and is skipped without ``--with-qa``.

Atlas surface: ``atlas --repo <scratch> memory store|recall``, isolated from
the developer's real ``.atlas/``.
"""

from __future__ import annotations

import json
import random
import time
from pathlib import Path
from typing import Any

from lib import datasets, metrics
from lib.atlas_cli import AtlasCli
from lib.judge import LlmClient, judge_answer_correct
from lib.memory_ingest import open_memory_store
from lib.progress import Progress

SESSION_TAG = "session:"


# ---------------------------------------------------------------------------
# Dataset parsing
# ---------------------------------------------------------------------------

def load_items(path: str) -> list[dict[str, Any]]:
    with open(path) as handle:
        data = json.load(handle)
    if not isinstance(data, list):
        raise ValueError(f"unexpected LongMemEval layout at {path}; "
                         "expected a JSON list of items")
    return data


def _sessions(
    item: dict[str, Any],
) -> list[tuple[str, str, list[dict[str, Any]]]]:
    """Return ``(session_id, date, turns)`` for every haystack session."""
    sessions: list[tuple[str, str, list[dict[str, Any]]]] = []
    ids = item.get("haystack_session_ids") or []
    dates = item.get("haystack_dates") or []
    raw = item.get("haystack_sessions") or []
    for index, session in enumerate(raw):
        if not isinstance(session, list):
            continue
        session_id = str(ids[index]) if index < len(ids) and ids[index] else f"s{index}"
        date = str(dates[index]) if index < len(dates) and dates[index] else ""
        sessions.append((session_id, date, session))
    return sessions


def _session_text(session_id: str, date: str,
                  turns: list[dict[str, Any]]) -> str:
    header = f"[session {session_id}]"
    if date:
        header += f" {date}"
    lines = [header]
    for turn in turns:
        if not isinstance(turn, dict):
            continue
        role = str(turn.get("role") or "unknown")
        content = turn.get("content")
        if isinstance(content, str) and content.strip():
            lines.append(f"{role}: {content.strip()}")
    return "\n".join(lines).strip()


def gold_session_ids(item: dict[str, Any]) -> list[str]:
    """Dataset evidence sessions; tolerate the legacy single-needle field."""
    raw = item.get("answer_session_ids")
    if isinstance(raw, str):
        raw = [raw]
    gold = [str(value) for value in (raw or []) if value]
    if not gold and item.get("needle_session_id"):
        gold = [str(item["needle_session_id"])]
    return gold


def question_type(item: dict[str, Any]) -> str:
    return str(item.get("question_type") or "unknown")


# ---------------------------------------------------------------------------
# Ingest / recall helpers
# ---------------------------------------------------------------------------

def ingest_item(store: Any, item: dict[str, Any]) -> dict[str, Any]:
    qid = str(item.get("question_id", "unknown"))
    topic = f"lme-{qid}"
    sessions_stored = 0
    turns_stored = 0
    started = time.monotonic()
    for session_id, date, turns in _sessions(item):
        text = _session_text(session_id, date, turns)
        if not text:
            continue
        store(text, topic, [f"{SESSION_TAG}{session_id}", "longmemeval", f"q:{qid}"])
        sessions_stored += 1
        turns_stored += len(turns)
    return {"question_id": qid, "sessions_stored": sessions_stored,
            "turns_stored": turns_stored,
            "duration_ms": (time.monotonic() - started) * 1000.0}


def recall_records(cli: AtlasCli, question: str, topic: str,
                   topk: int, hybrid: bool = False) -> list[dict[str, Any]]:
    """Recall rows as ``{session_id, body}``; one CLI call per question."""
    result = cli.memory_recall(question, topic=topic, limit=topk,
                               hybrid=hybrid)
    data = result.data()
    records = data.get("results") if isinstance(data, dict) else data
    rows: list[dict[str, Any]] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text") or ""
        rows.append({
            "session_id": _session_from_memory(memory),
            "body": str(body).strip(),
        })
    return rows


def recall_sessions(cli: AtlasCli, question: str, topic: str,
                    topk: int, hybrid: bool = False) -> list[str]:
    sessions: list[str] = []
    for row in recall_records(cli, question, topic, topk, hybrid):
        sid = row["session_id"]
        if sid and sid not in sessions:
            sessions.append(sid)
    return sessions


def _session_from_memory(memory: dict[str, Any]) -> str | None:
    tags = memory.get("tags") or []
    if isinstance(tags, str):
        tags = [tags]
    for tag in tags:
        if str(tag).startswith(SESSION_TAG):
            return str(tag)[len(SESSION_TAG):]
    return None


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def _ingest_items(ctx: dict[str, Any], cli: AtlasCli,
                  sample: list[dict[str, Any]],
                  ) -> tuple[list[dict[str, Any]], str, float]:
    surface = str(ctx.get("longmemeval_ingest_surface") or "mcp")
    started = time.monotonic()
    stats: list[dict[str, Any]] = []
    reporter = Progress("longmemeval ingest", len(sample), every_pct=10)
    reporter.start(f"{len(sample)} items, {surface} surface")
    with open_memory_store(ctx, cli, "longmemeval_ingest_surface",
                           "--longmemeval-ingest-surface") as (store, surface):
        for index, item in enumerate(sample, start=1):
            stats.append(ingest_item(store, item))
            done = sum(entry["sessions_stored"] for entry in stats)
            reporter.update(index, f"{done} sessions")
    reporter.done(f"{sum(entry['sessions_stored'] for entry in stats)} sessions")
    return stats, surface, time.monotonic() - started


def run(ctx: dict[str, Any]) -> dict[str, Any]:
    topk: int = ctx.get("topk", 10)
    n_items = ctx.get("n")
    if n_items is None:
        n_items = 50   # graphify LongMemEval-S English subset size
    seed: int = ctx.get("seed", 42)
    scratch = Path(ctx["scratch_dir"]) / ctx.get("run_id", "") / "longmemeval-repo"
    scratch.mkdir(parents=True, exist_ok=True)

    dataset = datasets.ensure_dataset(
        "longmemeval_s", ctx["datasets_dir"],
        force=bool(ctx.get("force_datasets")))
    items = load_items(dataset)
    rng = random.Random(seed)
    sample = items if n_items <= 0 or len(items) <= n_items else (
        rng.sample(items, n_items))

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    ingest_stats, ingest_surface, ingest_seconds = _ingest_items(
        ctx, cli, sample)

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    rows: list[dict[str, Any]] = []
    recalls: list[float] = []
    hits: list[float] = []
    recall_by_type: dict[str, list[float]] = {}
    progress = Progress("longmemeval recall", len(sample), every_pct=5)
    progress.start(f"top-{topk}, lexical"
                   + (", hybrid" if ctx.get("hybrid") else ""))
    for index, item in enumerate(sample, start=1):
        qid = str(item.get("question_id", "unknown"))
        question = str(item.get("question", ""))
        gold = gold_session_ids(item)
        retrieved_rows = recall_records(
            cli, question, f"lme-{qid}", topk,
            hybrid=bool(ctx.get("hybrid")))
        retrieved: list[str] = []
        for entry in retrieved_rows:
            sid = entry["session_id"]
            if sid and sid not in retrieved:
                retrieved.append(sid)
        recall = metrics.recall_at_k(retrieved, gold, topk)
        row: dict[str, Any] = {
            "question_id": qid,
            "question_type": question_type(item),
            "question": question,
            "gold_session_ids": gold,
            "retrieved_sessions": retrieved,
            "recall_at_k": recall,
            "session_hit_at_k": metrics.exact_hit(retrieved, gold, k=topk),
        }
        if recall is not None:
            recalls.append(recall)
            hits.append(row["session_hit_at_k"])
            recall_by_type.setdefault(row["question_type"], []).append(recall)
        if llm is not None and llm.available():
            answer = _answer_with_context(
                llm, question, [entry["body"] for entry in retrieved_rows], topk)
            judged = judge_answer_correct(
                llm, question, answer, str(item.get("answer", "")))
            row["generated_answer"] = answer
            row["gold_answer"] = str(item.get("answer", ""))
            row["correct"] = judged["correct"]
        rows.append(row)
        progress.update(index, f"{qid} {question[:50]}")
    progress.done(f"session_recall@{topk}={metrics.mean(recalls):.3f}")

    report: dict[str, Any] = {
        "suite": "longmemeval",
        "dataset": "LongMemEval_S.json",
        "granularity": "session",
        "n_items": len(sample),
        "topk": topk,
        "seed": seed,
        "hybrid": bool(ctx.get("hybrid")),
        "ingest": {
            "surface": ingest_surface,
            "items": len(sample),
            "sessions": sum(entry["sessions_stored"] for entry in ingest_stats),
            "turns": sum(entry["turns_stored"] for entry in ingest_stats),
            "seconds": round(ingest_seconds, 3),
            "llm_credits": 0,
        },
        "session_recall_at_k_mean": metrics.mean(recalls),
        "session_hit_rate_at_k": metrics.mean(hits),
        "recall_by_type": {
            name: metrics.mean(values) for name, values in sorted(recall_by_type.items())
        },
        "per_item": rows,
    }
    if llm is not None and llm.available():
        correct = [row["correct"] for row in rows if "correct" in row]
        report["qa"] = {
            "graded": len(correct),
            "accuracy": metrics.mean([1.0 if value else 0.0 for value in correct]),
            "token_ledger": llm.ledger.as_dict(),
        }
    else:
        report["qa"] = {"graded": 0,
                        "skipped": "no LLM configured (pass --with-qa)"}
    return report


def _answer_with_context(llm: LlmClient, question: str, texts: list[str],
                         topk: int) -> str:
    context = "\n\n".join(texts[:topk]) or "(nothing retrieved)"
    system = (
        "Answer the question using ONLY the provided conversation "
        "sessions. Reply with the short answer only; no explanation; if "
        "not present, reply exactly: Not mentioned."
    )
    return llm.complete_text(
        system, f"Sessions:\n{context}\n\nQuestion: {question}")
