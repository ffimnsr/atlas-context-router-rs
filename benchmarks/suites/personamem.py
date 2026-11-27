"""PersonaMem 32k suite: multi-choice accuracy over Atlas memory context.

PersonaMem tracks a user's evolving preferences across long conversation
sessions. Each question asks which of four assistant replies best fits the
user's history, so the published metric is MCQ letter accuracy — not retrieval
recall and not open-ended QA.

Dataset facts verified against the official MIT release
(``bowen-upenn/PersonaMem``):

- ``shared_contexts_32k.jsonl`` holds one persona context per line as
  ``{context_id: turns}``; a ``system`` turn starts a new session;
- ``questions_32k.csv`` holds 589 questions with ``all_options`` (four reply
  candidates), ``correct_answer`` (``(a)``..``(d)``), and
  ``end_index_in_shared_context``;
- a session document is ``<context_id>_<session_index>`` and gold documents
  are the sessions that start before the question's end index.

Ingest: one memory row per session document, tagged ``doc:<id>`` and scoped by
topic ``personamem-<context_id>``. Retrieval uses the user message without the
options, matching the upstream PersonaMem adapter. MCQ accuracy runs only when
``--with-qa`` is configured with an OpenAI-compatible model, and uses the
persona's full session history as context (the AMB/ICM protocol: five to seven
sessions fit in 32k); retrieval recall is reported separately because Atlas
lexical recall returns only matching sessions, not the whole history.
"""

from __future__ import annotations

import ast
import csv
import json
import random
import re
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from lib import datasets, metrics
from lib.atlas_cli import AtlasCli
from lib.judge import LlmClient
from lib.memory_ingest import open_memory_store
from lib.progress import Progress

DOC_TAG = "doc:"
CHOICE_RE = re.compile(r"\b([abcd])\b", re.IGNORECASE)


@dataclass(frozen=True)
class SessionDoc:
    doc_id: str
    start_index: int
    turns: list[dict[str, Any]]


# ---------------------------------------------------------------------------
# Dataset parsing
# ---------------------------------------------------------------------------

def load_contexts(path: str) -> dict[str, list[dict[str, Any]]]:
    contexts: dict[str, list[dict[str, Any]]] = {}
    with open(path) as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            entry = json.loads(line)
            if not isinstance(entry, dict) or not entry:
                continue
            context_id, turns = next(iter(entry.items()))
            if isinstance(turns, list):
                contexts[str(context_id)] = turns
    return contexts


def split_sessions(turns: list[dict[str, Any]]) -> list[SessionDoc]:
    """Split a context at every system turn; first turn starts session 0."""
    sessions: list[SessionDoc] = []
    current: list[dict[str, Any]] = []
    start = 0
    for index, turn in enumerate(turns):
        if turn.get("role") == "system" and current:
            sessions.append(SessionDoc("", start, current))
            current = []
            start = index
        current.append(turn)
    if current:
        sessions.append(SessionDoc("", start, current))
    return sessions


def sessions_by_context(
    contexts: dict[str, list[dict[str, Any]]],
) -> dict[str, list[SessionDoc]]:
    out: dict[str, list[SessionDoc]] = {}
    for context_id, turns in contexts.items():
        sessions = split_sessions(turns)
        out[context_id] = [
            SessionDoc(f"{context_id}_{index}", session.start_index, session.turns)
            for index, session in enumerate(sessions)
        ]
    return out


def session_text(session: SessionDoc) -> str:
    lines = [f"[session {session.doc_id}]"]
    for turn in session.turns:
        role = str(turn.get("role") or "unknown").upper()
        content = turn.get("content")
        if isinstance(content, str) and content.strip():
            lines.append(f"[{role}] {content.strip()}")
    return "\n\n".join(lines).strip()


def persona_name(sessions: list[SessionDoc]) -> str:
    for session in sessions:
        for turn in session.turns:
            if str(turn.get("role") or "").lower() != "system":
                continue
            for line in str(turn.get("content") or "").splitlines():
                if "Name:" in line:
                    return line.split("Name:", 1)[-1].strip()
    return ""


def parse_options(raw: Any) -> list[str]:
    if isinstance(raw, list):
        return [str(option) for option in raw]
    text = str(raw or "").strip()
    if not text:
        return []
    for loader in (ast.literal_eval, json.loads):
        try:
            value = loader(text)
        except (ValueError, SyntaxError, json.JSONDecodeError):
            continue
        if isinstance(value, list):
            return [str(option) for option in value]
    return []


def question_from_row(
    row: dict[str, Any],
    sessions: dict[str, list[SessionDoc]],
) -> dict[str, Any]:
    context_id = str(row.get("shared_context_id") or "")
    context_sessions = sessions.get(context_id, [])
    end_index = int(row.get("end_index_in_shared_context") or 0)
    gold_ids = [
        session.doc_id for session in context_sessions
        if session.start_index < end_index
    ]
    letter = str(row.get("correct_answer") or "").strip("() ").lower()
    options = parse_options(row.get("all_options"))
    name = persona_name(context_sessions)
    prefix = f"User: {name}" if name else ""
    user_message = str(row.get("user_question_or_message") or "")
    options_text = "\n".join(options)
    query = "\n\n".join(part for part in
                        (prefix, user_message, options_text) if part)
    retrieval_query = "\n\n".join(part for part in
                                   (prefix, user_message) if part)
    gold_text = next(
        (option for option in options
         if option.lower().startswith(f"({letter})")), "")
    return {
        "question_id": str(row.get("question_id") or ""),
        "context_id": context_id,
        "question_type": str(row.get("question_type") or "unknown"),
        "topic": str(row.get("topic") or ""),
        "query": query,
        "retrieval_query": retrieval_query,
        "gold_ids": gold_ids,
        "gold_letter": letter,
        "gold_text": gold_text,
        "options": options,
    }


def load_questions(path: str,
                   sessions: dict[str, list[SessionDoc]]) -> list[dict[str, Any]]:
    questions: list[dict[str, Any]] = []
    with open(path, newline="") as handle:
        for row in csv.DictReader(handle):
            question = question_from_row(row, sessions)
            if question["question_id"] and question["gold_ids"]:
                questions.append(question)
    return questions


# ---------------------------------------------------------------------------
# Ingest / recall helpers
# ---------------------------------------------------------------------------

def ingest_documents(store: Any,
                     contexts: dict[str, list[dict[str, Any]]],
                     sessions: dict[str, list[SessionDoc]]) -> dict[str, int]:
    docs = 0
    turns = 0
    for context_id in contexts:
        topic = f"personamem-{context_id}"
        for session in sessions.get(context_id, []):
            text = session_text(session)
            if not text:
                continue
            store(text, topic, [
                f"{DOC_TAG}{session.doc_id}", "personamem",
                f"persona:{context_id}",
            ])
            docs += 1
            turns += len(session.turns)
    return {"docs": docs, "turns": turns}


def recall_records(cli: AtlasCli, query: str, topic: str,
                   topk: int, hybrid: bool = False) -> list[dict[str, Any]]:
    result = cli.memory_recall(query, topic=topic, limit=topk, hybrid=hybrid)
    data = result.data()
    records = data.get("results") if isinstance(data, dict) else data
    rows: list[dict[str, Any]] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text") or ""
        rows.append({
            "doc_id": _doc_from_memory(memory),
            "body": str(body).strip(),
        })
    return rows


def _doc_from_memory(memory: dict[str, Any]) -> str | None:
    tags = memory.get("tags") or []
    if isinstance(tags, str):
        tags = [tags]
    for tag in tags:
        if str(tag).startswith(DOC_TAG):
            return str(tag)[len(DOC_TAG):]
    return None


def parse_choice(text: str) -> str:
    match = CHOICE_RE.search(text or "")
    return match.group(1).lower() if match else ""


def full_context(sessions: list[SessionDoc]) -> str:
    """All session documents for one persona, oldest first."""
    blocks = []
    for index, session in enumerate(sessions):
        blocks.append(f"## Memory {index + 1}\n{session_text(session)}")
    return "\n\n".join(blocks)


# ---------------------------------------------------------------------------
# Suite entry
# ---------------------------------------------------------------------------

def run(ctx: dict[str, Any]) -> dict[str, Any]:
    topk: int = ctx.get("topk", 10)
    n_questions = ctx.get("n")
    if n_questions is None:
        n_questions = 0     # all 589 questions unless --n is given
    seed: int = ctx.get("seed", 42)
    scratch = Path(ctx["scratch_dir"]) / ctx.get("run_id", "") / "personamem-repo"
    scratch.mkdir(parents=True, exist_ok=True)

    questions_path = datasets.ensure_dataset(
        "personamem_32k", ctx["datasets_dir"],
        force=bool(ctx.get("force_datasets")))
    contexts_path = Path(questions_path).with_name("shared_contexts_32k.jsonl")
    contexts = load_contexts(str(contexts_path))
    sessions = sessions_by_context(contexts)
    questions = load_questions(questions_path, sessions)
    rng = random.Random(seed)
    sample = questions if n_questions <= 0 or len(questions) <= n_questions else (
        rng.sample(questions, n_questions))

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    surface = str(ctx.get("personamem_ingest_surface") or "mcp")
    ingest_progress = Progress("personamem ingest", len(contexts), every_pct=10)
    ingest_progress.start(f"{len(contexts)} personas, {surface} surface")
    started = time.monotonic()
    with open_memory_store(ctx, cli, "personamem_ingest_surface",
                           "--personamem-ingest-surface") as (store, surface):
        stats = {"docs": 0, "turns": 0}
        for index, context_id in enumerate(contexts, start=1):
            partial = ingest_documents(
                store, {context_id: contexts[context_id]}, sessions)
            stats["docs"] += partial["docs"]
            stats["turns"] += partial["turns"]
            ingest_progress.update(index, f"{stats['docs']} docs")
    ingest_seconds = time.monotonic() - started
    ingest_progress.done(f"{stats['docs']} docs, {stats['turns']} turns")

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    rows: list[dict[str, Any]] = []
    recalls: list[float] = []
    hits: list[float] = []
    correct: list[float] = []
    accuracy_by_type: dict[str, list[float]] = {}
    progress = Progress("personamem recall", len(sample), every_pct=5)
    progress.start(f"top-{topk}, MCQ" if llm is not None and llm.available()
                   else f"top-{topk}, retrieval-only")
    for index, question in enumerate(sample, start=1):
        retrieved_rows = recall_records(
            cli, question["retrieval_query"],
            f"personamem-{question['context_id']}", topk,
            hybrid=bool(ctx.get("hybrid")))
        retrieved = [row["doc_id"] for row in retrieved_rows if row["doc_id"]]
        recall = metrics.recall_at_k(
            retrieved, question["gold_ids"], topk)
        hit = float(bool(set(retrieved) & set(question["gold_ids"])))
        if recall is not None:
            recalls.append(recall)
            hits.append(hit)
        row: dict[str, Any] = {
            "question_id": question["question_id"],
            "context_id": question["context_id"],
            "question_type": question["question_type"],
            "gold_ids": question["gold_ids"],
            "retrieved_doc_ids": retrieved,
            "recall_at_k": recall,
            "retrieval_hit_at_k": hit,
            "gold_letter": question["gold_letter"],
        }
        if llm is not None and llm.available():
            # AMB/ICM PersonaMem protocol: all sessions of the persona fit in
            # the 32k context, so the reader sees the full history. Lexical
            # retrieval above remains a separate metric.
            context = full_context(
                sessions.get(question["context_id"], []))
            answer = _answer_mcq(llm, question["query"], context)
            predicted = parse_choice(answer)
            is_correct = 1.0 if predicted == question["gold_letter"] else 0.0
            correct.append(is_correct)
            accuracy_by_type.setdefault(
                question["question_type"], []).append(is_correct)
            row["predicted_letter"] = predicted
            row["correct"] = bool(is_correct)
            row["model_answer"] = answer
        rows.append(row)
        progress.update(index, question["question_id"])

    report: dict[str, Any] = {
        "suite": "personamem",
        "dataset": "PersonaMem 32k",
        "granularity": "session_document",
        "n_questions": len(sample),
        "topk": topk,
        "seed": seed,
        "hybrid": bool(ctx.get("hybrid")),
        "ingest": {
            "surface": surface,
            "personas": len(contexts),
            "docs": stats["docs"],
            "turns": stats["turns"],
            "seconds": round(ingest_seconds, 3),
            "llm_credits": 0,
        },
        "retrieval_recall_at_k_mean": metrics.mean(recalls),
        "retrieval_hit_rate_at_k": metrics.mean(hits),
        "per_question": rows,
    }
    if llm is not None and llm.available():
        report["qa"] = {
            "graded": len(correct),
            "context": "full_persona_history",
            "accuracy": metrics.mean(correct),
            "accuracy_by_type": {
                name: metrics.mean(values)
                for name, values in sorted(accuracy_by_type.items())
            },
            "token_ledger": llm.ledger.as_dict(),
        }
    else:
        report["qa"] = {
            "graded": 0,
            "skipped": "no LLM configured (pass --with-qa plus "
                       "ATLAS_BENCH_LLM_BASE_URL / API key env); "
                       "retrieval metrics are not MCQ accuracy",
        }
    return report


def _answer_mcq(llm: LlmClient, query: str, context: str) -> str:
    system = (
        "You answer a multiple-choice question from the user's stored "
        "memory. Reply with only the letter of the best option: (a), (b), "
        "(c), or (d)."
    )
    return llm.complete_text(
        system,
        "The following is the user's memory/history:\n\n"
        f"{context}\n\n{query}\n\n"
        "Find the most appropriate response given the user's history. "
        "Answer with only the letter (a), (b), (c), or (d).",
    )
