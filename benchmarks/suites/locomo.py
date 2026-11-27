"""LOCOMO suite: recall@10 + optional QA accuracy over Atlas memory.

Mirrors the LOCOMO rows in graphify's BENCHMARKS.md (n=300 sampled from
locomo10.json with seed 42) and the OpenViking RAG LOCOMO metric set.

Pipeline: ingest each conversation turn as one memory row (topic
``locomo-<conv id>`` scopes recall to that conversation), then for each
sampled QA pair recall the top-k memories and score gold-evidence recall;
optionally generate an answer from the retrieved context and grade it with
the key-fact coverage judge.

Atlas surface: `atlas --repo <scratch> memory store|recall`, isolated from
the developer's real `.atlas/`.
"""

from __future__ import annotations

import json
import random
import re
import time
from pathlib import Path
from typing import Any

from lib import datasets, metrics
from lib.atlas_cli import AtlasCli
from lib.judge import LlmClient, judge_key_facts

TURN_ID_RE = re.compile(r"\[([^\[\]]+)\]")


# ---------------------------------------------------------------------------
# LOCOMO dataset parsing
# ---------------------------------------------------------------------------

def _turn_text(turn: dict[str, Any]) -> str:
    parts: list[str] = []
    for key in ("role", "question", "answer", "text", "content", "user_question"):
        value = turn.get(key)
        if isinstance(value, str) and value.strip():
            prefix = {"role": ""}.get(key, f"{key}: ")
            parts.append(f"{prefix}{value.strip()}" if prefix else value.strip())
    return " ".join(parts).strip()


def _turn_id(turn: dict[str, Any], index: int) -> str:
    for key in ("turn_id", "id"):
        if turn.get(key):
            return str(turn[key])
    return f"turn{index}"


def _evidence_ids(qa: dict[str, Any]) -> list[str]:
    raw = qa.get("evidence_id") or qa.get("evidence") or []
    if isinstance(raw, str):
        raw = [raw]
    if isinstance(raw, dict):
        raw = list(raw.values())
    out: list[str] = []
    for item in raw:
        if isinstance(item, dict):
            # Some LOCOMO releases store evidence as {turn_id / id: ...}.
            for key in ("turn_id", "id", "evidence_id"):
                if item.get(key):
                    out.append(str(item[key]))
                    break
        else:
            out.append(str(item))
    return out


def load_conversations(path: str) -> list[dict[str, Any]]:
    with open(path) as handle:
        data = json.load(handle)
    if isinstance(data, dict):
        for key in ("conversations", "data"):
            if isinstance(data.get(key), list):
                data = data[key]
                break
    if not isinstance(data, list):
        raise ValueError(
            f"unexpected locomo10.json layout at {path}; "
            "expected top-level list of conversations")
    return data


# ---------------------------------------------------------------------------
# Ingest / recall helpers
# ---------------------------------------------------------------------------

def ingest_conversation(cli: AtlasCli, conv: dict[str, Any]) -> dict[str, Any]:
    conv_id = str(conv.get("conversation_id", conv.get("id", "unknown")))
    topic = f"locomo-{conv_id}"
    turns = conv.get("conversation") or []
    stored = 0
    started = time.monotonic()
    for index, turn in enumerate(turns):
        tid = _turn_id(turn, index)
        text = _turn_text(turn)
        if not text:
            continue
        body = f"[{tid}] {text}"
        cli.memory_store(
            text=body, topic=topic,
            tags=[f"turn:{tid}", "locomo", f"conv:{conv_id}"],
        )
        stored += 1
    return {"conversation_id": conv_id, "turns_stored": stored,
            "duration_ms": (time.monotonic() - started) * 1000.0}


def recall_turn_ids(cli: AtlasCli, question: str, topic: str,
                    topk: int, hybrid: bool = False) -> list[str]:
    result = cli.memory_recall(question, topic=topic, limit=topk,
                               hybrid=hybrid)
    data = result.data()
    records = data.get("results") if isinstance(data, dict) else data
    ids: list[str] = []
    for record in records or []:
        tid = _turn_from_record(record)
        if tid:
            ids.append(tid)
    return ids


def _turn_from_record(record: dict[str, Any]) -> str | None:
    # `atlas memory recall --json` rows are
    # {"memory": {"body", "tags", ...}, "relevance_score", ...}.
    record = record.get("memory") or record
    tags = record.get("tags") or []
    if isinstance(tags, str):
        tags = [tags]
    for tag in tags:
        if str(tag).startswith("turn:"):
            return str(tag)[5:]
    text = record.get("text") or record.get("body") or ""
    match = TURN_ID_RE.match(str(text).strip())
    if match:
        return match.group(1)
    return None


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def run(ctx: dict[str, Any]) -> dict[str, Any]:
    topk: int = ctx.get("topk", 10)
    n_questions: int = ctx.get("n", 300)
    seed: int = ctx.get("seed", 42)
    scratch = Path(ctx["scratch_dir"]) / ctx.get("run_id", "") / "locomo-repo"
    scratch.mkdir(parents=True, exist_ok=True)

    dataset = datasets.ensure_dataset("locomo", ctx["datasets_dir"],
                                      force=bool(ctx.get("force_datasets")))
    conversations = load_conversations(dataset)

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    ingest_started = time.monotonic()
    ingest_stats = [ingest_conversation(cli, conv) for conv in conversations]
    ingest_seconds = time.monotonic() - ingest_started

    all_qa = []
    for conv in conversations:
        conv_id = str(conv.get("conversation_id", conv.get("id", "unknown")))
        for qa in conv.get("qa", []):
            evidence = _evidence_ids(qa)
            if not evidence:
                continue
            all_qa.append({
                "conv_id": conv_id,
                "question": qa.get("question", ""),
                "answers": _gold_answers(qa),
                "evidence": evidence,
                "category": _category(qa),
            })
    rng = random.Random(seed)
    sample = all_qa if n_questions <= 0 else (
        all_qa if len(all_qa) <= n_questions
        else rng.sample(all_qa, n_questions))

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    qa_rows: list[dict[str, Any]] = []
    recall_scores: list[float] = []
    for item in sample:
        recalls = recall_turn_ids(cli, item["question"],
                                  f"locomo-{item['conv_id']}", topk,
                                  hybrid=bool(ctx.get("hybrid")))
        hit = metrics.recall_at_k(recalls, item["evidence"], topk)
        if hit is not None:
            recall_scores.append(hit)
        row: dict[str, Any] = {
            "conv_id": item["conv_id"],
            "question": item["question"],
            "evidence": item["evidence"],
            "retrieved_turn_ids": recalls,
            "recall_at_k": hit,
        }
        if llm is not None and llm.available():
            answer = _answer_with_context(
                llm, item["question"], cli, item["conv_id"], topk,
                category=item.get("category", 0))
            facts = {str(i + 1): gold for i, gold in enumerate(item["answers"])}
            graded = judge_key_facts(llm, item["question"], answer, facts)
            row["generated_answer"] = answer
            row["qa_coverage"] = graded["coverage"]
            row["qa_verdicts"] = graded["verdicts"]
            row["token_f1"] = metrics.token_f1(answer, item["answers"])
        qa_rows.append(row)

    report: dict[str, Any] = {
        "suite": "locomo",
        "dataset": "locomo10.json",
        "n_questions": len(sample),
        "topk": topk,
        "seed": seed,
        "hybrid": bool(ctx.get("hybrid")),
        "ingest": {
            "conversations": len(conversations),
            "turns": sum(s["turns_stored"] for s in ingest_stats),
            "seconds": round(ingest_seconds, 3),
            "llm_credits": 0,
        },
        "recall_at_k_mean": metrics.mean(recall_scores),
        "per_question": qa_rows,
    }
    if llm is not None and llm.available():
        coverages = [r["qa_coverage"] for r in qa_rows if "qa_coverage" in r]
        f1s = [r["token_f1"] for r in qa_rows if "token_f1" in r]
        report["qa"] = {
            "graded": len(coverages),
            "accuracy_coverage_mean": metrics.mean(coverages),
            "correct_rate": (sum(1 for c in coverages if c >= 1.0)
                             / len(coverages) if coverages else 0.0),
            "token_f1_mean": metrics.mean(f1s),
            "token_ledger": llm.ledger.as_dict(),
        }
    else:
        report["qa"] = {"graded": 0,
                        "skipped": "no LLM configured (set --with-qa plus "
                                   "ATLAS_BENCH_LLM_BASE_URL / API key env)"}
    return report


def _gold_answers(qa: dict[str, Any]) -> list[str]:
    raw = qa.get("answer")
    if isinstance(raw, str):
        return [raw]
    if isinstance(raw, list):
        return [str(a) for a in raw]
    return []


def _category(qa: dict[str, Any]) -> int:
    """LOCOMO question category 1-4; 0 when absent (instruction fallback)."""
    try:
        return int(qa.get("category", 0))
    except (TypeError, ValueError):
        return 0


def _answer_with_context(llm: LlmClient, question: str, cli: AtlasCli,
                         conv_id: str, topk: int,
                         category: int = 0) -> str:
    data = cli.memory_recall(question, topic=f"locomo-{conv_id}",
                             limit=topk).data()
    records = data.get("results") if isinstance(data, dict) else data
    texts: list[str] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text")
        if isinstance(body, str) and body.strip():
            texts.append(body.strip())
    context = "\n".join(texts[:topk]) or "(nothing retrieved)"
    instruction = CATEGORY_INSTRUCTIONS.get(category, "")
    system = (
        "Answer the question using ONLY the conversation context. "
        + instruction
        + " If the context does not say, reply exactly: Not mentioned."
    )
    return llm.complete_text(system,
                             f"Context:\n{context}\n\nQuestion: {question}")


# Per-category answer instructions, mirroring the OpenViking RAG locomo
# adapter prompts so QA accuracy numbers stay comparable.
CATEGORY_INSTRUCTIONS = {
    1: "Extract the exact factual answer; use the context's exact words "
       "where possible; separate multiple items with commas.",
    2: "Answer the time-related question; pay close attention to dates; "
       "calculate relative time when needed.",
    3: "Reason over the facts in the context and state only your "
       "conclusion (for example Likely yes or Probably no); do not "
       "explain the reasoning.",
    4: "Explain the meaning or significance; focus on what the speakers "
       "imply rather than what they literally say.",
}
