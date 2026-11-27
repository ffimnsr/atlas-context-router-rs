"""Read-only access to an Atlas graph SQLite database.

Suite `codegraph` (B1-style edge scoring) and `perf` (graph size, incremental
consistency) need the raw node/edge tables. The schema is the one declared in
``packages/atlas-store-sqlite/src/migrations/001_initial_schema.sql``:
``nodes`` (qualified_name, kind, name, file_path, is_test) and ``edges``
(kind, source_qualified, target_qualified). Read-only URI mode guarantees the
harness never mutates the database.
"""

from __future__ import annotations

import sqlite3
from dataclasses import dataclass
from typing import Any

NODE_COLUMNS = "id, kind, name, qualified_name, file_path, is_test"
EDGE_COLUMNS = "kind, source_qualified, target_qualified, confidence_tier"


@dataclass
class GraphSnapshot:
    nodes: list[dict[str, Any]]
    edges: list[dict[str, Any]]

    def node_by_qn(self) -> dict[str, dict[str, Any]]:
        return {n["qualified_name"]: n for n in self.nodes}

    def edge_tuples(self, kinds: set[str] | None = None) -> set[tuple[str, str, str]]:
        return {
            (e["kind"], e["source_qualified"], e["target_qualified"])
            for e in self.edges
            if kinds is None or e["kind"] in kinds
        }

    def counts(self) -> dict[str, int]:
        kinds: dict[str, int] = {}
        for e in self.edges:
            kinds[e["kind"]] = kinds.get(e["kind"], 0) + 1
        return {"nodes": len(self.nodes), "edges": len(self.edges), **kinds}


def open_readonly(db_path: str) -> sqlite3.Connection:
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    return conn


def load_snapshot(db_path: str) -> GraphSnapshot:
    conn = open_readonly(db_path)
    try:
        nodes = [dict(row) for row in conn.execute(
            f"SELECT {NODE_COLUMNS} FROM nodes")]
        edges = [dict(row) for row in conn.execute(
            f"SELECT {EDGE_COLUMNS} FROM edges")]
    finally:
        conn.close()
    return GraphSnapshot(nodes=nodes, edges=edges)


def counts_only(db_path: str) -> dict[str, int]:
    """Cheap size probe used by perf before a full dump."""
    conn = open_readonly(db_path)
    try:
        node_count = conn.execute("SELECT COUNT(*) FROM nodes").fetchone()[0]
        edge_count = conn.execute("SELECT COUNT(*) FROM edges").fetchone()[0]
        by_kind = {
            row[0]: row[1]
            for row in conn.execute(
                "SELECT kind, COUNT(*) FROM edges GROUP BY kind")
        }
    finally:
        conn.close()
    return {"nodes": node_count, "edges": edge_count, **by_kind}
