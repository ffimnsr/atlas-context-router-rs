//! Topology-hash partition cache for community detection.
//!
//! The cache stores only the raw Louvain membership vector keyed by a hash of
//! the sorted node set, the weighted adjacency, and the partitioning options.
//! Identity remapping and name assignment stay outside the cache so persisted
//! names keep following the current store state.

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};

use super::Store;

/// Maximum cached partitions kept on disk. Old rows are pruned by insert order.
const MAX_CACHED_PARTITIONS: usize = 16;

impl Store {
    /// Load a cached membership vector, or `None` when the topology is cold.
    pub fn load_community_partition(&self, topology_hash: &str) -> Result<Option<Vec<usize>>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT membership_json FROM community_partitions WHERE topology_hash = ?1",
                params![topology_hash],
                |row| row.get(0),
            )
            .optional()
            .context("cannot read community partition cache")?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let membership: Vec<usize> =
            serde_json::from_str(&raw).context("cached community partition is malformed")?;
        Ok(Some(membership))
    }

    /// Store one membership vector and prune the cache to its bounded size.
    pub fn store_community_partition(
        &self,
        topology_hash: &str,
        membership: &[usize],
    ) -> Result<()> {
        let encoded = serde_json::to_string(membership)
            .context("cannot encode community partition cache entry")?;
        self.conn
            .execute(
                "INSERT INTO community_partitions (topology_hash, membership_json, created_at)
                 VALUES (?1, ?2, datetime('now'))
                 ON CONFLICT(topology_hash) DO UPDATE SET
                     membership_json = excluded.membership_json,
                     created_at = excluded.created_at",
                params![topology_hash, encoded],
            )
            .context("cannot write community partition cache")?;
        self.conn
            .execute(
                "DELETE FROM community_partitions
                 WHERE topology_hash NOT IN (
                     SELECT topology_hash FROM community_partitions
                     ORDER BY created_at DESC, rowid DESC
                     LIMIT ?1
                 )",
                params![MAX_CACHED_PARTITIONS as i64],
            )
            .context("cannot prune community partition cache")?;
        Ok(())
    }

    /// Number of cached partitions. Used by determinism tests and diagnostics.
    pub fn community_partition_cache_len(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM community_partitions", [], |row| {
                row.get(0)
            })
            .context("cannot count community partition cache")?;
        Ok(count.max(0) as usize)
    }
}
