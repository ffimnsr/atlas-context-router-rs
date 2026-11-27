CREATE TABLE IF NOT EXISTS community_partitions (
    topology_hash TEXT PRIMARY KEY,
    membership_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
