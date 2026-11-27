"""Deterministic scoring metrics shared by every suite.

Mirrors the metrics used by the reference benchmarks:

- ``recall_at_k`` / ``mrr`` / ``exact_hit``: LOCOMO and LongMemEval retrieval
  scoring (graphify BENCHMARKS.md, OpenViking RAG benchmark).
- ``token_f1``: answer token overlap F1 (OpenViking RAG metric).
- ``prf``: edge-set precision / recall / F1 (codegraph-bench B1).
- ``key_fact_coverage``: graphify's graded-answer formula
  ``(covered + 0.5 * partial) / total``.
"""

from __future__ import annotations

import math
import re
from collections import Counter
from collections.abc import Iterable, Sequence
from typing import Any

_WORD_RE = re.compile(r"[a-z0-9]+")


# ---------------------------------------------------------------------------
# Set-based retrieval metrics
# ---------------------------------------------------------------------------

def recall_at_k(retrieved: Sequence[str], gold: Iterable[str], k: int) -> float | None:
    """Fraction of gold items present in the first ``k`` retrieved items."""
    gold_set = set(gold)
    if not gold_set:
        return None
    top = list(retrieved[:k])
    return len(gold_set.intersection(top)) / len(gold_set)


def mrr(retrieved: Sequence[str], gold: Iterable[str]) -> float | None:
    """Mean reciprocal rank over the first gold hit in ``retrieved``."""
    gold_set = set(gold)
    if not gold_set:
        return None
    for rank, item in enumerate(retrieved, start=1):
        if item in gold_set:
            return 1.0 / rank
    return 0.0


def exact_hit(retrieved: Sequence[str], gold: Iterable[str], k: int = 1) -> float:
    """1.0 when any gold item is in the first ``k`` retrieved items."""
    gold_set = set(gold)
    return 1.0 if gold_set.intersection(retrieved[:k]) else 0.0


# ---------------------------------------------------------------------------
# Answer metrics
# ---------------------------------------------------------------------------

def _tokens(text: str) -> list[str]:
    return _WORD_RE.findall(text.lower())


def token_f1(answer: str, gold_answers: Sequence[str]) -> float:
    """Max token-overlap F1 of ``answer`` against any gold answer."""
    answer_tokens = _tokens(answer)
    best = 0.0
    for gold in gold_answers:
        gold_tokens = _tokens(gold)
        if not answer_tokens and not gold_tokens:
            return 1.0
        if not answer_tokens or not gold_tokens:
            continue
        # Multiset overlap: repeated tokens must be matched, not collapsed.
        overlap = sum((Counter(answer_tokens) & Counter(gold_tokens)).values())
        if overlap == 0:
            continue
        precision = overlap / len(answer_tokens)
        recall = overlap / len(gold_tokens)
        best = max(best, 2 * precision * recall / (precision + recall))
    return best


def key_fact_coverage(verdicts: dict[str, str]) -> float:
    """graphify judge formula: ``(covered + 0.5 * partial) / total``.

    ``verdicts`` maps fact id -> ``covered`` | ``partial`` | ``missing``.
    """
    if not verdicts:
        return 0.0
    score = sum(1.0 if v == "covered" else 0.5 if v == "partial" else 0.0
                for v in verdicts.values())
    return score / len(verdicts)


# ---------------------------------------------------------------------------
# Edge-set metrics (codegraph-bench B1 style)
# ---------------------------------------------------------------------------

def prf(predicted: set[Any], truth: set[Any]) -> dict[str, float]:
    """Precision, recall, F1 for two sets of normalized edges."""
    tp = len(predicted.intersection(truth))
    precision = tp / len(predicted) if predicted else 0.0
    recall = tp / len(truth) if truth else 0.0
    f1 = (2 * precision * recall / (precision + recall)
          if precision + recall > 0 else 0.0)
    return {"precision": precision, "recall": recall, "f1": f1,
            "tp": tp, "predicted": len(predicted), "truth": len(truth)}


# ---------------------------------------------------------------------------
# Aggregation helpers
# ---------------------------------------------------------------------------

def mean(values: Sequence[float]) -> float:
    return sum(values) / len(values) if values else 0.0


def percentile(values: Sequence[float], pct: float) -> float:
    """Nearest-rank percentile. ``pct`` in [0, 100]."""
    if not values:
        return 0.0
    ordered = sorted(values)
    rank = max(1, min(len(ordered), math.ceil(pct / 100.0 * len(ordered))))
    return ordered[rank - 1]


def latency_summary(values_ms: Sequence[float]) -> dict[str, float]:
    if not values_ms:
        return {"count": 0, "p50_ms": 0.0, "p95_ms": 0.0, "max_ms": 0.0}
    return {
        "count": len(values_ms),
        "p50_ms": percentile(values_ms, 50),
        "p95_ms": percentile(values_ms, 95),
        "max_ms": max(values_ms),
    }


def approx_tokens(text: str) -> int:
    """Same heuristic Atlas uses for offline ledgers: bytes / 4, min 1."""
    return max(1, len(text.encode("utf-8", "replace")) // 4)


def round_report(report: dict[str, Any], places: int = 4) -> dict[str, Any]:
    """Round floats in a report dict so JSON summaries stay stable."""
    out: dict[str, Any] = {}
    for key, value in report.items():
        if isinstance(value, float):
            out[key] = round(value, places)
        elif isinstance(value, dict):
            out[key] = round_report(value, places)
        elif isinstance(value, list):
            out[key] = [
                round_report(v, places) if isinstance(v, dict)
                else round(v, places) if isinstance(v, float)
                else v
                for v in value
            ]
        else:
            out[key] = value
    return out
