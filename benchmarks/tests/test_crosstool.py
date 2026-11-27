"""Unit tests for crosstool retrieval shapes and MCP tool aliases."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from suites import crosstool  # noqa: E402


class HarvestTest(unittest.TestCase):
    def test_query_match_qn_splits_file_and_symbol(self) -> None:
        hits = {"files": [], "symbols": []}
        crosstool._harvest(
            {"qn": "erpnext/accounts/general_ledger.py::fn::make_gl_entries",
             "kind": "function"}, hits["files"], hits["symbols"])
        self.assertEqual(
            hits["files"], ["erpnext/accounts/general_ledger.py"])
        self.assertEqual(hits["symbols"], ["make_gl_entries"])

    def test_context_node_is_nested(self) -> None:
        hits = {"files": [], "symbols": []}
        crosstool._harvest(
            {"node": {"name": "calculate_taxes_and_totals",
                      "file_path": "erpnext/controllers/taxes_and_totals.py"}},
            hits["files"], hits["symbols"])
        self.assertEqual(
            hits["files"], ["erpnext/controllers/taxes_and_totals.py"])
        self.assertEqual(hits["symbols"], ["calculate_taxes_and_totals"])


class FactCoverageTest(unittest.TestCase):
    def test_glob_anchor_matches_file(self) -> None:
        fact = {"anchors": [
            {"file": "erpnext/accounts/doctype/sales_invoice/*.py"}]}
        hits = {"files": [
            "erpnext/accounts/doctype/sales_invoice/sales_invoice.py"],
            "symbols": []}
        self.assertTrue(crosstool.fact_covered(fact, hits))

    def test_symbol_anchor_matches_symbol(self) -> None:
        fact = {"anchors": [
            {"file": "erpnext/accounts/general_ledger.py",
             "symbol": "make_gl_entries"}]}
        hits = {
            "files": ["erpnext/accounts/general_ledger.py"],
            "symbols": ["make_gl_entries"],
        }
        self.assertTrue(crosstool.fact_covered(fact, hits))

    def test_file_alone_does_not_satisfy_symbol_anchor(self) -> None:
        fact = {"anchors": [
            {"file": "erpnext/accounts/general_ledger.py",
             "symbol": "make_gl_entries"}]}
        hits = {
            "files": ["erpnext/accounts/general_ledger.py"],
            "symbols": ["unrelated"],
        }
        self.assertFalse(crosstool.fact_covered(fact, hits))

    def test_symbol_alone_does_not_satisfy_file_anchor(self) -> None:
        fact = {"anchors": [
            {"file": "erpnext/accounts/general_ledger.py",
             "symbol": "make_gl_entries"}]}
        hits = {"files": [], "symbols": ["make_gl_entries"]}
        self.assertFalse(crosstool.fact_covered(fact, hits))

    def test_missing_anchor_is_not_covered(self) -> None:
        fact = {"anchors": [{"file": "erpnext/missing.py"}]}
        hits = {"files": ["erpnext/other.py"], "symbols": []}
        self.assertFalse(crosstool.fact_covered(fact, hits))


class AnchorVerificationTest(unittest.TestCase):
    def _spec(self, symbol: str) -> dict[str, Any]:
        return {"questions": [{"id": "q1", "key_facts": [{
            "id": "f1",
            "anchors": [{"file": "erpnext/*.py", "symbol": symbol}],
        }]}]}

    def test_symbol_present_in_matched_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "erpnext").mkdir()
            (root / "erpnext" / "general_ledger.py").write_text(
                "def make_gl_entries():\n    pass\n", encoding="utf-8")
            result = crosstool.verify_anchors(
                self._spec("make_gl_entries"), str(root))
        self.assertEqual(result["unresolved"], [])

    def test_missing_symbol_is_reported(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "erpnext").mkdir()
            (root / "erpnext" / "general_ledger.py").write_text(
                "def unrelated():\n    pass\n", encoding="utf-8")
            result = crosstool.verify_anchors(
                self._spec("make_gl_entries"), str(root))
        self.assertEqual(len(result["unresolved"]), 1)
        self.assertEqual(result["unresolved"][0]["kind"], "symbol")

    def test_missing_glob_is_reported(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "erpnext").mkdir()
            result = crosstool.verify_anchors(
                self._spec("make_gl_entries"), str(root))
        self.assertEqual(len(result["unresolved"]), 1)
        self.assertEqual(result["unresolved"][0]["kind"], "glob")


class FakeMcpSession:
    def __init__(self, names: list[str]) -> None:
        self._names = names

    def find_tool(self, name: str) -> dict[str, Any] | None:
        for candidate in self._names:
            if candidate.lower() == name.lower():
                return {"name": candidate}
        return None


class ToolAliasTest(unittest.TestCase):
    def test_alias_resolves_to_canonical_mcp_tool(self) -> None:
        session = FakeMcpSession(["query_graph", "get_context"])
        tool = crosstool.resolve_tool(session, "atlas_query")
        self.assertEqual(tool, {"name": "query_graph"})

    def test_canonical_name_still_resolves(self) -> None:
        session = FakeMcpSession(["query_graph"])
        tool = crosstool.resolve_tool(session, "query_graph")
        self.assertEqual(tool, {"name": "query_graph"})

    def test_unknown_tool_returns_none(self) -> None:
        session = FakeMcpSession(["query_graph"])
        self.assertIsNone(crosstool.resolve_tool(session, "atlas_missing"))

    def test_query_arguments_map_to_mcp_shape(self) -> None:
        mapped = crosstool._map_tool_args(
            "atlas_query", {"text": "make_gl_entries", "limit": None})
        self.assertEqual(mapped, {"text": "make_gl_entries", "limit": 20,
                                  "include_files": True})

    def test_context_arguments_map_to_target(self) -> None:
        mapped = crosstool._map_tool_args(
            "atlas_context", {"query": "make_gl_entries"})
        self.assertEqual(mapped, {"target": {"kind": "query",
                                             "query": "make_gl_entries"}})


if __name__ == "__main__":
    unittest.main()
