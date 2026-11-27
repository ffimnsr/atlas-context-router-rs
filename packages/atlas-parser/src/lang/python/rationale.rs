//! Python rationale capture.
//!
//! Python has no line doc comments; the shared scanner falls back to the
//! function or class docstring and still captures `# NOTE:`, `# WHY:`,
//! `# HACK:`, and `# RATIONALE:` markers.

use atlas_core::model::ParsedFile;

/// Attach Python rationale markers and docstrings to owning nodes.
pub(crate) fn attach(file: &mut ParsedFile, source: &[u8]) {
    super::super::rationale::attach_rationale(file, source);
}
