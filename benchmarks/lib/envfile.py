"""Load benchmark credentials from ``benchmarks/.env``.

Stdlib-only ``.env`` reader so the harness does not need python-dotenv.
Supports blank lines, ``#`` comments, ``export KEY=VALUE``, and single- or
double-quoted values. Only ``ATLAS_BENCH_*`` keys are applied, and existing
process environment variables always win. Values are never echoed; malformed
lines report only line numbers.
"""

from __future__ import annotations

import os
import re
from pathlib import Path

_KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_EXPORT_PREFIX = "export "
# Benchmark credentials only. Refuse to let a stray .env rewrite PATH or
# other process-wide state used by atlas subprocesses.
_KEY_PREFIX = "ATLAS_BENCH_"


def parse_env_text(text: str) -> tuple[dict[str, str], list[int]]:
    """Parse ``.env`` text into values plus malformed line numbers.

    Full-line comments and blank lines are ignored. A value may be wrapped in
    matching single or double quotes; quotes are removed and no variable
    expansion is performed.
    """
    values: dict[str, str] = {}
    malformed: list[int] = []
    for lineno, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith(_EXPORT_PREFIX):
            line = line[len(_EXPORT_PREFIX):].lstrip()
        if "=" not in line:
            malformed.append(lineno)
            continue
        key, value = line.split("=", 1)
        key = key.strip()
        value = value.strip()
        if not _KEY_RE.match(key):
            malformed.append(lineno)
            continue
        if (len(value) >= 2 and value[0] == value[-1]
                and value[0] in ("'", '"')):
            value = value[1:-1]
        values[key] = value
    return values, malformed


def load_env_file(path: Path) -> tuple[int, list[int]]:
    """Load ``path`` into ``os.environ`` without overriding existing keys.

    Returns ``(applied_count, malformed_line_numbers)``. A missing or
    unreadable file is treated as absent and reports zero applied values.
    """
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return 0, []
    values, malformed = parse_env_text(text)
    applied = 0
    for key, value in values.items():
        if not key.startswith(_KEY_PREFIX):
            continue
        if key in os.environ:
            continue
        os.environ[key] = value
        applied += 1
    return applied, malformed
