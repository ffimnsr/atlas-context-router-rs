"""Suite registry: each module exposes run(ctx) -> report dict."""

from __future__ import annotations

from typing import Any, Callable

SuiteFn = Callable[[dict[str, Any]], dict[str, Any]]

SUITES: dict[str, str] = {
    "locomo": "suites.locomo",
    "longmemeval": "suites.longmemeval",
    "personamem": "suites.personamem",
    "crosstool": "suites.crosstool",
    "codegraph": "suites.codegraph",
    "rag": "suites.rag",
    "perf": "suites.perf",
}


def load(name: str) -> SuiteFn:
    if name not in SUITES:
        raise KeyError(f"unknown suite: {name}")
    import importlib
    module = importlib.import_module(SUITES[name])
    return module.run
