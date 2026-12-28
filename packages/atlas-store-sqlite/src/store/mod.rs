use rusqlite::Connection;

mod ask;
mod backup;
mod build_state;
mod bulk_write;
mod call_lookup;
mod community_cache;
mod context;
mod directory_trie;
mod evidence;
mod file_scan;
mod graph;
mod helpers;
mod history;
mod lifecycle;
mod maintenance;
mod mutation;
mod mutation_replace;
mod postprocess;
mod provenance_cache;
mod recovery;
mod retrieval;
mod search;
mod taxonomy;
mod trace;

pub use self::ask::{ask_candidates, edges_touching};
pub use self::backup::{
    BackupInfo, backup_sqlite_database, backup_timestamp, list_backups, newest_backup,
    prune_backups, worldtree_backup_path,
};
pub use self::build_state::{BuildFinishStats, GraphBuildState, GraphBuildStatus};
pub use self::bulk_write::{
    BatchWriteSummary, FileWriteEntry, PreparedFileWrite, prepare_file_write,
};
pub use self::call_lookup::{CallLookupNode, EdgeMutationBatch, EdgeUpdate, RawCallEdge};
pub use self::context::{ConfidenceTierEdge, SemanticReferenceEdge};
pub use self::directory_trie::{DirectoryTrie, TrieNode};
pub use self::evidence::{FoldSummary, MAX_ALSO_SEEN};
pub use self::graph::{MAX_NODE_LIST_LIMIT, NodeListFilter, NodeListPage};
pub use self::history::{
    HistoricalEdge, HistoricalNode, HistoryStatusSummary, StoredCommit, StoredEdgeHistory,
    StoredNodeHistory, StoredSnapshot, StoredSnapshotFile, StoredSnapshotMembershipBlob,
    database_has_snapshots, prune_history_from_graph_database,
};
pub use self::recovery::{
    GraphRecoveryMode, GraphStoreRecovery, GraphStoreRecoveryError, PreparedGraphStore,
};
pub use self::retrieval::{DEFAULT_TRIEHI_MIN_CHUNKS, VectorScope};
pub use self::trace::{
    PathConfidence, TraceDirection, TraceNode, TraceOptions, TracePath, TracePathResult,
    TraceResult,
};

pub type DanglingEdge = (i64, String, String, String, &'static str);

/// SQLite-backed graph store.
///
/// Owns exactly one thread-confined SQLite connection for `worldtree.db`.
/// All graph mutation goes through this struct. Concurrent reads, if added
/// later, must use separate connections rather than shared ownership of this
/// one. No read pool exists today.
///
/// The `_thread_bound` field holds `PhantomData<*const ()>` to explicitly
/// opt out of `Send` and `Sync` auto-traits. This enforces thread confinement
/// at the compiler level even though `rusqlite::Connection` gained `Send` in
/// 0.32 (single-threaded serialized mode). Atlas stores must stay on the
/// thread that opened them; Rayon closures receive only parse inputs.
pub struct Store {
    conn: Connection,
    /// Lazily built TrieHI index over retrieval-chunk ids (VR2 stage 2).
    ///
    /// Thread-confined with the connection; dropped on any chunk mutation and
    /// rebuilt on the next scoped vector query when the configured threshold
    /// is met.
    trie_cache: std::cell::RefCell<Option<DirectoryTrie>>,
    /// Lazily populated `source_repo_id -> RepoProvenance` cache used to
    /// hydrate `Node.repo_provenance` / `Edge.repo_provenance` on read without
    /// duplicating provenance JSON inside every row's `extra_json`.
    repo_provenance_cache:
        std::cell::RefCell<Option<std::collections::HashMap<String, atlas_core::RepoProvenance>>>,
    /// Marker that opts this struct out of `Send` and `Sync``.
    /// Atlas stores are thread-confined; see struct-level doc.
    _thread_bound: std::marker::PhantomData<*const ()>,
}

#[cfg(test)]
mod tests;
