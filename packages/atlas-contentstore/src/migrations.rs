//! SQL migrations for content store database.

use atlas_db_utils::{Migration, MigrationSet};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_initial_schema",
        up_sql: include_str!("migrations/001_initial_schema.sql"),
    },
    Migration {
        version: 2,
        name: "002_trigram_and_vocabulary",
        up_sql: include_str!("migrations/002_trigram_and_vocabulary.sql"),
    },
    Migration {
        version: 3,
        name: "003_retrieval_index_state",
        up_sql: include_str!("migrations/003_retrieval_index_state.sql"),
    },
    Migration {
        version: 4,
        name: "004_chunk_id",
        up_sql: include_str!("migrations/004_chunk_id.sql"),
    },
    Migration {
        version: 5,
        name: "005_source_identity",
        up_sql: include_str!("migrations/005_source_identity.sql"),
    },
    Migration {
        version: 6,
        name: "006_agent_partitions",
        up_sql: include_str!("migrations/006_agent_partitions.sql"),
    },
    Migration {
        version: 7,
        name: "007_embedding_provider_registry",
        up_sql: include_str!("migrations/007_embedding_provider_registry.sql"),
    },
    Migration {
        version: 8,
        name: "008_artifact_repo_scope",
        up_sql: include_str!("migrations/008_artifact_repo_scope.sql"),
    },
    Migration {
        version: 9,
        name: "009_saved_context_repo_ids",
        up_sql: include_str!("migrations/009_saved_context_repo_ids.sql"),
    },
    Migration {
        version: 10,
        name: "010_directory_hierarchy",
        up_sql: include_str!("migrations/010_directory_hierarchy.sql"),
    },
    Migration {
        version: 11,
        name: "011_content_index_hot_paths",
        up_sql: include_str!("migrations/011_content_index_hot_paths.sql"),
    },
    Migration {
        version: 12,
        name: "012_source_raw_content",
        up_sql: include_str!("migrations/012_source_raw_content.sql"),
    },
    Migration {
        version: 13,
        name: "013_source_repo_fingerprints",
        up_sql: include_str!("migrations/013_source_repo_fingerprints.sql"),
    },
];

pub const LATEST_VERSION: i32 = 13;

pub const MIGRATION_SET: MigrationSet = MigrationSet {
    db_kind: "context",
    migrations: MIGRATIONS,
};
