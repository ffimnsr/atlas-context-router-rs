-- Migration 021: decision → symbol links extracted from decision bodies.
--
-- Qualified names are stored as text; they are soft references that survive
-- graph rebuilds. Hydration against the code graph happens at read time.

CREATE TABLE IF NOT EXISTS decision_symbol_links (
    decision_id TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    PRIMARY KEY (decision_id, qualified_name)
);

CREATE INDEX IF NOT EXISTS idx_decision_symbol_links_symbol
    ON decision_symbol_links (qualified_name, decision_id);
