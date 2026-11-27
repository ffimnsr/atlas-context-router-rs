"""Unit tests for the stdlib ``benchmarks/.env`` loader."""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from lib import envfile  # noqa: E402


class ParseEnvTextTest(unittest.TestCase):
    def test_comments_blanks_export_and_quotes(self) -> None:
        values, malformed = envfile.parse_env_text(
            "\n"
            "# comment\n"
            "ATLAS_BENCH_LLM_BASE_URL=https://opencode.ai/inference/go/openai/v1\n"
            "export ATLAS_BENCH_LLM_API_KEY='secret-value'\n"
            "ATLAS_BENCH_LLM_MODEL=\"glm-5.3\"\n"
        )
        self.assertEqual(malformed, [])
        self.assertEqual(values["ATLAS_BENCH_LLM_BASE_URL"],
                         "https://opencode.ai/inference/go/openai/v1")
        self.assertEqual(values["ATLAS_BENCH_LLM_API_KEY"], "secret-value")
        self.assertEqual(values["ATLAS_BENCH_LLM_MODEL"], "glm-5.3")

    def test_malformed_lines_report_only_line_numbers(self) -> None:
        values, malformed = envfile.parse_env_text(
            "GOOD=value\n"
            "not a pair\n"
            "9BAD=value\n"
            "ALSO_GOOD=value\n"
        )
        self.assertEqual(malformed, [2, 3])
        self.assertEqual(values, {"GOOD": "value", "ALSO_GOOD": "value"})

    def test_value_may_contain_equals_and_spaces(self) -> None:
        values, malformed = envfile.parse_env_text(
            "TOKEN=a=b=c\n"
            "PHRASE=two words\n"
        )
        self.assertEqual(malformed, [])
        self.assertEqual(values["TOKEN"], "a=b=c")
        self.assertEqual(values["PHRASE"], "two words")

    def test_empty_value_is_preserved(self) -> None:
        values, malformed = envfile.parse_env_text("EMPTY=\n")
        self.assertEqual(malformed, [])
        self.assertEqual(values, {"EMPTY": ""})


class LoadEnvFileTest(unittest.TestCase):
    def test_existing_environment_wins(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ".env"
            path.write_text(
                "ATLAS_BENCH_LLM_MODEL=from-file\n"
                "ATLAS_BENCH_JUDGE_MODEL=from-file\n",
                encoding="utf-8")
            with mock.patch.dict(
                    os.environ,
                    {"ATLAS_BENCH_LLM_MODEL": "from-shell"},
                    clear=True):
                applied, malformed = envfile.load_env_file(path)
                self.assertEqual(
                    os.environ["ATLAS_BENCH_LLM_MODEL"], "from-shell")
                self.assertEqual(
                    os.environ["ATLAS_BENCH_JUDGE_MODEL"], "from-file")
        self.assertEqual(malformed, [])
        self.assertEqual(applied, 1)

    def test_missing_file_is_absent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            applied, malformed = envfile.load_env_file(
                Path(tmp) / "missing.env")
        self.assertEqual((applied, malformed), (0, []))

    def test_non_benchmark_keys_are_ignored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ".env"
            path.write_text(
                "PATH=/tmp/evil\n"
                "ATLAS_BENCH_LLM_MODEL=glm-5.3\n",
                encoding="utf-8")
            with mock.patch.dict(os.environ, {}, clear=True):
                applied, malformed = envfile.load_env_file(path)
                self.assertNotIn("PATH", os.environ)
                self.assertEqual(
                    os.environ["ATLAS_BENCH_LLM_MODEL"], "glm-5.3")
        self.assertEqual(malformed, [])
        self.assertEqual(applied, 1)

    def test_malformed_file_applies_valid_lines(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ".env"
            path.write_text(
                "ATLAS_BENCH_LLM_API_KEY=secret\n"
                "broken line\n",
                encoding="utf-8")
            with mock.patch.dict(os.environ, {}, clear=True):
                applied, malformed = envfile.load_env_file(path)
                value = os.environ["ATLAS_BENCH_LLM_API_KEY"]
        self.assertEqual(value, "secret")
        self.assertEqual(applied, 1)
        self.assertEqual(malformed, [2])


if __name__ == "__main__":
    unittest.main()
