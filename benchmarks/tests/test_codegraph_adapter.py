"""Adapter-normalization tests for the codegraph B1 suite.

These lock the official-scorer alignment: predicted edges whose source file is
outside the answer key are not counted, dotted qualified names are matched, and
endpoint normalization drops repeat suffixes / folds Java constructors.
"""

from __future__ import annotations

import unittest
from pathlib import Path
import sys

BENCH_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCH_ROOT))

from lib.atlas_db import GraphSnapshot  # noqa: E402
from suites import codegraph  # noqa: E402


def node(qn, kind, name, path):
    return {
        "kind": kind,
        "name": name,
        "qualified_name": qn,
        "file_path": path,
        "is_test": False,
    }


class NormalizationTest(unittest.TestCase):
    def test_repeat_suffix_is_dropped(self):
        self.assertEqual(codegraph.normalize_tail("a.py", "f#3"), "f")
        self.assertEqual(codegraph.normalize_tail("a.py", "C.m#2.x"), "C.m.x")

    def test_java_constructor_is_folded(self):
        self.assertEqual(
            codegraph.normalize_tail("src/C.java", "C.C"), "C.<init>")
        self.assertEqual(
            codegraph.normalize_tail("src/C.java", "C.m"), "C.m")

    def test_dotted_key_keeps_owner(self):
        src = codegraph.parse_truth_endpoint("a.py::method:C.m")
        dst = codegraph.parse_truth_endpoint("b.py::function:f")
        key = codegraph._truth_key(src, dst)
        self.assertEqual(key, ("a.py", "C.m", "b.py", "f"))

    def test_kind_mismatch_is_not_a_key(self):
        src = codegraph.parse_truth_endpoint("a.py::module:x")
        dst = codegraph.parse_truth_endpoint("b.py::function:f")
        self.assertIsNone(codegraph._truth_key(src, dst))


class SourceScopeTest(unittest.TestCase):
    def snapshot(self):
        nodes = [
            node("app/main.py", "file", "main.py", "app/main.py"),
            node("app/main.py::fn::run", "function", "run", "app/main.py"),
            node("tests/test_x.py", "file", "test_x.py", "tests/test_x.py"),
            node("tests/test_x.py::fn::check", "function", "check",
                 "tests/test_x.py"),
        ]
        edges = [
            {"kind": "calls", "source_qualified": "app/main.py::fn::run",
             "target_qualified": "tests/test_x.py::fn::check",
             "confidence_tier": "definite"},
            {"kind": "calls", "source_qualified": "tests/test_x.py::fn::check",
             "target_qualified": "app/main.py::fn::run",
             "confidence_tier": "definite"},
        ]
        return GraphSnapshot(nodes=nodes, edges=edges)

    def test_out_of_key_source_edges_are_ignored(self):
        atlas = codegraph.atlas_edges(
            self.snapshot(), False, {"app/main.py"})
        calls = atlas["groups"]["calls"]
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls, {("app/main.py", "run",
                                   "tests/test_x.py", "check")})

    def test_missing_key_keeps_all_sources(self):
        atlas = codegraph.atlas_edges(self.snapshot(), False, None)
        self.assertEqual(len(atlas["groups"]["calls"]), 2)


if __name__ == "__main__":
    unittest.main()
