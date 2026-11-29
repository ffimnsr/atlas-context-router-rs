use std::sync::Arc;

/// Progress events emitted during `build_graph`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildProgressEvent {
    /// Repository scan started.
    ScanStarted,
    /// Repository scan completed.
    ScanCompleted { total_files: usize },
    /// File parsing and writing phase started.
    ParseStarted { total_files: usize },
    /// One batch of files was parsed and persisted.
    BatchCompleted {
        parsed_batch: usize,
        total_parsed: usize,
        total_files: usize,
    },
    /// A post-processing stage started.
    PostProcessStarted { phase: &'static str },
    /// Build finished.
    Finished,
}

/// Thread-safe callback for observing build progress.
pub type BuildProgressCallback = Arc<dyn Fn(BuildProgressEvent) + Send + Sync>;
