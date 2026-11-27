//! Output schema for `ask_graph`.

use crate::descriptors::normalized_tool_output_schema;
use serde_json::Value;

pub(crate) fn ask_graph_output_schema() -> Value {
    normalized_tool_output_schema(
        serde_json::json!({
            "tool": { "type": "string" },
            "question": { "type": "string" },
            "mode": { "type": "string" },
            "depth": { "type": "integer" },
            "seeds": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "qualified_name": { "type": "string" },
                        "name": { "type": "string" },
                        "file": { "type": "string" },
                        "score": { "type": "number" },
                        "matched_terms": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["qualified_name", "name", "file", "score", "matched_terms"]
                }
            },
            "nodes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "qualified_name": { "type": "string" },
                        "name": { "type": "string" },
                        "kind": { "type": "string" },
                        "language": { "type": "string" },
                        "file": { "type": "string" },
                        "line_start": { "type": "integer" },
                        "line_end": { "type": "integer" },
                        "is_test": { "type": "boolean" }
                    },
                    "required": [
                        "qualified_name",
                        "name",
                        "kind",
                        "language",
                        "file",
                        "line_start",
                        "line_end",
                        "is_test"
                    ]
                }
            },
            "edges": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "from": { "type": "string" },
                        "to": { "type": "string" },
                        "kind": { "type": "string" },
                        "file": { "type": "string" },
                        "line": { "type": ["integer", "null"] },
                        "confidence": { "type": "number" },
                        "confidence_tier": { "type": ["string", "null"] },
                        "provenance": { "type": "string" },
                        "evidence": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "file_path": { "type": "string" },
                                    "line": { "type": ["integer", "null"] },
                                    "confidence": { "type": "number" },
                                    "confidence_tier": { "type": ["string", "null"] },
                                    "primary": { "type": "boolean" }
                                },
                                "required": ["file_path", "confidence", "primary"]
                            }
                        }
                    },
                    "required": [
                        "from",
                        "to",
                        "kind",
                        "file",
                        "line",
                        "confidence",
                        "confidence_tier",
                        "provenance",
                        "evidence"
                    ]
                }
            },
            "rendered": { "type": "string" },
            "truncated": { "type": "boolean" },
            "no_match": { "type": "boolean" },
            "ambiguity": {
                "type": ["object", "null"],
                "additionalProperties": false,
                "properties": {
                    "question": { "type": "string" },
                    "candidates": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "qualified_name": { "type": "string" },
                                "name": { "type": "string" },
                                "file": { "type": "string" }
                            },
                            "required": ["qualified_name", "name", "file"]
                        }
                    }
                },
                "required": ["question", "candidates"]
            },
            "summary": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "seed_count": { "type": "integer" },
                    "node_count": { "type": "integer" },
                    "edge_count": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "no_match": { "type": "boolean" },
                    "ambiguous": { "type": "boolean" }
                },
                "required": [
                    "seed_count",
                    "node_count",
                    "edge_count",
                    "truncated",
                    "no_match",
                    "ambiguous"
                ]
            },
            "warnings": { "type": "array", "items": { "type": "string" } }
        }),
        &[
            "tool",
            "question",
            "mode",
            "depth",
            "seeds",
            "nodes",
            "edges",
            "rendered",
            "truncated",
            "no_match",
            "ambiguity",
            "summary",
            "warnings",
        ],
        None,
    )
}
