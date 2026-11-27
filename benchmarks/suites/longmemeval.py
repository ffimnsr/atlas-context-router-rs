"""LongMemEval-S suite: needle retrieval + QA accuracy over Atlas memory.

Mirrors the LongMemEval-S rows in graphify's BENCHMARKS.md (n=50 English
subset, seed 42) and the OpenViking RAG accuracy metric.

Each item is a haystack of sessions plus one needle session holding the
answer. Sessions are ingested one turn per memory row, scoped by the topic
``lme-<question_id>`` so recall never leaks across items. Metrics: needle
session hit in top-k (session-level recall@k) and, with an LLM configured,
QA accuracy judged against the gold answer.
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
from lib.progress import Progress

SESSION_TAG = "session:"


def load_items(path: str) -> list[dict[str, Any]]:
    with open(path) as handle:
        data = json.load(handle)
    if not isinstance(data, list):
        raise ValueError(f"unexpected LongMemEval layout at {path}; "
                         "expected a JSON list of items")
    return data


def _sessions(item: dict[str, Any]) -> list[tuple[str, list[dict[str, Any]]]]:
    """Returns (session_id, turns) for every haystack session."""
    sessions: list[tuple[str, list[dict[str, Any]]]] = []
    ids = item.get("haystack_session_ids") or []
    raw = item.get("haystack_sessions") or []
    for index, session in enumerate(raw):
        session_id = str(ids[index]) if index < len(ids) and ids[index] else f"s{index}"
        sessions.append((session_id, session))
    return sessions


def ingest_item(cli: AtlasCli, item: dict[str, Any]) -> dict[str, Any]:
    qid = str(item.get("question_id", "unknown"))
    topic = f"lme-{qid}"
    stored = 0
    started = time.monotonic()
    for session_id, turns in _sessions(item):
        for index, turn in enumerate(turns):
            role = turn.get("role", "")
            content = turn.get("content", "")
            if not str(content).strip():
                continue
            cli.memory_store(
                text=f"[{session_id}:{index}] {role}: {content}",
                topic=topic,
                tags=[f"{SESSION_TAG}{session_id}", "longmemeval", f"q:{qid}"],
            )
            stored += 1
    return {"question_id": qid, "turns_stored": stored,
            "duration_ms": (time.monotonic() - started) * 1000.0}


def recall_sessions(cli: AtlasCli, question: str, topic: str,
                    topk: int) -> list[str]:
    data = cli.memory_recall(question, topic=topic, limit=topk).data()
    records = data.get("results") if isinstance(data, dict) else data
    sessions: list[str] = []
    for record in records or []:
        sid = _session_from_record(record)
        if sid and sid not in sessions:
            sessions.append(sid)
    return sessions


def _session_from_record(record: dict[str, Any]) -> str | None:
    # Recall rows nest the record under "memory".
    record = record.get("memory") or record
    tags = record.get("tags") or []
    if isinstance(tags, str):
        tags = [tags]
    for tag in tags:
        if str(tag).startswith(SESSION_TAG):
            return str(tag)[len(SESSION_TAG):]
    return None


def run(ctx: dict[str, Any]) -> dict[str, Any]:
    topk: int = ctx.get("topk", 10)
    n_items: int = ctx.get("n", 50)
    seed: int = ctx.get("seed", 42)
    scratch = Path(ctx["scratch_dir"]) / ctx.get("run_id", "") / "longmemeval-repo"
    scratch.mkdir(parents=True, exist_ok=True)

    dataset = datasets.ensure_dataset(
        "longmemeval_s", ctx["datasets_dir"],
        force=bool(ctx.get("force_datasets")))
    items = load_items(dataset)
    rng = random.Random(seed)
    sample = items if n_items <= 0 else (
        items if len(items) <= n_items else rng.sample(items, n_items))

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    rows: list[dict[str, Any]] = []
    ingest_stats: list[dict[str, Any]] = []
    ingest_seconds = 0.0
    needle_hits: list[float] = []
    progress = Progress("longmemeval items", len(sample), every_pct=10)
    progress.start(f"top-{topk}, one haystack per item")
    for item in sample:
        stats = ingest_item(cli, item)
        ingest_stats.append(stats)
        ingest_seconds += stats["duration_ms"] / 1000.0
        qid = stats["question_id"]
        question = str(item.get("question", ""))
        gold = str(item.get("answer", ""))
        needle = str(item.get("needle_session_id", ""))

        retrieved = recall_sessions(cli, question, f"lme-{qid}", topk)
        hit = metrics.exact_hit(retrieved, [needle], k=topk)
        needle_hits.append(hit)
        row: dict[str, Any] = {
            "question_id": qid,
            "question": question,
            "needle_session_id": needle,
            "retrieved_sessions": retrieved,
            "needle_hit": hit,
        }
        if llm is not None and llm.available():
            answer = _answer_with_context(llm, cli, question, qid, topk)
            judged = judge_answer_correct(llm, question, answer, gold)
            row["generated_answer"] = answer
            row["gold"] = gold
            row["correct"] = judged["correct"]
        rows.append(row)
        progress.update(len(rows), f"{stats['turns_stored']} turns, qid {qid}")
    progress.done(f"needle_recall@{topk}="
                  f"{metrics.mean(needle_hits):.3f}")

    report: dict[str, Any] = {
        "suite": "longmemeval",
        "dataset": "LongMemEval_S.json",
        "n_items": len(sample),
        "topk": topk,
        "seed": seed,
        "ingest": {
            "turns": sum(s["turns_stored"] for s in ingest_stats),
            "seconds": round(ingest_seconds, 3),
        },
        "needle_recall_at_k": metrics.mean(needle_hits),
        "per_item": rows,
    }
    if llm is not None and llm.available():
        correct = [r["correct"] for r in rows if "correct" in r]
        report["qa"] = {
            "graded": len(correct),
            "accuracy": metrics.mean(correct),
            "token_ledger": llm.ledger.as_dict(),
        }
    else:
        report["qa"] = {"graded": 0,
                        "skipped": "no LLM configured (pass --with-qa)"}
    return report


def _answer_with_context(llm: LlmClient, cli: AtlasCli, question: str,
                         qid: str, topk: int) -> str:
    data = cli.memory_recall(question, topic=f"lme-{qid}",
                            limit=topk).data()
    records = data.get("results") if isinstance(data, dict) else data
    texts: list[str] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text")
        if isinstance(body, str) and body.strip():
            texts.append(body.strip())
    context = "\n".join(texts[:topk]) or "(nothing retrieved)"
    system = (
        "Answer the question using ONLY the provided conversation "
        "memories. Reply with the short answer only; no explanation; if "
        "not present, reply exactly: Not mentioned."
    )
    return llm.complete_text(
        system, f"Memories:\n{context}\n\nQuestion: {question}")
