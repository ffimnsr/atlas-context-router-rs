-- Migration 023: per-language parser cache keys.
--
-- `parser_key` records the (language, extractor revision, grammar ABI) key
-- used to extract a file. Build reuse requires both the file hash and this key
-- to match, so a single-language revision bump re-extracts only that language.

ALTER TABLE files ADD COLUMN parser_key TEXT;
