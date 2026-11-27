"""Generic OpenAI tool-calling agent loop for the crosstool agent mode.

Fixed budget, fixed tool set, fixed turn cap — mirrors graphify's crosstool
harness ("a fixed coding agent, at most 14 turns, a grep/read/list floor
plus one code-intelligence tool"). The tool dispatcher is injected so the
same loop runs over any backend (here: an Atlas MCP session).
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any, Callable

from .judge import LlmClient

MAX_TURNS_DEFAULT = 14
TOOL_PARALLEL_CAP = 4


@dataclass
class AgentTrace:
    steps: list[dict[str, Any]] = field(default_factory=list)
    prompt_tokens: int = 0
    completion_tokens: int = 0
    tool_calls: int = 0

    def record(self, tool: str, arguments: dict[str, Any],
               outcome: str, ok: bool) -> None:
        self.steps.append({"tool": tool, "arguments": arguments,
                           "ok": ok, "outcome_head": outcome[:400]})

    def as_dict(self) -> dict[str, Any]:
        return {
            "steps": self.steps,
            "tool_calls": self.tool_calls,
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
        }


ToolDispatch = Callable[[str, dict[str, Any]], str]


def openai_tool_schema(name: str, description: str,
                       properties: dict[str, Any],
                       required: list[str]) -> dict[str, Any]:
    return {
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {
                "type": "object",
                "properties": properties,
                "required": required,
            },
        },
    }


def run_agent(client: LlmClient, system: str, question: str,
              tools: list[dict[str, Any]], dispatch: ToolDispatch,
              max_turns: int = MAX_TURNS_DEFAULT) -> tuple[str, AgentTrace]:
    """Run the loop; returns (final_answer_text, trace)."""
    messages: list[dict[str, Any]] = [
        {"role": "system", "content": system},
        {"role": "user", "content": question},
    ]
    trace = AgentTrace()
    for _turn in range(max_turns):
        data = client.chat(messages, tools=tools)
        usage = data.get("usage") or {}
        trace.prompt_tokens += int(usage.get("prompt_tokens", 0) or 0)
        trace.completion_tokens += int(usage.get("completion_tokens", 0) or 0)
        message = data.get("choices", [{}])[0].get("message", {})
        calls = message.get("tool_calls") or []
        if not calls:
            return message.get("content", "") or "", trace
        messages.append(message)
        for call in calls[:TOOL_PARALLEL_CAP]:
            fn = (call.get("function") or {})
            name = fn.get("name", "")
            try:
                arguments = json.loads(fn.get("arguments") or "{}")
            except json.JSONDecodeError:
                arguments = {}
            try:
                outcome = dispatch(name, arguments)
                ok = True
            except Exception as exc:  # noqa: BLE001 - tool errors feed the loop
                outcome = f"tool error: {exc}"
                ok = False
            trace.tool_calls += 1
            trace.record(name, arguments, outcome, ok)
            messages.append({
                "role": "tool",
                "tool_call_id": call.get("id", ""),
                "content": outcome[:8000],
            })
    return ("(no final answer within turn budget)", trace)
