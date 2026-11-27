"""Unit tests for the OpenAI-compatible LLM client headers and errors."""

from __future__ import annotations

import io
import json
import sys
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

BENCHMARKS_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCHMARKS_ROOT))

from lib import judge  # noqa: E402


class FakeResponse:
    def __init__(self, payload: dict) -> None:
        self._body = json.dumps(payload).encode("utf-8")

    def __enter__(self) -> "FakeResponse":
        return self

    def __exit__(self, *_exc: object) -> None:
        return None

    def read(self) -> bytes:
        return self._body


class ChatHeaderTest(unittest.TestCase):
    def test_request_carries_user_agent_and_stable_session(self) -> None:
        client = judge.LlmClient(base_url="https://example.test/v1",
                                 model="glm-5.3", api_key="secret")
        requests = []

        def fake_urlopen(request, timeout):  # noqa: ANN001, ARG001
            requests.append(request)
            return FakeResponse({"choices": [{"message": {"content": "ok"}}]})

        with mock.patch.object(judge.urllib.request, "urlopen",
                               side_effect=fake_urlopen):
            client.chat([{"role": "user", "content": "hi"}])
            client.chat([{"role": "user", "content": "again"}])

        headers = [{key.lower(): value
                    for key, value in request.header_items()}
                   for request in requests]
        self.assertEqual(headers[0]["user-agent"], "atlas-benchmark/0.1")
        self.assertTrue(headers[0]["x-opencode-session"].startswith(
            "atlas-bench-"))
        self.assertEqual(headers[1]["x-opencode-session"],
                         headers[0]["x-opencode-session"])


class ChatErrorTest(unittest.TestCase):
    def test_http_error_body_is_reported(self) -> None:
        client = judge.LlmClient(base_url="https://example.test/v1",
                                 model="glm-5.3", api_key="secret",
                                 max_retries=2)

        def fake_urlopen(request, timeout):  # noqa: ANN001, ARG001
            raise urllib.error.HTTPError(
                request.full_url, 403, "Forbidden", {},
                io.BytesIO(b'{"error":{"type":"EntitlementError"}}'))

        with mock.patch.object(judge.urllib.request, "urlopen",
                               side_effect=fake_urlopen), \
                mock.patch.object(judge.time, "sleep"):
            with self.assertRaises(judge.LlmUnavailable) as caught:
                client.chat([{"role": "user", "content": "hi"}])
        self.assertIn("HTTP 403", str(caught.exception))
        self.assertIn("EntitlementError", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
