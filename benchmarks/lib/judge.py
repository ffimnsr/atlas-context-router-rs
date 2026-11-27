"""OpenAI-compatible LLM client plus the two judges the suites need.

Stdlib-only (``urllib.request``). The reader model and the judge model are
configured separately so one model can play every LLM role, matching the
fairness rule in graphify's BENCHMARKS.md. All calls carry a token ledger
written into every suite report.
"""

from __future__ import annotations

import json
import os
import re
import time
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass, field
from typing import Any

DEFAULT_API_KEY_ENV = "ATLAS_BENCH_LLM_API_KEY"
FALLBACK_KEY_ENVS = ("OPENAI_API_KEY", "MOONSHOT_API_KEY", "ANTHROPIC_API_KEY")


class LlmUnavailable(RuntimeError):
    """Raised when no model endpoint/key is configured."""


@dataclass
class TokenLedger:
    prompt: int = 0
    completion: int = 0
    calls: int = 0

    def add(self, usage: dict[str, Any] | None) -> None:
        if not usage:
            return
        self.prompt += int(usage.get("prompt_tokens", 0) or 0)
        self.completion += int(usage.get("completion_tokens", 0) or 0)
        self.calls += 1

    def as_dict(self) -> dict[str, int]:
        return {"prompt_tokens": self.prompt,
                "completion_tokens": self.completion,
                "calls": self.calls}


@dataclass
class LlmClient:
    base_url: str = ""
    model: str = ""
    api_key: str = ""
    api_key_env: str = DEFAULT_API_KEY_ENV
    timeout_s: int = 180
    temperature: float = 0.0
    max_retries: int = 3
    user_agent: str = "atlas-benchmark/0.1"
    # OpenCode Go asks for a stable per-conversation session id; harmless for
    # other OpenAI-compatible endpoints that ignore unknown headers.
    session_id: str = field(
        default_factory=lambda: "atlas-bench-" + uuid.uuid4().hex)
    # Separate judge model so one model can play every LLM role (graphify
    # fairness rule); empty means "same as reader model".
    judge_model_name: str = ""
    ledger: TokenLedger = field(default_factory=TokenLedger)

    def available(self) -> bool:
        return bool(self.base_url and self.model and self.api_key)

    def require(self) -> None:
        missing = []
        if not self.base_url:
            missing.append(f"env ATLAS_BENCH_LLM_BASE_URL (OpenAI-compatible URL)")
        if not self.model:
            missing.append("--llm-model")
        if not self.api_key:
            missing.append(f"env {DEFAULT_API_KEY_ENV} (or OPENAI_API_KEY)")
        if missing:
            raise LlmUnavailable(
                "LLM steps skipped; configure: " + ", ".join(missing)
            )

    def chat(self, messages: list[dict[str, Any]],
             tools: list[dict[str, Any]] | None = None,
             model: str | None = None,
             temperature: float | None = None) -> dict[str, Any]:
        self.require()
        payload: dict[str, Any] = {
            "model": model or self.model,
            "messages": messages,
            "temperature": self.temperature if temperature is None else temperature,
        }
        if tools:
            payload["tools"] = tools
        body = json.dumps(payload).encode("utf-8")
        url = f"{self.base_url}/chat/completions"
        headers = {
            "Content-Type": "application/json",
            "Authorization": f"Bearer {self.api_key}",
            "User-Agent": self.user_agent,
            "x-opencode-session": self.session_id,
        }
        last_error = ""
        for attempt in range(self.max_retries):
            request = urllib.request.Request(url, data=body, headers=headers)
            try:
                with urllib.request.urlopen(request, timeout=self.timeout_s) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                self.ledger.add(data.get("usage"))
                return data
            except urllib.error.HTTPError as exc:
                detail = ""
                try:
                    detail = exc.read().decode("utf-8", "replace")[:500]
                except OSError:
                    pass
                finally:
                    exc.close()
                last_error = f"HTTP {exc.code} {exc.reason}"
                if detail:
                    last_error += f": {detail}"
                time.sleep(1.5 * (attempt + 1))
            except (urllib.error.URLError, json.JSONDecodeError,
                    TimeoutError, OSError) as exc:
                last_error = str(exc)
                time.sleep(1.5 * (attempt + 1))
        raise LlmUnavailable(f"LLM call failed after retries: {last_error}")

    def complete_text(self, system: str, user: str,
                      model: str | None = None) -> str:
        data = self.chat(
            [{"role": "system", "content": system},
             {"role": "user", "content": user}],
            model=model,
        )
        choices = data.get("choices", [])
        if not choices:
            raise LlmUnavailable("LLM returned no choices")
        return choices[0].get("message", {}).get("content", "") or ""


def extract_json(text: str) -> Any:
    """Extract the first JSON object/array from a model response."""
    cleaned = text.strip()
    cleaned = re.sub(r"^```(?:json)?", "", cleaned).strip()
    cleaned = re.sub(r"```$", "", cleaned).strip()
    opener = None
    for ch in cleaned:
        if ch in "{[":
            opener = ch
            break
        if not ch.isspace():
            break
    if opener is None:
        raise ValueError(f"no JSON in response: {cleaned[:200]}")
    closer = "}" if opener == "{" else "]"
    start = cleaned.index(opener)
    depth = 0
    for i in range(start, len(cleaned)):
        if cleaned[i] == opener:
            depth += 1
        elif cleaned[i] == closer:
            depth -= 1
            if depth == 0:
                return json.loads(cleaned[start:i + 1])
    raise ValueError(f"unbalanced JSON in response: {cleaned[:200]}")


# ---------------------------------------------------------------------------
# Judges
# ---------------------------------------------------------------------------

def judge_model_for(client: LlmClient) -> str:
    """Judge model: explicit judge model override, else the reader model."""
    return getattr(client, "judge_model_name", "") or client.model


def judge_key_facts(client: LlmClient, question: str, answer: str,
                    facts: dict[str, str]) -> dict[str, Any]:
    """Grade ``answer`` against atomic key facts (graphify formula).

    ``facts`` maps fact id -> required fact text. Returns per-fact verdicts
    (covered / partial / missing) plus a verbatim quote per fact so grades
    are auditable, and the coverage score.
    """
    from .metrics import key_fact_coverage

    client.require()
    fact_block = "\n".join(
        f"- [{fid}] {text}" for fid, text in facts.items())
    system = (
        "You grade answers against atomic key facts. For each fact decide "
        "whether the answer covers it: 'covered' (the fact is stated "
        "correctly), 'partial' (related but incomplete or partly wrong), or "
        "'missing'. Judge only against the answer text. Reply with JSON only: "
        '{"facts": {"<fact_id>": {"verdict": "covered|partial|missing", '
        '"quote": "<verbatim quote from the answer or empty>"}}}'
    )
    user = (f"Question:\n{question}\n\nAnswer to grade:\n{answer}\n\n"
            f"Key facts:\n{fact_block}")
    text = client.complete_text(system, user, model=judge_model_for(client))
    parsed = extract_json(text)
    raw = parsed.get("facts", parsed) if isinstance(parsed, dict) else {}
    verdicts: dict[str, str] = {}
    quotes: dict[str, str] = {}
    for fid in facts:
        entry = raw.get(fid, {}) if isinstance(raw, dict) else {}
        verdict = entry.get("verdict", "missing") if isinstance(entry, dict) else entry
        verdicts[fid] = verdict if verdict in ("covered", "partial", "missing") else "missing"
        if isinstance(entry, dict):
            quotes[fid] = str(entry.get("quote", ""))
    return {
        "verdicts": verdicts,
        "quotes": quotes,
        "coverage": key_fact_coverage(verdicts),
    }


def judge_answer_correct(client: LlmClient, question: str, answer: str,
                          gold: str) -> dict[str, Any]:
    """Binary correctness judge (LongMemEval / B5 style)."""
    client.require()
    system = (
        "You judge whether a candidate answer is correct for a question "
        "given the reference answer. Minor formatting and phrasing "
        "differences are fine; contradictions or missing key content are "
        "not. Reply with JSON only: "
        '{"correct": true|false, "reason": "<one sentence>"}'
    )
    user = (f"Question:\n{question}\n\nReference answer:\n{gold}\n\n"
            f"Candidate answer:\n{answer}")
    text = client.complete_text(system, user, model=judge_model_for(client))
    parsed = extract_json(text)
    return {
        "correct": bool(parsed.get("correct", False)),
        "reason": str(parsed.get("reason", "")),
    }
