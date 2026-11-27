//! Go rationale capture.
//!
//! Go declarations use `//`/`/*` comments; the shared scanner captures
//! `// NOTE:`, `// WHY:`, `// HACK:`, `// RATIONALE:`, and leading doc comments.

use atlas_core::model::ParsedFile;

/// Attach Go rationale markers and doc comments to owning nodes.
pub(crate) fn attach(file: &mut ParsedFile, source: &[u8]) {
    super::super::rationale::attach_rationale(file, source);
}
