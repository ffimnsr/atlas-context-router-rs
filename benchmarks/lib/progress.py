"""Human-readable progress lines for long benchmark phases.

Suites can spend minutes ingesting or scoring. A bare ``running ...`` line
makes it impossible to tell a crawl from a hang, so this reporter emits a
line at coarse milestones (default: every 5% or 15 s) with the elapsed time
and an optional note. Output is line-based, not carriage-return based, so
captured logs and terminals both stay readable.
"""

from __future__ import annotations

import time


class Progress:
    def __init__(self, label: str, total: int, every_pct: float = 5.0,
                 every_s: float = 15.0) -> None:
        self.label = label
        self.total = max(0, int(total))
        self.every_pct = every_pct
        self.every_s = every_s
        self.started = time.monotonic()
        self._last_at = self.started
        self._last_step = 0

    def start(self, note: str = "") -> None:
        suffix = f" — {note}" if note else ""
        total = f"/{self.total}" if self.total else ""
        print(f"[{self.label}] start 0{total}{suffix}", flush=True)

    def update(self, index: int, note: str = "") -> None:
        if self.total <= 0:
            return
        step = max(1, int(self.total * self.every_pct / 100.0))
        now = time.monotonic()
        due = (index >= self.total
               or index - self._last_step >= step
               or now - self._last_at >= self.every_s)
        if not due:
            return
        self._last_step = index
        self._last_at = now
        pct = 100.0 * index / self.total
        suffix = f" — {note}" if note else ""
        print(f"[{self.label}] {index}/{self.total} ({pct:.0f}%) "
              f"{now - self.started:.1f}s{suffix}", flush=True)

    def done(self, note: str = "") -> None:
        elapsed = time.monotonic() - self.started
        suffix = f" — {note}" if note else ""
        total = f"/{self.total}" if self.total else ""
        print(f"[{self.label}] done {self.total}{total} in "
              f"{elapsed:.1f}s{suffix}", flush=True)
