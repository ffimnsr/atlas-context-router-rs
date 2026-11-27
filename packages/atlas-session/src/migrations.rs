//! SQL migrations for session store database.

use atlas_db_utils::{Migration, MigrationSet};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_initial_schema",
        up_sql: include_str!("migrations/001_initial_schema.sql"),
    },
    Migration {
        version: 2,
        name: "002_global_memory",
        up_sql: include_str!("migrations/002_global_memory.sql"),
    },
    Migration {
        version: 3,
        name: "003_decision_memory",
        up_sql: include_str!("migrations/003_decision_memory.sql"),
    },
    Migration {
        version: 4,
        name: "004_decision_memory_lookup_index",
        up_sql: include_str!("migrations/004_decision_memory_lookup_index.sql"),
    },
    Migration {
        version: 5,
        name: "005_decision_memory_fts",
        up_sql: include_str!("migrations/005_decision_memory_fts.sql"),
    },
    Migration {
        version: 6,
        name: "006_durable_tasks",
        up_sql: include_str!("migrations/006_durable_tasks.sql"),
    },
    Migration {
        version: 7,
        name: "007_memories",
        up_sql: include_str!("migrations/007_memories.sql"),
    },
    Migration {
        version: 8,
        name: "008_durable_task_input_requests",
        up_sql: include_str!("migrations/008_durable_task_input_requests.sql"),
    },
    Migration {
        version: 9,
        name: "009_memory_decay_consolidation",
        up_sql: include_str!("migrations/009_memory_decay_consolidation.sql"),
    },
    Migration {
        version: 10,
        name: "010_feedback_records",
        up_sql: include_str!("migrations/010_feedback_records.sql"),
    },
    Migration {
        version: 11,
        name: "011_memoir_graph",
        up_sql: include_str!("migrations/011_memoir_graph.sql"),
    },
    Migration {
        version: 12,
        name: "012_overview_memory",
        up_sql: include_str!("migrations/012_overview_memory.sql"),
    },
    Migration {
        version: 13,
        name: "013_memory_ops_and_fts",
        up_sql: include_str!("migrations/013_memory_ops_and_fts.sql"),
    },
    Migration {
        version: 14,
        name: "014_experience_edges",
        up_sql: include_str!("migrations/014_experience_edges.sql"),
    },
    Migration {
        version: 15,
        name: "015_memory_embeddings",
        up_sql: include_str!("migrations/015_memory_embeddings.sql"),
    },
    Migration {
        version: 16,
        name: "016_session_index_hot_paths",
        up_sql: include_str!("migrations/016_session_index_hot_paths.sql"),
    },
    Migration {
        version: 17,
        name: "017_memory_markdown_index",
        up_sql: include_str!("migrations/017_memory_markdown_index.sql"),
    },
    Migration {
        version: 18,
        name: "018_memories_view_tags",
        up_sql: include_str!("migrations/018_memories_view_tags.sql"),
    },
    Migration {
        version: 19,
        name: "019_memory_index_file_identity",
        up_sql: include_str!("migrations/019_memory_index_file_identity.sql"),
    },
    Migration {
        version: 20,
        name: "020_feedback_fts_external_content",
        up_sql: include_str!("migrations/020_feedback_fts_external_content.sql"),
    },
    Migration {
        version: 21,
        name: "decision symbol links",
        up_sql: include_str!("migrations/021_decision_symbol_links.sql"),
    },
];

pub const LATEST_VERSION: i32 = 21;

pub const MIGRATION_SET: MigrationSet = MigrationSet {
    db_kind: "session",
    migrations: MIGRATIONS,
};
