"""Unit tests for PersonaMem parsing and MCQ scoring helpers.

Locks the official MIT dataset shape: JSONL persona contexts split at system
turns, session document ids ``<context_id>_<index>``, four reply options, and
gold sessions whose start index precedes ``end_index_in_shared_context``.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from suites import personamem  # noqa: E402


CONTEXT_ID = "ctx-1"
TURNS = [
    {"role": "system", "content": "Current user persona: Name: Ada\nLikes tea."},
    {"role": "user", "content": "User: I like tea."},
    {"role": "assistant", "content": "Assistant: Nice!"},
    {"role": "system", "content": "New session. Name: Ada"},
    {"role": "user", "content": "User: Now I prefer coffee."},
]
OPTIONS = [
    "(a) Since you like tea, here is tea.",
    "(b) Since you like coffee, here is coffee.",
    "(c) Since you dislike drinks, here is water.",
    "(d) Since you like juice, here is juice.",
]


def sample_contexts() -> dict[str, list[dict]]:
    return {CONTEXT_ID: TURNS}


def sample_row(end_index: int = 3) -> dict:
    return {
        "persona_id": "0",
        "question_id": "q1",
        "question_type": "recall_user_shared_facts",
        "topic": "drinks",
        "user_question_or_message": "What should I drink?",
        "correct_answer": "(b)",
        "all_options": json.dumps(OPTIONS),
        "shared_context_id": CONTEXT_ID,
        "end_index_in_shared_context": str(end_index),
    }


class SessionTest(unittest.TestCase):
    def test_sessions_split_at_system_turns(self) -> None:
        sessions = personamem.split_sessions(TURNS)
        self.assertEqual([session.start_index for session in sessions], [0, 3])
        self.assertEqual(len(sessions[0].turns), 3)
        self.assertEqual(len(sessions[1].turns), 2)

    def test_document_ids_and_text(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())
        docs = sessions[CONTEXT_ID]
        self.assertEqual([doc.doc_id for doc in docs],
                         [f"{CONTEXT_ID}_0", f"{CONTEXT_ID}_1"])
        text = personamem.session_text(docs[0])
        self.assertTrue(text.startswith(f"[session {CONTEXT_ID}_0]"))
        self.assertIn("[SYSTEM] Current user persona", text)
        self.assertIn("[USER] User: I like tea.", text)

    def test_persona_name(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())
        self.assertEqual(personamem.persona_name(sessions[CONTEXT_ID]), "Ada")

    def test_full_context_contains_every_session(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())[CONTEXT_ID]
        context = personamem.full_context(sessions)
        self.assertIn(f"## Memory 1\n[session {CONTEXT_ID}_0]", context)
        self.assertIn(f"## Memory 2\n[session {CONTEXT_ID}_1]", context)


class QuestionTest(unittest.TestCase):
    def test_options_and_gold_letter(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())
        question = personamem.question_from_row(sample_row(), sessions)
        self.assertEqual(question["options"], OPTIONS)
        self.assertEqual(question["gold_letter"], "b")
        self.assertTrue(question["gold_text"].startswith("(b)"))

    def test_retrieval_query_excludes_options(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())
        question = personamem.question_from_row(sample_row(), sessions)
        self.assertIn("User: Ada", question["retrieval_query"])
        self.assertNotIn("(a)", question["retrieval_query"])
        self.assertIn("(a)", question["query"])

    def test_gold_documents_end_before_end_index(self) -> None:
        sessions = personamem.sessions_by_context(sample_contexts())
        early = personamem.question_from_row(sample_row(3), sessions)
        later = personamem.question_from_row(sample_row(5), sessions)
        self.assertEqual(early["gold_ids"], [f"{CONTEXT_ID}_0"])
        self.assertEqual(later["gold_ids"],
                         [f"{CONTEXT_ID}_0", f"{CONTEXT_ID}_1"])

    def test_options_accept_python_literal_list(self) -> None:
        self.assertEqual(
            personamem.parse_options(repr(OPTIONS)), OPTIONS)

    def test_malformed_options_are_empty(self) -> None:
        self.assertEqual(personamem.parse_options("not a list"), [])


class DatasetIoTest(unittest.TestCase):
    def test_jsonl_contexts(self) -> None:
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl",
                                         delete=False) as handle:
            handle.write(json.dumps({CONTEXT_ID: TURNS}) + "\n")
            path = handle.name
        contexts = personamem.load_contexts(path)
        self.assertEqual(contexts[CONTEXT_ID], TURNS)


class ScoringTest(unittest.TestCase):
    def test_choice_parsing(self) -> None:
        self.assertEqual(personamem.parse_choice("(c)"), "c")
        self.assertEqual(personamem.parse_choice("The answer is B."), "b")
        self.assertEqual(personamem.parse_choice("no letter"), "")

    def test_doc_from_memory_tag(self) -> None:
        self.assertEqual(
            personamem._doc_from_memory(
                {"tags": [f"doc:{CONTEXT_ID}_1", "personamem"]}),
            f"{CONTEXT_ID}_1")
        self.assertIsNone(personamem._doc_from_memory({"tags": []}))


if __name__ == "__main__":
    unittest.main()
