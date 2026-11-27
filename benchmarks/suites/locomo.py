"""LOCOMO suite: recall@10 + optional QA accuracy over Atlas memory.

Mirrors the LOCOMO rows in graphify's BENCHMARKS.md (n=300 sampled from
locomo10.json with seed 42) and the OpenViking RAG LOCOMO metric set.

Pipeline: flatten every session of a conversation, ingest each dialog turn
as one memory row (topic ``locomo-<conv id>`` scopes recall to that
conversation), then for each sampled QA pair recall the top-k memories and
score gold-evidence recall; optionally generate an answer from the retrieved
context and grade it with the key-fact coverage judge.

Dataset quirks handled here, verified against the upstream locomo10.json:

- ``conversation`` is a dict whose keys are ``session_<n>`` lists mixed with
  ``session_<n>_date_time`` strings, not a flat turn list;
- conversation ids live in ``sample_id``;
- turn ids live in ``dia_id`` (``D1:3``), and evidence entries may pack
  several ids into one string (``"D8:6; D9:17"``, ``"D9:1 D4:4 D4:6"``);
- a few evidence ids are zero padded (``D30:05``) or absent from the corpus,
  so ids are canonicalized and unresolvable gold ids are reported instead of
  silently deflating recall;
- category 5 questions are adversarial and carry ``adversarial_answer``
  instead of ``answer``, so they count toward recall but never toward QA
  accuracy.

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
from lib.atlas_mcp import McpSession
from lib.judge import LlmClient, judge_key_facts
from lib.progress import Progress

TURN_ID_RE = re.compile(r"\[([^\[\]]+)\]")
SESSION_KEY_RE = re.compile(r"^session_(\d+)$")
DIA_ID_RE = re.compile(r"D(\d+):0*(\d+)")


# ---------------------------------------------------------------------------
# LOCOMO dataset parsing
# ---------------------------------------------------------------------------

def _canonical_dia_id(value: str) -> str:
    """Normalize ``D30:05`` to ``D30:5``; leave non-dia ids untouched."""
    text = str(value).strip()
    match = DIA_ID_RE.fullmatch(text)
    if match:
        return f"D{int(match.group(1))}:{int(match.group(2))}"
    return text


def _conversation_id(conv: dict[str, Any]) -> str:
    for key in ("sample_id", "conversation_id", "id"):
        value = conv.get(key)
        if value:
            return str(value)
    return "unknown"


def _sessions(
    conv: dict[str, Any],
) -> list[tuple[int, str, list[dict[str, Any]]]]:
    """Return ``(session_number, date, turns)`` sorted by session number."""
    conversation = conv.get("conversation")
    sessions: list[tuple[int, str, list[dict[str, Any]]]] = []
    if isinstance(conversation, dict):
        keyed: list[tuple[int, str]] = []
        for key in conversation:
            match = SESSION_KEY_RE.match(str(key))
            if match:
                keyed.append((int(match.group(1)), str(key)))
        for number, key in sorted(keyed):
            turns = conversation.get(key)
            if not isinstance(turns, list):
                continue
            date = (conversation.get(f"{key}_date_time")
                    or conversation.get(f"session_date_{number}") or "")
            sessions.append((number, str(date), turns))
    elif isinstance(conversation, list):
        sessions.append((0, "", conversation))
    return sessions


def _turn_id(turn: dict[str, Any], index: int, session_number: int) -> str:
    for key in ("dia_id", "turn_id", "id"):
        value = turn.get(key)
        if value:
            return _canonical_dia_id(str(value))
    return f"turn{session_number}:{index}"


def _turn_text(turn: dict[str, Any], date: str = "") -> str:
    """Turn body: ``Speaker (session date): text [image: caption]``."""
    speaker = turn.get("speaker") or turn.get("role")
    text = turn.get("text") or turn.get("content")
    caption = turn.get("blip_caption")
    parts: list[str] = []
    if isinstance(text, str) and text.strip():
        parts.append(text.strip())
    if isinstance(caption, str) and caption.strip():
        parts.append(f"[image: {caption.strip()}]")
    body = " ".join(parts)
    prefix: list[str] = []
    if speaker:
        prefix.append(str(speaker))
    if date:
        prefix.append(f"({date})")
    if prefix:
        head = " ".join(prefix)
        body = f"{head}: {body}" if body else head
    return body


def _loop_values(raw: Any) -> list[Any]:
    if isinstance(raw, dict):
        return list(raw.values())
    if isinstance(raw, (str, int, float)):
        return [raw]
    return list(raw or [])


def _evidence_ids(qa: dict[str, Any]) -> list[str]:
    """Gold evidence ids, split out of packed strings and canonicalized."""
    raw = qa.get("evidence_id") or qa.get("evidence") or []
    out: list[str] = []
    seen: set[str] = set()
    for item in _loop_values(raw):
        if isinstance(item, dict):
            pieces = [item.get(key) for key in
                      ("turn_id", "id", "evidence_id", "dia_id")]
            pieces = [str(piece) for piece in pieces if piece]
        else:
            pieces = [str(item)]
        for piece in pieces:
            for token in re.split(r"[;,\s]+", piece.strip()):
                if not token or not DIA_ID_RE.fullmatch(token):
                    # Upstream carries noise tokens like "D" or "D:11:26";
                    # they are not turn citations.
                    continue
                canonical = _canonical_dia_id(token)
                if canonical not in seen:
                    seen.add(canonical)
                    out.append(canonical)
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

def ingest_conversation(store: Any, conv: dict[str, Any]) -> dict[str, Any]:
    """Ingest one conversation through a ``store(text, topic, tags)`` callable.

    ``store`` is an MCP-backed or CLI-backed writer; the suite uses MCP so a
    single server process owns the session store across all 5k+ turns.
    """
    conv_id = _conversation_id(conv)
    topic = f"locomo-{conv_id}"
    stored = 0
    turn_ids: set[str] = set()
    started = time.monotonic()
    for session_number, date, turns in _sessions(conv):
        for index, turn in enumerate(turns):
            if not isinstance(turn, dict):
                continue
            tid = _turn_id(turn, index, session_number)
            text = _turn_text(turn, date)
            if not text:
                continue
            store(f"[{tid}] {text}", topic,
                  [f"turn:{tid}", "locomo", f"conv:{conv_id}"])
            stored += 1
            turn_ids.add(tid)
    return {"conversation_id": conv_id, "turns_stored": stored,
            "turn_ids": turn_ids,
            "duration_ms": (time.monotonic() - started) * 1000.0}


def _cli_store(cli: AtlasCli) -> Any:
    def store(text: str, topic: str, tags: list[str]) -> None:
        cli.memory_store(text=text, topic=topic, tags=tags)
    return store


def _mcp_store(session: McpSession) -> Any:
    def store(text: str, topic: str, tags: list[str]) -> None:
        session.call_tool("memory_store", {
            "text": text, "topic": topic, "scope": "project",
            "tags": tags,
        })
    return store


def _ingest_surface(ctx: dict[str, Any], cli: AtlasCli,
                    conversations: list[dict[str, Any]],
                    ) -> tuple[list[dict[str, Any]], str, float]:
    """Ingest all conversations; MCP by default, CLI as an explicit option."""
    surface = str(ctx.get("locomo_ingest_surface") or "mcp")
    started = time.monotonic()
    stats: list[dict[str, Any]] = []
    reporter = Progress("locomo ingest", len(conversations), every_pct=10)
    reporter.start(f"{len(conversations)} conversations, {surface} surface")
    if surface == "cli":
        store = _cli_store(cli)
        for index, conv in enumerate(conversations, start=1):
            stats.append(ingest_conversation(store, conv))
            done = sum(item["turns_stored"] for item in stats)
            reporter.update(index, f"{done} turns")
    else:
        session = McpSession(
            binary=cli.binary, repo=cli.repo,
            timeout_s=ctx.get("timeout_s", 600))
        try:
            session.start()
            names = {name.lower() for name in session.tool_names()}
            if "memory_store" not in names:
                raise RuntimeError(
                    "atlas MCP server does not expose memory_store; "
                    "pass --locomo-ingest-surface cli")
            store = _mcp_store(session)
            for index, conv in enumerate(conversations, start=1):
                stats.append(ingest_conversation(store, conv))
                done = sum(item["turns_stored"] for item in stats)
                reporter.update(index, f"{done} turns")
        finally:
            session.stop()
    reporter.done(f"{sum(item['turns_stored'] for item in stats)} turns")
    return stats, surface, time.monotonic() - started


def recall_records(cli: AtlasCli, question: str, topic: str,
                   topk: int, hybrid: bool = False) -> list[dict[str, Any]]:
    """Recall rows as ``{turn_id, body}``; one CLI call per question."""
    result = cli.memory_recall(question, topic=topic, limit=topk,
                               hybrid=hybrid)
    data = result.data()
    records = data.get("results") if isinstance(data, dict) else data
    rows: list[dict[str, Any]] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text") or ""
        rows.append({
            "turn_id": _turn_from_memory(memory),
            "body": str(body).strip(),
        })
    return rows


def recall_turn_ids(cli: AtlasCli, question: str, topic: str,
                    topk: int, hybrid: bool = False) -> list[str]:
    return [row["turn_id"] for row in
            recall_records(cli, question, topic, topk, hybrid)
            if row["turn_id"]]


def _turn_from_memory(memory: dict[str, Any]) -> str | None:
    tags = memory.get("tags") or []
    if isinstance(tags, str):
        tags = [tags]
    for tag in tags:
        if str(tag).startswith("turn:"):
            return _canonical_dia_id(str(tag)[5:])
    text = memory.get("text") or memory.get("body") or ""
    match = TURN_ID_RE.match(str(text).strip())
    if match:
        return _canonical_dia_id(match.group(1))
    return None


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def run(ctx: dict[str, Any]) -> dict[str, Any]:
    topk: int = ctx.get("topk", 10)
    n_questions = ctx.get("n")
    if n_questions is None:
        n_questions = 300   # graphify BENCHMARKS.md LOCOMO sample size
    seed: int = ctx.get("seed", 42)
    scratch = Path(ctx["scratch_dir"]) / ctx.get("run_id", "") / "locomo-repo"
    scratch.mkdir(parents=True, exist_ok=True)

    dataset = datasets.ensure_dataset("locomo", ctx["datasets_dir"],
                                      force=bool(ctx.get("force_datasets")))
    conversations = load_conversations(dataset)

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    ingest_stats, ingest_surface, ingest_seconds = _ingest_surface(
        ctx, cli, conversations)
    turn_ids_by_conv = {
        stats["conversation_id"]: stats["turn_ids"] for stats in ingest_stats}

    all_qa: list[dict[str, Any]] = []
    unresolvable_total = 0
    for conv in conversations:
        conv_id = _conversation_id(conv)
        turn_ids = turn_ids_by_conv.get(conv_id, set())
        for qa in conv.get("qa", []):
            evidence = _evidence_ids(qa)
            if not evidence:
                continue
            resolvable = [eid for eid in evidence if eid in turn_ids]
            unresolvable = len(evidence) - len(resolvable)
            unresolvable_total += unresolvable
            if not resolvable:
                continue
            all_qa.append({
                "conv_id": conv_id,
                "question": qa.get("question", ""),
                "answers": _gold_answers(qa),
                "evidence": resolvable,
                "unresolvable_evidence": unresolvable,
                "category": _category(qa),
            })
    rng = random.Random(seed)
    sample = all_qa if n_questions <= 0 or len(all_qa) <= n_questions else (
        rng.sample(all_qa, n_questions))

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    qa_rows: list[dict[str, Any]] = []
    recall_scores: list[float] = []
    recall_by_category: dict[int, list[float]] = {}
    answerable_scores: list[float] = []
    qa_skipped_unanswerable = 0
    recall_progress = Progress("locomo recall", len(sample), every_pct=5)
    recall_progress.start(f"top-{topk}, lexical"
                          + (", hybrid" if ctx.get("hybrid") else ""))
    for index, item in enumerate(sample, start=1):
        rows = recall_records(cli, item["question"],
                              f"locomo-{item['conv_id']}", topk,
                              hybrid=bool(ctx.get("hybrid")))
        recalls = [row["turn_id"] for row in rows if row["turn_id"]]
        hit = metrics.recall_at_k(recalls, item["evidence"], topk)
        if hit is not None:
            recall_scores.append(hit)
            recall_by_category.setdefault(item["category"], []).append(hit)
            if item["answers"]:
                answerable_scores.append(hit)
        row: dict[str, Any] = {
            "conv_id": item["conv_id"],
            "question": item["question"],
            "category": item["category"],
            "answerable": bool(item["answers"]),
            "unresolvable_evidence": item["unresolvable_evidence"],
            "evidence": item["evidence"],
            "retrieved_turn_ids": recalls,
            "recall_at_k": hit,
        }
        if llm is not None and llm.available():
            if not item["answers"]:
                qa_skipped_unanswerable += 1
                row["qa_skipped"] = "no gold answer (adversarial)"
            else:
                answer = _answer_with_context(
                    llm, item["question"],
                    [entry["body"] for entry in rows], topk,
                    category=item["category"])
                facts = {str(i + 1): gold
                         for i, gold in enumerate(item["answers"])}
                graded = judge_key_facts(llm, item["question"], answer, facts)
                row["generated_answer"] = answer
                row["qa_coverage"] = graded["coverage"]
                row["qa_verdicts"] = graded["verdicts"]
                row["token_f1"] = metrics.token_f1(answer, item["answers"])
        qa_rows.append(row)
        recall_progress.update(index, item["question"][:60])
    recall_progress.done(f"recall@{topk}={metrics.mean(recall_scores):.3f}")

    report: dict[str, Any] = {
        "suite": "locomo",
        "dataset": "locomo10.json",
        "granularity": "dialog_turn",
        "n_questions": len(sample),
        "topk": topk,
        "seed": seed,
        "hybrid": bool(ctx.get("hybrid")),
        "ingest": {
            "surface": ingest_surface,
            "conversations": len(conversations),
            "turns": sum(stats["turns_stored"] for stats in ingest_stats),
            "seconds": round(ingest_seconds, 3),
            "llm_credits": 0,
        },
        "evidence_unresolvable": unresolvable_total,
        "recall_at_k_mean": metrics.mean(recall_scores),
        "recall_answerable_at_k_mean": metrics.mean(answerable_scores),
        "recall_by_category": {
            str(category): metrics.mean(scores)
            for category, scores in sorted(recall_by_category.items())
        },
        "per_question": qa_rows,
    }
    if llm is not None and llm.available():
        coverages = [r["qa_coverage"] for r in qa_rows if "qa_coverage" in r]
        f1s = [r["token_f1"] for r in qa_rows if "token_f1" in r]
        report["qa"] = {
            "graded": len(coverages),
            "skipped_unanswerable": qa_skipped_unanswerable,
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
    """Gold answers; adversarial rows carry no ``answer`` on purpose."""
    raw = qa.get("answer")
    values = raw if isinstance(raw, list) else [raw]
    out = [str(value).strip() for value in values
           if value is not None and str(value).strip()]
    return out


def _category(qa: dict[str, Any]) -> int:
    """LOCOMO question category 1-5; 0 when absent (instruction fallback)."""
    try:
        return int(qa.get("category", 0))
    except (TypeError, ValueError):
        return 0


def _answer_with_context(llm: LlmClient, question: str, texts: list[str],
                         topk: int, category: int = 0) -> str:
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
