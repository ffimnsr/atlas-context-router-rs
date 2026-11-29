"""Residual-report tests for ``scripts/codegraph_misses.py``.

These lock the analysis-only ``--by-cat``/``--fp-tiers`` modes: FN grouping by
truth category, FP grouping by our confidence tier, per-group P/R/F1, and the
guarantee that the report mirrors scorer key construction (source-file scoping,
import scaffolding excluded, unresolvable endpoints dropped). Nothing here
feeds a benchmark score.
"""

from __future__ import annotations

import contextlib
import io
import json
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path

BENCH_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCH_ROOT))
sys.path.insert(0, str(BENCH_ROOT / "scripts"))

import codegraph_misses as misses  # noqa: E402
from lib.atlas_db import GraphSnapshot  # noqa: E402


def node(qn, kind, name, path, is_test=0):
    return {
        "kind": kind,
        "name": name,
        "qualified_name": qn,
        "file_path": path,
        "is_test": is_test,
    }


def edge(kind, src, dst, tier):
    return {
        "kind": kind,
        "source_qualified": src,
        "target_qualified": dst,
        "confidence_tier": tier,
    }


def truth_fixture():
    return {
        "files": ["app/main.py", "lib/x.py"],
        "shadowed": set(),
        "edges": [
            {"from": "app/main.py::function:run", "to": "lib/x.py::function:target",
             "rel": "CALLS", "cat": "call"},
            {"from": "app/main.py::function:run", "to": "lib/x.py::class:Thing",
             "rel": "CALLS", "cat": "ctor"},
            {"from": "app/main.py", "to": "lib/x.py::function:target",
             "rel": "IMPORTS", "cat": "import"},
            {"from": "app/main.py", "to": "lib/x.py",
             "rel": "IMPORTS_FROM", "cat": "import"},
            {"from": "app/main.py::class:C", "to": "lib/x.py::class:Base",
             "rel": "INHERITS", "cat": "heritage"},
        ],
    }


NODES = [
    node("app/main.py", "file", "main.py", "app/main.py"),
    node("app/main.py::fn::run", "function", "run", "app/main.py"),
    node("app/main.py::class::C", "class", "C", "app/main.py"),
    node("app/main.py::import::x", "import", "x", "app/main.py"),
    node("lib/x.py", "file", "x.py", "lib/x.py"),
    node("lib/x.py::fn::target", "function", "target", "lib/x.py"),
    node("lib/x.py::class::Thing", "class", "Thing", "lib/x.py"),
    node("lib/x.py::class::Other", "class", "Other", "lib/x.py"),
    node("lib/x.py::class::Base", "class", "Base", "lib/x.py"),
    node("other/o.py", "file", "o.py", "other/o.py"),
    node("other/o.py::fn::ext", "function", "ext", "other/o.py"),
]

EDGES = [
    # TP: truth call edge is predicted.
    edge("calls", "app/main.py::fn::run", "lib/x.py::fn::target", "definite"),
    # FP: resolved but absent from truth.
    edge("calls", "app/main.py::fn::run", "lib/x.py::class::Other",
         "same_file"),
    # FP: self-loop (truth never scores self-edges).
    edge("calls", "app/main.py::fn::run", "app/main.py::fn::run", "same_file"),
    # TP: symbol import.
    edge("imports", "app/main.py", "lib/x.py::fn::target", "import_symbol"),
    # TP: file import.
    edge("imports", "app/main.py", "lib/x.py", "import_file"),
    # Excluded: import scaffolding target.
    edge("imports", "app/main.py", "app/main.py::import::x", "import_file"),
    # TP: heritage.
    edge("extends", "app/main.py::class::C", "lib/x.py::class::Base",
         "heritage_import"),
    # Ignored: source file outside the answer key.
    edge("calls", "other/o.py::fn::ext", "lib/x.py::fn::target", "definite"),
    # Dropped: dangling target is not a graph node.
    edge("calls", "app/main.py::fn::run", "lib/x.py::fn::missing", "text"),
]


class ResidualReportTest(unittest.TestCase):
    def report(self):
        return misses.residual_report(
            truth_fixture(), GraphSnapshot(nodes=list(NODES), edges=list(EDGES)))

    def test_group_totals(self):
        report = self.report()
        calls = report["groups"]["calls"]
        self.assertEqual(calls["truth"], 2)
        self.assertEqual(calls["tp"], 1)
        self.assertEqual(calls["fn"], 1)
        self.assertEqual(calls["fp"], 2)
        self.assertEqual(report["totals"], {"tp": 4, "fp": 2, "fn": 1})

    def test_fn_is_grouped_by_truth_category(self):
        calls = self.report()["groups"]["calls"]
        self.assertEqual(calls["fn_by_cat"], {"ctor": 1})
        self.assertEqual(calls["truth_by_cat"], {"call": 1, "ctor": 1})

    def test_fp_is_grouped_by_confidence_tier(self):
        calls = self.report()["groups"]["calls"]
        self.assertEqual(calls["fp_by_tier"], {"same_file": 2})

    def test_import_scaffolding_is_excluded_from_fp(self):
        groups = self.report()["groups"]
        self.assertEqual(groups["imports_file"]["fp"], 0)
        self.assertEqual(groups["imports_file"]["tp"], 1)
        self.assertEqual(groups["imports_symbol"]["fp"], 0)
        self.assertEqual(groups["imports_symbol"]["tp"], 1)

    def test_out_of_key_source_and_dangling_targets_are_ignored(self):
        # Only the two in-key FPs are counted; the other/o.py edge and the
        # dangling chain-text edge never enter the prediction set.
        self.assertEqual(self.report()["groups"]["calls"]["fp"], 2)

    def test_precision_recall_f1(self):
        calls = self.report()["groups"]["calls"]
        self.assertEqual(calls["precision"], 0.3333)
        self.assertEqual(calls["recall"], 0.5)
        self.assertEqual(calls["f1"], 0.4)

    def test_report_is_deterministic(self):
        self.assertEqual(self.report(), self.report())

    def test_json_is_stable_when_sorted(self):
        first = json.dumps(self.report(), sort_keys=True)
        second = json.dumps(self.report(), sort_keys=True)
        self.assertEqual(first, second)


class CliModeTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def write_truth(self):
        truth_dir = self.root / "truth"
        truth_dir.mkdir()
        with (truth_dir / "edges.jsonl").open("w") as handle:
            for raw in truth_fixture()["edges"]:
                handle.write(json.dumps(raw) + "\n")
        with (truth_dir / "files.jsonl").open("w") as handle:
            for path in truth_fixture()["files"]:
                handle.write(json.dumps({"path": path}) + "\n")
        return truth_dir

    def write_db(self):
        db = self.root / "graph.db"
        conn = sqlite3.connect(db)
        conn.execute(
            "CREATE TABLE nodes (id INTEGER PRIMARY KEY, kind TEXT, name TEXT,"
            " qualified_name TEXT, file_path TEXT, is_test INTEGER)")
        conn.execute(
            "CREATE TABLE edges (kind TEXT, source_qualified TEXT,"
            " target_qualified TEXT, confidence_tier TEXT)")
        for index, entry in enumerate(NODES):
            conn.execute("INSERT INTO nodes VALUES (?,?,?,?,?,?)", (
                index, entry["kind"], entry["name"],
                entry["qualified_name"], entry["file_path"],
                entry["is_test"]))
        for entry in EDGES:
            conn.execute("INSERT INTO edges VALUES (?,?,?,?)", (
                entry["kind"], entry["source_qualified"],
                entry["target_qualified"], entry["confidence_tier"]))
        conn.commit()
        conn.close()
        return db

    def test_cli_modes_print_and_write_json(self):
        truth_dir = self.write_truth()
        db = self.write_db()
        out = self.root / "report.json"
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = misses.main([
                "--truth-dir", str(truth_dir), "--db", str(db),
                "--by-cat", "--fp-tiers", "--json", str(out)])
        self.assertEqual(code, 0)
        text = buffer.getvalue()
        self.assertIn("[residual] calls", text)
        self.assertIn("[by-cat] calls", text)
        self.assertIn("[fp-tier] calls", text)
        payload = json.loads(out.read_text())
        self.assertEqual(payload["groups"]["calls"]["fn"], 1)
        self.assertEqual(payload["totals"], {"tp": 4, "fp": 2, "fn": 1})


if __name__ == "__main__":
    unittest.main()
