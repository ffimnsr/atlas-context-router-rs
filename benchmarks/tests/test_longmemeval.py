"""Unit tests for LongMemEval parsing and ingestion.

Locks the upstream ``longmemeval_s`` shape: parallel session id/date/turn
lists, multi-session gold evidence in ``answer_session_ids``, and session-level
memory rows that never expose the ``has_answer`` flag.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from suites import longmemeval  # noqa: E402


SAMPLE_ITEM = {
    "question_id": "q1",
    "question_type": "multi-session",
    "question": "Where did I travel?",
    "answer": "Lisbon",
    "answer_session_ids": ["sess-a", "sess-b"],
    "haystack_session_ids": ["sess-a", "sess-b", "sess-c"],
    "haystack_dates": ["2023/05/20 (Sat) 02:21", "2023/05/21", ""],
    "haystack_sessions": [
        [{"role": "user", "content": "I went to Lisbon."},
         {"role": "assistant", "content": "Nice!", "has_answer": True}],
        [{"role": "user", "content": "Planning another trip."}],
        [],
    ],
}


class SessionParsingTest(unittest.TestCase):
    def test_sessions_are_parallel_aligned(self) -> None:
        sessions = longmemeval._sessions(SAMPLE_ITEM)
        self.assertEqual([sid for sid, _, _ in sessions],
                         ["sess-a", "sess-b", "sess-c"])
        self.assertEqual(sessions[0][1], "2023/05/20 (Sat) 02:21")
        self.assertEqual(len(sessions[0][2]), 2)

    def test_missing_metadata_falls_back(self) -> None:
        sessions = longmemeval._sessions(
            {"haystack_sessions": [[{"role": "user", "content": "hi"}]]})
        self.assertEqual(sessions[0][0], "s0")
        self.assertEqual(sessions[0][1], "")

    def test_session_text_includes_header_roles_and_drops_answer_flag(self) -> None:
        _, date, turns = longmemeval._sessions(SAMPLE_ITEM)[0]
        text = longmemeval._session_text("sess-a", date, turns)
        self.assertTrue(text.startswith("[session sess-a] 2023/05/20"))
        self.assertIn("user: I went to Lisbon.", text)
        self.assertIn("assistant: Nice!", text)
        self.assertNotIn("has_answer", text)

    def test_empty_session_text_is_header_only(self) -> None:
        text = longmemeval._session_text("sess-c", "", [])
        self.assertEqual(text, "[session sess-c]")


class GoldEvidenceTest(unittest.TestCase):
    def test_multiple_gold_sessions(self) -> None:
        self.assertEqual(longmemeval.gold_session_ids(SAMPLE_ITEM),
                         ["sess-a", "sess-b"])

    def test_string_gold_is_wrapped(self) -> None:
        self.assertEqual(
            longmemeval.gold_session_ids({"answer_session_ids": "sess-a"}),
            ["sess-a"])

    def test_legacy_needle_field_is_supported(self) -> None:
        self.assertEqual(
            longmemeval.gold_session_ids({"needle_session_id": "sess-z"}),
            ["sess-z"])

    def test_missing_gold_is_empty(self) -> None:
        self.assertEqual(longmemeval.gold_session_ids({}), [])

    def test_question_type(self) -> None:
        self.assertEqual(longmemeval.question_type(SAMPLE_ITEM),
                         "multi-session")
        self.assertEqual(longmemeval.question_type({}), "unknown")


class IngestTest(unittest.TestCase):
    def test_one_memory_per_session_with_session_tags(self) -> None:
        calls: list[tuple[str, str, list[str]]] = []

        def store(text: str, topic: str, tags: list[str]) -> None:
            calls.append((text, topic, tags))

        stats = longmemeval.ingest_item(store, SAMPLE_ITEM)
        self.assertEqual(stats["question_id"], "q1")
        self.assertEqual(stats["sessions_stored"], 3)
        self.assertEqual(stats["turns_stored"], 3)
        self.assertTrue(all(topic == "lme-q1" for _, topic, _ in calls))
        self.assertIn("session:sess-a", calls[0][2])
        self.assertIn("q:q1", calls[0][2])

    def test_session_from_memory_tag(self) -> None:
        self.assertEqual(
            longmemeval._session_from_memory(
                {"tags": ["session:sess-a"], "body": "x"}), "sess-a")
        self.assertIsNone(longmemeval._session_from_memory({"tags": []}))


if __name__ == "__main__":
    unittest.main()
