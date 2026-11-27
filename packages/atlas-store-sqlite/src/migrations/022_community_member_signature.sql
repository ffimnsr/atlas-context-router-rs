-- Migration 022: persist community membership signatures.
--
-- The signature is `sha256(sorted member qualified names)` truncated to 16
-- hex characters. It lets re-detection keep stable community names only when
-- the membership is unchanged (or overlap is a strict majority of both sets).

ALTER TABLE communities ADD COLUMN member_signature TEXT;
