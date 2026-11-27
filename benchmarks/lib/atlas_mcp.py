"""Minimal MCP stdio JSON-RPC client for `atlas serve --direct-stdio`.

Implements just enough of the MCP 2026-07-28 stdio transport for the
harness: newline-delimited JSON-RPC, ``initialize`` handshake,
``notifications/initialized``, ``tools/list``, ``tools/call``. Used by the
crosstool agent mode and the perf tool-latency probe.
"""

from __future__ import annotations

import json
import os
import subprocess
import threading
import time
from collections import deque
from queue import Empty, Queue
from typing import Any

PROTOCOL_VERSIONS = ("2026-07-28", "2025-06-18", "2025-03-26")


class McpError(RuntimeError):
    pass


class McpSession:
    def __init__(self, binary: str = "atlas", repo: str = "", db: str = "",
                 timeout_s: int = 30):
        self.binary = binary
        self.repo = repo
        self.db = db
        self.timeout_s = timeout_s
        self._proc: subprocess.Popen[str] | None = None
        self._responses: "Queue[dict[str, Any]]" = Queue()
        self._stderr_tail: deque[str] = deque(maxlen=20)
        self._next_id = 1
        self.tools: list[dict[str, Any]] = []
        self.negotiated_version = ""
        self.server_name = "unknown"

    # -- lifecycle ---------------------------------------------------------

    def start(self) -> None:
        args = [self.binary]
        if self.repo:
            args += ["--repo", self.repo]
        if self.db:
            args += ["--db", self.db]
        args += ["serve", "--direct-stdio"]
        self._proc = subprocess.Popen(
            args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True,
        )
        reader = threading.Thread(target=self._read_loop, daemon=True)
        reader.start()
        drain = threading.Thread(target=self._drain_stderr, daemon=True)
        drain.start()
        result = None
        last_error = None
        # rmcp negotiates the version; try newest first so a binary built
        # against an older spec revision still initializes.
        for version in PROTOCOL_VERSIONS:
            try:
                result = self._request("initialize", {
                    "protocolVersion": version,
                    "capabilities": {},
                    "clientInfo": {"name": "atlas-bench", "version": "0.1.0"},
                })
                self.negotiated_version = version
                break
            except McpError as exc:
                last_error = exc
        if result is None:
            self.stop()
            raise McpError(
                "initialize failed for all protocol versions "
                f"{PROTOCOL_VERSIONS}: {last_error}")
        server_info = result.get("serverInfo", {})
        self.server_name = server_info.get("name", "unknown")
        self._notify("notifications/initialized")
        self.tools = self._request("tools/list", {}).get("tools", [])

    def stop(self) -> None:
        if self._proc is None:
            return
        try:
            if self._proc.stdin:
                self._proc.stdin.close()
        except Exception:
            pass
        try:
            self._proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self._proc.kill()
        self._proc = None

    def __enter__(self) -> "McpSession":
        self.start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self.stop()

    # -- transport ---------------------------------------------------------

    def _read_loop(self) -> None:
        assert self._proc is not None and self._proc.stdout is not None
        for line in self._proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if message.get("method") and message.get("id") is None:
                continue  # server notification; harness ignores
            self._responses.put(message)
        # Drain marker so blocked callers wake up.
        self._responses.put({"_closed": True})

    def _drain_stderr(self) -> None:
        """Keep the stderr pipe empty so a chatty server cannot deadlock."""
        assert self._proc is not None and self._proc.stderr is not None
        try:
            for line in self._proc.stderr:
                self._stderr_tail.append(line.rstrip())
        except Exception:
            pass

    def _send(self, payload: dict[str, Any]) -> None:
        if self._proc is None or self._proc.stdin is None:
            raise McpError("MCP session not started")
        try:
            self._proc.stdin.write(json.dumps(payload) + "\n")
            self._proc.stdin.flush()
        except (BrokenPipeError, ValueError) as exc:
            tail = "\n".join(self._stderr_tail) or "(no stderr)"
            raise McpError(
                f"MCP server closed the transport: {tail[-800:]}") from exc

    def _notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        self._send({"jsonrpc": "2.0", "method": method,
                    "params": params or {}})

    def _request(self, method: str, params: dict[str, Any]) -> Any:
        request_id = self._next_id
        self._next_id += 1
        self._send({"jsonrpc": "2.0", "id": request_id,
                    "method": method, "params": params})
        deadline = time.monotonic() + self.timeout_s
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise McpError(f"MCP {method} timed out after {self.timeout_s}s")
            try:
                message = self._responses.get(timeout=remaining)
            except Empty:
                continue
            if message.get("_closed"):
                raise McpError("MCP server closed the stream")
            if message.get("id") != request_id:
                continue  # not ours; leave for another caller
            if "error" in message:
                raise McpError(f"MCP {method} error: {message['error']}")
            return message.get("result", {})

    # -- tools -------------------------------------------------------------

    def tool_names(self) -> list[str]:
        return [t.get("name", "") for t in self.tools]

    def find_tool(self, name: str) -> dict[str, Any] | None:
        wanted = name.lower()
        for tool in self.tools:
            if tool.get("name", "").lower() == wanted:
                return tool
        return None

    def call_tool(self, name: str, arguments: dict[str, Any],
                  timeout_s: int | None = None) -> dict[str, Any]:
        previous = self.timeout_s
        if timeout_s:
            self.timeout_s = timeout_s
        try:
            result = self._request("tools/call", {"name": name,
                                                  "arguments": arguments})
        finally:
            self.timeout_s = previous
        if result.get("isError"):
            text = _first_text(result)
            raise McpError(f"tool {name} returned error: {text[:300]}")
        return result


def _first_text(result: dict[str, Any]) -> str:
    content = result.get("content", [])
    parts = [c.get("text", "") for c in content if isinstance(c, dict)]
    return "\n".join(p for p in parts if p)


def structured_content(result: dict[str, Any]) -> Any:
    """Return structuredContent when present, else parsed text, else text."""
    if "structuredContent" in result:
        return result["structuredContent"]
    text = _first_text(result)
    try:
        return json.loads(text)
    except (json.JSONDecodeError, TypeError):
        return text


def atlas_env(repo: str | None = None, db: str | None = None) -> dict[str, str]:
    """Environment for spawning atlas with an isolated repo."""
    env = dict(os.environ)
    if repo:
        env.setdefault("ATLAS_REPO", repo)
    if db:
        env.setdefault("ATLAS_DB", db)
    return env
