//! All SQL DDL for atlas graph schema, applied via shared migration runner.

use atlas_db_utils::{Migration, MigrationSet};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_initial_schema",
        up_sql: include_str!("migrations/001_initial_schema.sql"),
    },
    Migration {
        version: 2,
        name: "002_flow_and_community_tables",
        up_sql: include_str!("migrations/002_flow_and_community_tables.sql"),
    },
    Migration {
        version: 3,
        name: "003_retrieval_chunks",
        up_sql: include_str!("migrations/003_retrieval_chunks.sql"),
    },
    Migration {
        version: 4,
        name: "004_fix_flow_memberships_and_community_nodes",
        up_sql: include_str!("migrations/004_fix_flow_memberships_and_community_nodes.sql"),
    },
    Migration {
        version: 5,
        name: "005_file_owners",
        up_sql: include_str!("migrations/005_file_owners.sql"),
    },
    Migration {
        version: 6,
        name: "006_graph_build_state",
        up_sql: include_str!("migrations/006_graph_build_state.sql"),
    },
    Migration {
        version: 7,
        name: "007_graph_build_budget_state",
        up_sql: include_str!("migrations/007_graph_build_budget_state.sql"),
    },
    Migration {
        version: 8,
        name: "008_history_tables",
        up_sql: include_str!("migrations/008_history_tables.sql"),
    },
    Migration {
        version: 9,
        name: "009_historical_file_graphs",
        up_sql: include_str!("migrations/009_historical_file_graphs.sql"),
    },
    Migration {
        version: 10,
        name: "010_history_lifecycle",
        up_sql: include_str!("migrations/010_history_lifecycle.sql"),
    },
    Migration {
        version: 11,
        name: "011_history_indexed_ref",
        up_sql: include_str!("migrations/011_history_indexed_ref.sql"),
    },
    Migration {
        version: 12,
        name: "012_snapshot_membership_blobs",
        up_sql: include_str!("migrations/012_snapshot_membership_blobs.sql"),
    },
    Migration {
        version: 13,
        name: "013_postprocess_state",
        up_sql: include_str!("migrations/013_postprocess_state.sql"),
    },
    Migration {
        version: 14,
        name: "014_multi_repo_identity",
        up_sql: include_str!("migrations/014_multi_repo_identity.sql"),
    },
    Migration {
        version: 15,
        name: "015_graph_build_recovery_state",
        up_sql: include_str!("migrations/015_graph_build_recovery_state.sql"),
    },
    Migration {
        version: 16,
        name: "016_files_repo_scoped_identity",
        up_sql: include_str!("migrations/016_files_repo_scoped_identity.sql"),
    },
    Migration {
        version: 17,
        name: "017_graph_build_indexed_ref",
        up_sql: include_str!("migrations/017_graph_build_indexed_ref.sql"),
    },
    Migration {
        version: 18,
        name: "018_repo_scoped_node_identity",
        up_sql: include_str!("migrations/018_repo_scoped_node_identity.sql"),
    },
    Migration {
        version: 19,
        name: "019_drop_legacy_source_repo_defaults",
        up_sql: include_str!("migrations/019_drop_legacy_source_repo_defaults.sql"),
    },
    Migration {
        version: 20,
        name: "020_retrieval_chunks_repo_scope",
        up_sql: include_str!("migrations/020_retrieval_chunks_repo_scope.sql"),
    },
    Migration {
        version: 21,
        name: "021_graph_index_hot_paths",
        up_sql: include_str!("migrations/021_graph_index_hot_paths.sql"),
    },
    Migration {
        version: 22,
        name: "community member signature",
        up_sql: include_str!("migrations/022_community_member_signature.sql"),
    },
    Migration {
        version: 23,
        name: "file parser key",
        up_sql: include_str!("migrations/023_file_parser_key.sql"),
    },
    Migration {
        version: 24,
        name: "community partition cache",
        up_sql: include_str!("migrations/024_community_partition_cache.sql"),
    },
    Migration {
        version: 25,
        name: "node rationale fts",
        up_sql: include_str!("migrations/025_node_rationale_fts.sql"),
    },
    Migration {
        version: 26,
        name: "built at commit",
        up_sql: include_str!("migrations/026_built_at_commit.sql"),
    },
    Migration {
        version: 27,
        name: "prune redundant indexes",
        up_sql: include_str!("migrations/027_prune_redundant_indexes.sql"),
    },
];

pub const LATEST_VERSION: i32 = 27;

pub const MIGRATION_SET: MigrationSet = MigrationSet {
    db_kind: "worldtree",
    migrations: MIGRATIONS,
};
