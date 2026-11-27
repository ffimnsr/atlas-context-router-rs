"""Unit tests for LOCOMO parsing and shared metrics.

Stdlib only, no network and no atlas binary: these lock the upstream
locomo10.json shape (session dict, dia_id turn ids, packed evidence strings)
so the suite cannot silently score zero again.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from lib import datasets, metrics  # noqa: E402
from suites import locomo  # noqa: E402


SAMPLE_CONV = {
    "sample_id": "conv-26",
    "conversation": {
        "speaker_a": "Caroline",
        "speaker_b": "Melanie",
        "session_1_date_time": "1:56 pm on 8 May, 2023",
        "session_1": [
            {"speaker": "Caroline", "dia_id": "D1:1", "text": "Hey Mel!"},
            {"speaker": "Melanie", "dia_id": "D1:2",
             "text": "Look at this", "blip_caption": "a dog by a wall"},
        ],
        "session_10_date_time": "9:00 am on 1 June, 2023",
        "session_10": [
            {"speaker": "Caroline", "dia_id": "D10:05", "text": "Later."},
        ],
    },
}


class SessionParsingTest(unittest.TestCase):
    def test_sessions_are_ordered_numerically(self) -> None:
        sessions = locomo._sessions(SAMPLE_CONV)
        self.assertEqual([number for number, _, _ in sessions], [1, 10])
        self.assertEqual(sessions[0][1], "1:56 pm on 8 May, 2023")
        self.assertEqual(len(sessions[1][2]), 1)

    def test_flat_list_layout_still_supported(self) -> None:
        sessions = locomo._sessions({"conversation": [{"text": "hi"}]})
        self.assertEqual(len(sessions), 1)
        self.assertEqual(sessions[0][0], 0)

    def test_conversation_id_prefers_sample_id(self) -> None:
        self.assertEqual(locomo._conversation_id(SAMPLE_CONV), "conv-26")
        self.assertEqual(locomo._conversation_id({"id": "x"}), "x")

    def test_turn_id_uses_dia_id_and_canonicalizes_padding(self) -> None:
        self.assertEqual(
            locomo._turn_id({"dia_id": "D30:05"}, 0, 30), "D30:5")
        self.assertEqual(locomo._turn_id({}, 2, 4), "turn4:2")

    def test_turn_text_includes_speaker_date_and_caption(self) -> None:
        text = locomo._turn_text(
            {"speaker": "Melanie", "text": "Look",
             "blip_caption": "a dog"}, "8 May 2023")
        self.assertEqual(
            text, "Melanie (8 May 2023): Look [image: a dog]")

    def test_turn_text_handles_missing_fields(self) -> None:
        self.assertEqual(locomo._turn_text({}), "")
        self.assertEqual(locomo._turn_text({"speaker": "A"}), "A")


class EvidenceParsingTest(unittest.TestCase):
    def test_packed_evidence_strings_are_split(self) -> None:
        self.assertEqual(
            locomo._evidence_ids({"evidence": ["D8:6; D9:17"]}),
            ["D8:6", "D9:17"])
        self.assertEqual(
            locomo._evidence_ids({"evidence": ["D9:1 D4:4 D4:6"]}),
            ["D9:1", "D4:4", "D4:6"])

    def test_zero_padded_evidence_is_canonicalized(self) -> None:
        self.assertEqual(
            locomo._evidence_ids({"evidence": ["D30:05"]}), ["D30:5"])

    def test_duplicate_evidence_is_deduped(self) -> None:
        self.assertEqual(
            locomo._evidence_ids({"evidence": ["D1:1", "D1:01"]}), ["D1:1"])

    def test_dict_evidence_values_are_read(self) -> None:
        self.assertEqual(
            locomo._evidence_ids({"evidence": {"a": "D1:2"}}), ["D1:2"])

    def test_missing_evidence_is_empty(self) -> None:
        self.assertEqual(locomo._evidence_ids({}), [])

    def test_malformed_evidence_tokens_are_dropped(self) -> None:
        self.assertEqual(
            locomo._evidence_ids({"evidence": ["D", "D:11:26", "D1:2"]}),
            ["D1:2"])


class AnswerParsingTest(unittest.TestCase):
    def test_string_answer(self) -> None:
        self.assertEqual(locomo._gold_answers({"answer": "7 May 2023"}),
                         ["7 May 2023"])

    def test_integer_answer_is_stringified(self) -> None:
        self.assertEqual(locomo._gold_answers({"answer": 2}), ["2"])

    def test_list_answer(self) -> None:
        self.assertEqual(
            locomo._gold_answers({"answer": ["a", " b "]}), ["a", "b"])

    def test_adversarial_answer_is_not_gold(self) -> None:
        self.assertEqual(
            locomo._gold_answers({"adversarial_answer": "nope"}), [])

    def test_category_parsing(self) -> None:
        self.assertEqual(locomo._category({"category": 4}), 4)
        self.assertEqual(locomo._category({"category": "x"}), 0)
        self.assertEqual(locomo._category({}), 0)


class RecordParsingTest(unittest.TestCase):
    def test_turn_from_tag(self) -> None:
        self.assertEqual(
            locomo._turn_from_memory(
                {"tags": ["turn:D30:05"], "body": "[D1:1] hi"}), "D30:5")

    def test_turn_from_body_prefix(self) -> None:
        self.assertEqual(
            locomo._turn_from_memory({"body": "[D2:7] hi"}), "D2:7")

    def test_turn_missing(self) -> None:
        self.assertIsNone(locomo._turn_from_memory({"body": "no id"}))


class IngestTest(unittest.TestCase):
    def test_ingest_flattens_sessions_and_tags_turns(self) -> None:
        calls: list[tuple[str, str, list[str]]] = []

        def store(text: str, topic: str, tags: list[str]) -> None:
            calls.append((text, topic, tags))

        stats = locomo.ingest_conversation(store, SAMPLE_CONV)
        self.assertEqual(stats["conversation_id"], "conv-26")
        self.assertEqual(stats["turns_stored"], 3)
        self.assertEqual(stats["turn_ids"], {"D1:1", "D1:2", "D10:5"})
        self.assertTrue(calls[0][0].startswith("[D1:1] Caroline"))
        self.assertIn("turn:D10:5", calls[-1][2])
        self.assertTrue(all(topic == "locomo-conv-26"
                            for _, topic, _ in calls))


class MetricsTest(unittest.TestCase):
    def test_token_f1_uses_multiset_overlap(self) -> None:
        self.assertAlmostEqual(metrics.token_f1("a a a", ["a a"]), 0.8, 6)

    def test_token_f1_best_gold(self) -> None:
        self.assertAlmostEqual(
            metrics.token_f1("7 May 2023", ["7 May 2023", "May"]), 1.0, 6)

    def test_recall_at_k_divides_by_gold_set(self) -> None:
        self.assertAlmostEqual(
            metrics.recall_at_k(["D1:1", "D1:2"], ["D1:1", "D1:3"], 10), 0.5)

    def test_recall_at_k_empty_gold_is_none(self) -> None:
        self.assertIsNone(metrics.recall_at_k(["D1:1"], [], 10))


class DatasetRootTest(unittest.TestCase):
    def test_datasets_root_is_the_configured_dir(self) -> None:
        self.assertEqual(datasets.datasets_root("/tmp/bench-datasets"),
                         "/tmp/bench-datasets")


if __name__ == "__main__":
    unittest.main()
