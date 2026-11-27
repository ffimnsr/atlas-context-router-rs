"""Unit tests for CLI command shapes used by the benchmark suites."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest import mock

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from lib.atlas_cli import AtlasCli, CliResult  # noqa: E402


def _ok(args: list[str]) -> CliResult:
    return CliResult(args=args, returncode=0, stdout="{}", stderr="",
                     duration_ms=0.0)


class QueryCommandTest(unittest.TestCase):
    def setUp(self) -> None:
        self.cli = AtlasCli(binary="atlas", repo="/tmp/repo",
                            db="/tmp/worldtree.db")

    def test_query_uses_positional_text(self) -> None:
        calls: list[list[str]] = []

        def fake_run(args: list[str], **_kwargs: object) -> CliResult:
            calls.append(args)
            return _ok(args)

        with mock.patch.object(self.cli, "run", side_effect=fake_run):
            self.cli.query_json("sales_invoice gl entries", limit=7,
                                extra=["--include-files"])
        self.assertEqual(
            calls[0],
            ["query", "--json", "sales_invoice gl entries",
             "--limit", "7", "--include-files"])
        self.assertNotIn("--text", calls[0])

    def test_context_uses_positional_target(self) -> None:
        calls: list[list[str]] = []

        def fake_run(args: list[str], **_kwargs: object) -> CliResult:
            calls.append(args)
            return _ok(args)

        with mock.patch.object(self.cli, "run", side_effect=fake_run):
            self.cli.context_json("make_gl_entries")
        self.assertEqual(
            calls[0], ["context", "--json", "make_gl_entries"])
        self.assertNotIn("--query", calls[0])


if __name__ == "__main__":
    unittest.main()
