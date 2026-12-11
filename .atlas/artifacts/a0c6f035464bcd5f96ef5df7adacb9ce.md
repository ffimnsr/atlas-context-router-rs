---
id: a0c6f035464bcd5f96ef5df7adacb9ce
label: hook:mcp:stop
source_type: hook_event
session_id: 37c572fbdf19010b928e654c054fed12c4fec03cb7ceb1c1be3703963fc02bfb
agent_id: null
content_type: application/json
identity_kind: artifact_label
identity_value: repo_fp_a4fb107a063ac068:hook:mcp:stop
repo_fingerprints:
  - repo_fp_a4fb107a063ac068
created_at: 2026-11-22T11:51:30.370755393Z
---
{"summary":"Implemented redaction tweak: looks_like_token base64 branch requires >=1 digit so digit-free 40+ char paths (packages/atlas-cli/skill-data/core/SKILL.md) survive text+JSON redaction; prefixes and hex>=32 unchanged. New unit test base64_redaction_requires_a_digit; adapters 59 tests + mcp saved-context 36 green, clippy clean, fmt applied. E2E with fresh CLI binary: path preserved, digit b64 token redacted. Running MCP server still old code — needs rebuild/restart to activate. Decision artifact 604058d9a23e85e5805308b9769a379c + memory row 1686b7e543648ccce49d0569542f5162ad12f041851323dfb8b80f40e3f7f764. CHANGELOG Fixes + SHIPPED bullets added."}