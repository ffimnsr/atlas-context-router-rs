"""Wrapper around the installed `atlas` CLI.

All invocations go through ``atlas --repo <scratch> --db <scratch>`` so no
suite ever opens the developer's real `.atlas/` database. JSON output is
parsed defensively because some commands wrap their payload.
"""

from __future__ import annotations

import json
import subprocess
from dataclasses import dataclass, field
from typing import Any

DEFAULT_TIMEOUT_S = 600


class AtlasCliError(RuntimeError):
    """atlas CLI failed or emitted unparseable output."""


def unwrap_envelope(parsed: Any) -> Any:
    """CLI `--json` output is `json_envelope(cmd, data)`:
    `{"schema_version": "atlas_cli.v1", "command": ..., "data": ...}`.
    Suites want `data`; tolerate unwrapped payloads too."""
    if (isinstance(parsed, dict)
            and "schema_version" in parsed
            and "data" in parsed):
        return parsed["data"]
    return parsed


@dataclass
class CliResult:
    args: list[str]
    returncode: int
    stdout: str
    stderr: str
    duration_ms: float

    def parsed(self) -> Any:
        return parse_json_output(self.stdout)

    def data(self) -> Any:
        """Envelope-unwrapped payload (the `data` object of `--json` output)."""
        return unwrap_envelope(self.parsed())


def parse_json_output(text: str) -> Any:
    """Extract JSON from CLI stdout.

    Handles three shapes: pure JSON, JSON preceded by log lines, and a single
    JSON object trailing after warnings. Raises ``AtlasCliError`` with a raw
    excerpt when nothing parses.
    """
    stripped = text.strip()
    if stripped:
        try:
            return json.loads(stripped)
        except json.JSONDecodeError:
            pass
    # Scan candidate windows: first '{' or '[' line to matching last closer.
    opener = None
    for i, ch in enumerate(stripped):
        if ch in "{[":
            opener = ch
            break
    if opener is not None:
        closer = "}" if opener == "{" else "]"
        start = stripped.index(opener)
        end = stripped.rfind(closer)
        if end > start:
            try:
                return json.loads(stripped[start:end + 1])
            except json.JSONDecodeError:
                pass
    raise AtlasCliError(
        "cannot parse JSON from atlas output (first 400 chars): "
        + stripped[:400].replace("\n", "\\n")
    )


def find_record_lists(node: Any, depth: int = 0) -> list[list[dict]]:
    """Find lists of dicts buried in a CLI JSON payload.

    Memory recall / query outputs wrap their rows under different keys per
    command version, so suites use this to locate the record list.
    """
    found: list[list[dict]] = []
    if depth > 6:
        return found
    if isinstance(node, list):
        if node and all(isinstance(item, dict) for item in node):
            found.append(node)
        for item in node:
            found.extend(find_record_lists(item, depth + 1))
    elif isinstance(node, dict):
        for value in node.values():
            found.extend(find_record_lists(value, depth + 1))
    return found


@dataclass
class AtlasCli:
    """Runner bound to a scratch repo + db."""

    binary: str = "atlas"
    repo: str = ""
    db: str = ""
    timeout_s: int = DEFAULT_TIMEOUT_S
    debug: bool = False
    last_error: str = field(default="", init=False)

    def base_args(self) -> list[str]:
        args = [self.binary]
        if self.repo:
            args += ["--repo", self.repo]
        if self.db:
            args += ["--db", self.db]
        return args

    def run(self, args: list[str], timeout_s: int | None = None,
            check: bool = True, cwd: str | None = None) -> CliResult:
        import time

        full = self.base_args() + args
        started = time.monotonic()
        try:
            proc = subprocess.run(
                full,
                capture_output=True,
                text=True,
                timeout=timeout_s or self.timeout_s,
                cwd=cwd,
            )
        except FileNotFoundError as exc:
            raise AtlasCliError(f"atlas binary not found: {self.binary}") from exc
        except subprocess.TimeoutExpired as exc:
            raise AtlasCliError(
                f"atlas {' '.join(args)} timed out after "
                f"{timeout_s or self.timeout_s}s"
            ) from exc
        duration_ms = (time.monotonic() - started) * 1000.0
        result = CliResult(args=args, returncode=proc.returncode,
                           stdout=proc.stdout, stderr=proc.stderr,
                           duration_ms=duration_ms)
        if self.debug:
            print(f"[atlas-cli] {' '.join(full)} -> rc={proc.returncode} "
                  f"{duration_ms:.0f}ms")
        if check and proc.returncode != 0:
            self.last_error = proc.stderr.strip() or proc.stdout.strip()
            raise AtlasCliError(
                f"atlas {' '.join(args)} failed (rc={proc.returncode}): "
                + self.last_error[:500]
            )
        return result

    # -- graph lifecycle ---------------------------------------------------

    def build(self, extra: list[str] | None = None) -> CliResult:
        return self.run(["build", "--no-backup", *(extra or [])],
                        timeout_s=max(self.timeout_s, 3600))

    def update_working_tree(self, extra: list[str] | None = None) -> CliResult:
        return self.run(["update", "--working-tree", "--no-backup", *(extra or [])],
                        timeout_s=max(self.timeout_s, 3600))

    def status_json(self) -> dict[str, Any]:
        return self.run(["status", "--json"]).parsed()

    def db_path(self) -> str:
        if self.db:
            return self.db
        import os
        return os.path.join(self.repo, ".atlas", "worldtree.db")

    # -- memory ------------------------------------------------------------

    def memory_store(self, text: str, topic: str, tags: list[str] | None = None,
                     importance: str | None = None, scope: str = "project",
                     timeout_s: int | None = None) -> CliResult:
        args = ["memory", "store", "--text", text, "--topic", topic,
                "--scope", scope]
        for tag in tags or []:
            args += ["--tag", tag]
        if importance:
            args += ["--importance", importance]
        return self.run(args, timeout_s=timeout_s or self.timeout_s)

    def memory_recall(self, query: str, topic: str | None = None,
                      limit: int = 10, tags: list[str] | None = None,
                      hybrid: bool = False) -> CliResult:
        args = ["memory", "recall", "--json", query, "--limit", str(limit)]
        if topic:
            args += ["--topic", topic]
        for tag in tags or []:
            args += ["--tag", tag]
        if hybrid:
            args += ["--hybrid"]
        return self.run(args)

    # -- graph queries ------------------------------------------------------

    def query_json(self, text: str, limit: int = 20,
                   extra: list[str] | None = None) -> CliResult:
        args = ["query", "--json", "--text", text, "--limit", str(limit),
                *(extra or [])]
        return self.run(args)

    def context_json(self, query: str, extra: list[str] | None = None) -> CliResult:
        args = ["context", "--json", "--query", query, *(extra or [])]
        return self.run(args)
