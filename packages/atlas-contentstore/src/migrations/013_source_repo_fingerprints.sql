-- Migration 013: portable repo scope for artifact filters.
--
-- `repo_roots_json` stores absolute roots captured at write time, which are not
-- portable across machines or checkout locations (Linux /home/x -> macOS
-- /Users/x). Repo fingerprints hash the git remote URL when the registry knows
-- one, so scoped reads survive a move. Exact roots remain as a compatibility
-- fallback for rows written before fingerprints existed.

ALTER TABLE sources ADD COLUMN repo_fingerprints_json TEXT NOT NULL DEFAULT '[]';
