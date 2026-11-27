-- Rationale capture lives in `nodes.extra_json.rationale`; this flat mirror
-- lets the external-content FTS index match rationale-only terms without
-- changing the Node struct.
ALTER TABLE nodes ADD COLUMN rationale TEXT;

DROP TABLE nodes_fts;

CREATE VIRTUAL TABLE nodes_fts USING fts5(
    qualified_name,
    name,
    kind,
    file_path,
    language,
    params,
    return_type,
    modifiers,
    rationale,
    content='nodes',
    content_rowid='id'
);

INSERT INTO nodes_fts(nodes_fts) VALUES('rebuild');
