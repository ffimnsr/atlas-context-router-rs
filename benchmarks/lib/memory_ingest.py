"""Shared memory-write surfaces for benchmark ingest.

Both memory suites store many rows. A persistent MCP stdio session is far
faster than one CLI process per row and keeps the store open across the whole
corpus, so it is the default. ``cli`` remains available for comparison.
"""

from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from typing import Any

from .atlas_cli import AtlasCli
from .atlas_mcp import McpSession

MemoryStoreFn = Callable[[str, str, list[str]], None]


def cli_store(cli: AtlasCli) -> MemoryStoreFn:
    def store(text: str, topic: str, tags: list[str]) -> None:
        cli.memory_store(text=text, topic=topic, tags=tags)
    return store


def mcp_store(session: McpSession) -> MemoryStoreFn:
    def store(text: str, topic: str, tags: list[str]) -> None:
        session.call_tool("memory_store", {
            "text": text, "topic": topic, "scope": "project",
            "tags": tags,
        })
    return store


@contextmanager
def open_memory_store(ctx: dict[str, Any], cli: AtlasCli, key: str,
                      surface_flag: str) -> Iterator[tuple[MemoryStoreFn, str]]:
    """Yield ``(store, surface)``; MCP by default, CLI when requested."""
    surface = str(ctx.get(key) or "mcp")
    if surface == "cli":
        yield cli_store(cli), surface
        return
    session = McpSession(
        binary=cli.binary, repo=cli.repo,
        timeout_s=ctx.get("timeout_s", 600))
    try:
        session.start()
        names = {name.lower() for name in session.tool_names()}
        if "memory_store" not in names:
            raise RuntimeError(
                "atlas MCP server does not expose memory_store; "
                f"pass {surface_flag} cli")
        yield mcp_store(session), surface
    finally:
        session.stop()
