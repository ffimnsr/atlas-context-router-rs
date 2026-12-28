-- Migration 027: drop redundant secondary indexes shadowed by composite
-- indexes (Phase I5 index audit).
--
-- Verified with `EXPLAIN QUERY PLAN` (with `ANALYZE` statistics):
--   * `idx_edges_file_path` is shadowed by `idx_edges_source_repo_file_path`
--   * `idx_edges_source_repo_source` is shadowed by `idx_edges_order` (source_qualified leading)
--   * `idx_edges_source_repo_target` is shadowed by `idx_edges_target_kind` (target_qualified leading)
--   * `idx_nodes_file_parent` is shadowed by `idx_nodes_file_path_order` / `idx_nodes_repo_file_path_order`
--   * `idx_chunks_node_qn` is shadowed by `sqlite_autoindex_retrieval_chunks_1` (source_repo_id, node_qn, chunk_idx)

DROP INDEX IF EXISTS idx_edges_file_path;
DROP INDEX IF EXISTS idx_edges_source_repo_source;
DROP INDEX IF EXISTS idx_edges_source_repo_target;
DROP INDEX IF EXISTS idx_nodes_file_parent;
DROP INDEX IF EXISTS idx_chunks_node_qn;
