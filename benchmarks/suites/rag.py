"""RAG suite over Qasper / FinanceBench (OpenViking RAG benchmark style).

Mirrors the OpenViking ``benchmark/RAG`` metric set: per-question retrieval,
answer generation from retrieved context, token-F1, LLM-judge accuracy
(0-4 normalized), retrieval latency, and token usage. Documents are ingested
as Atlas memories (scope-isolated by topic per document), retrieval is
`atlas memory recall`, and the judge is the shared harness judge so one
model can play every LLM role.
"""

from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any

from lib import datasets, metrics
from lib.atlas_cli import AtlasCli
from lib.judge import LlmClient, judge_key_facts
from lib.progress import Progress

JUDGE_SCALE = {"missing": 0.0, "partial": 2.0, "covered": 4.0}


# ---------------------------------------------------------------------------
# Dataset adapters: each returns list of docs and list of questions.
# doc: {"id", "topic", "text"}; question: {"doc_id", "question", "answers"}.
# ---------------------------------------------------------------------------

def load_qasper(path: str, max_docs: int = 0) -> tuple[list[dict], list[dict]]:
    """Qasper layout (allenai/qasper qasper-train-dev.json):
    ``{paper_id: {"abstract": {"text"}, "fulltext": [{"section_name",
    "paragraphs": [str]}], "qas": [{"question", "answer":
    {"unanswerable", "extractive_spans": {"spans": []}, "yes_no",
    "free_form_answer"}}]}}``."""
    with open(path) as handle:
        data = json.load(handle)
    docs: list[dict[str, Any]] = []
    questions: list[dict[str, Any]] = []
    for paper_id, paper in list(data.items())[: max_docs or None]:
        parts = [(paper.get("abstract") or {}).get("text", "")]
        for section in paper.get("fulltext", []):
            paragraphs = section.get("paragraphs") or []
            if isinstance(paragraphs, list):
                parts.append("\n".join(str(p) for p in paragraphs))
            elif isinstance(section.get("text"), str):
                parts.append(section["text"])
        body = "\n".join(p for p in parts if p and p.strip()).strip()
        if not body:
            continue
        docs.append({"id": paper_id, "topic": f"qasper-{paper_id}",
                     "text": body})
        for qa in paper.get("qas", []):
            answer = qa.get("answer") or {}
            if answer.get("unanswerable"):
                continue
            answers = _qasper_answers(answer)
            if answers:
                questions.append({"doc_id": paper_id,
                                  "question": qa.get("question", ""),
                                  "answers": answers})
    return docs, questions


def _qasper_answers(answer: dict[str, Any]) -> list[str]:
    out: list[str] = []
    spans = answer.get("extractive_spans") or {}
    if isinstance(spans, dict):
        out.extend(str(s).strip() for s in spans.get("spans", [])
                   if str(s).strip())
    elif isinstance(spans, list):
        out.extend(str(s).strip() for s in spans if str(s).strip())
    free_form = answer.get("free_form_answer")
    if isinstance(free_form, str) and free_form.strip():
        out.append(free_form.strip())
    yes_no = answer.get("yes_no")
    if yes_no is True:
        out.append("yes")
    elif yes_no is False:
        out.append("no")
    return out


def load_financebench(path: str) -> tuple[list[dict], list[dict], int]:
    """Patronus financebench_open_source.jsonl. Rows carry doc metadata,
    question, answer, and evidence; full document text is NOT always in the
    file, so rows without usable doc text are counted and skipped rather
    than scored against empty retrieval."""
    docs: dict[str, dict[str, Any]] = {}
    questions: list[dict[str, Any]] = []
    without_text = 0
    with open(path) as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            doc_id = row.get("doc_name") or row.get("filename") or row.get(
                "doc_id", "unknown")
            if doc_id not in docs:
                body = row.get("doc_text") or row.get("text") or ""
                if not isinstance(body, str) or not body.strip():
                    body = ""
                    without_text += 1
                docs[doc_id] = {"id": doc_id,
                                "topic": f"financebench-{doc_id}",
                                "text": body}
            gold = row.get("answer") or row.get("gold") or ""
            if gold:
                questions.append({
                    "doc_id": doc_id,
                    "question": row.get("question", ""),
                    "answers": [str(gold)],
                })
    return list(docs.values()), questions, without_text


# ---------------------------------------------------------------------------
# Pipeline
# ---------------------------------------------------------------------------

def chunk_text(text: str, chunk_chars: int = 4000) -> list[str]:
    return [text[i:i + chunk_chars]
            for i in range(0, len(text), chunk_chars)] or [""]


def ingest_doc(cli: AtlasCli, doc: dict[str, Any]) -> int:
    stored = 0
    for index, chunk in enumerate(chunk_text(doc["text"])):
        cli.memory_store(text=f"[{doc['id']}#chunk{index}] {chunk}",
                         topic=doc["topic"], tags=["doc", doc["id"]])
        stored += 1
    return stored


def recall_contexts(cli: AtlasCli, question: str, topic: str,
                    topk: int) -> tuple[list[str], float]:
    started = time.monotonic()
    data = cli.memory_recall(question, topic=topic, limit=topk).data()
    latency = time.monotonic() - started
    records = data.get("results") if isinstance(data, dict) else data
    texts: list[str] = []
    for record in records or []:
        memory = record.get("memory") or record
        body = memory.get("body") or memory.get("text")
        if isinstance(body, str) and body.strip():
            texts.append(body.strip())
    return texts[:topk], latency


def run(ctx: dict[str, Any]) -> dict[str, Any]:
    which: str = ctx.get("rag_dataset", "financebench")
    topk: int = ctx.get("topk", 5)
    max_questions: int = ctx.get("n") or 0
    scratch = (Path(ctx["scratch_dir"]) / ctx.get("run_id", "")
               / f"rag-{which}-repo")
    scratch.mkdir(parents=True, exist_ok=True)

    if which == "qasper":
        path = datasets.ensure_dataset("qasper", ctx["datasets_dir"],
                                       force=bool(ctx.get("force_datasets")))
        docs, questions = load_qasper(path, max_docs=ctx.get("max_docs", 0))
        skipped_docs = 0
    elif which == "financebench":
        path = datasets.ensure_dataset("financebench", ctx["datasets_dir"],
                                       force=bool(ctx.get("force_datasets")))
        docs, questions, skipped_docs = load_financebench(path)
    else:
        raise SystemExit(f"unknown rag dataset: {which} (qasper|financebench)")

    usable = [d for d in docs if d["text"].strip()]
    if not usable:
        raise SystemExit(
            f"{which}: no documents with usable text found in {path}. "
            "The financebench open-source jsonl carries only row-level "
            "metadata; provide document text per the OpenViking RAG "
            "prepare flow, or run the qasper rag suite instead.")
    usable_ids = {d["id"] for d in usable}
    questions = [q for q in questions if q["doc_id"] in usable_ids]

    doc_by_id = {d["id"]: d for d in usable}
    if max_questions > 0:
        questions = questions[:max_questions]

    cli = AtlasCli(binary=ctx["atlas"], repo=str(scratch),
                   timeout_s=ctx.get("timeout_s", 600),
                   debug=ctx.get("debug", False))

    ingest_started = time.monotonic()
    chunks_stored = 0
    print(f"[rag] ingesting {len(usable)} documents as memory chunks",
          flush=True)
    doc_progress = Progress("rag ingest", len(usable), every_pct=10)
    doc_progress.start()
    for index, doc in enumerate(usable, start=1):
        chunks_stored += ingest_doc(cli, doc)
        doc_progress.update(index, f"{chunks_stored} chunks")
    ingest_seconds = time.monotonic() - ingest_started
    doc_progress.done(f"{chunks_stored} chunks")

    llm: LlmClient | None = ctx.get("llm") if ctx.get("with_qa") else None
    rows: list[dict[str, Any]] = []
    latencies: list[float] = []
    qa_progress = Progress("rag questions", len(questions), every_pct=10)
    qa_progress.start(f"dataset={which}, top-{topk}")
    for question in questions:
        doc = doc_by_id.get(question["doc_id"])
        if doc is None:
            continue
        contexts, latency = recall_contexts(
            cli, question["question"], doc["topic"], topk)
        latencies.append(latency * 1000.0)
        row: dict[str, Any] = {
            "doc_id": question["doc_id"],
            "question": question["question"],
            "retrieved_chunks": len(contexts),
            "retrieval_latency_ms": latency * 1000.0,
        }
        if llm is not None and llm.available():
            answer = _answer(llm, question["question"], contexts)
            facts = {str(i + 1): gold
                     for i, gold in enumerate(question["answers"])}
            graded = judge_key_facts(llm, question["question"], answer, facts)
            judge_04 = metrics.mean(
                [JUDGE_SCALE[v] for v in graded["verdicts"].values()]
            ) if graded["verdicts"] else 0.0
            row["generated_answer"] = answer
            row["f1"] = metrics.token_f1(answer, question["answers"])
            row["accuracy_0_4"] = judge_04
            row["accuracy_normalized"] = judge_04 / 4.0
        rows.append(row)
        qa_progress.update(len(rows), question["question"][:60])
    qa_progress.done(f"{len(rows)} answered")

    report: dict[str, Any] = {
        "suite": "rag",
        "dataset": which,
        "questions": len(rows),
        "topk": topk,
        "ingest": {
            "docs": len(usable),
            "docs_skipped_no_text": skipped_docs,
            "chunks": chunks_stored,
            "seconds": round(ingest_seconds, 3),
            "llm_credits": 0,
        },
        "retrieval_latency": metrics.latency_summary(latencies),
        "per_question": rows,
    }
    if llm is not None and llm.available():
        graded = [r for r in rows if "accuracy_0_4" in r]
        report["performance"] = {
            "graded": len(graded),
            "average_f1": metrics.mean([r["f1"] for r in graded]),
            "average_accuracy_0_4": metrics.mean(
                [r["accuracy_0_4"] for r in graded]),
            "average_accuracy_normalized": metrics.mean(
                [r["accuracy_normalized"] for r in graded]),
            "token_ledger": llm.ledger.as_dict(),
        }
    else:
        report["performance"] = {
            "graded": 0,
            "skipped": "no LLM configured (pass --with-qa)",
        }
    return report


def _answer(llm: LlmClient, question: str, contexts: list[str]) -> str:
    context = "\n".join(contexts) or "(nothing retrieved)"
    system = (
        "Answer the question using ONLY the provided document excerpts. "
        "Quote exact wording when possible. If the excerpts do not contain "
        "the answer, reply exactly: Not mentioned."
    )
    return llm.complete_text(
        system, f"Excerpts:\n{context}\n\nQuestion: {question}")
