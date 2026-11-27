//! Rust rationale capture.
//!
//! Rust declarations use `///`/`//!` doc comments plus `// NOTE:`, `// WHY:`,
//! `// HACK:`, and `/* RATIONALE:` marker forms. The shared scanner owns the
//! exact line grammar; this module is the language dispatch point.

use atlas_core::model::ParsedFile;

/// Attach Rust rationale markers and doc comments to owning nodes.
pub(crate) fn attach(file: &mut ParsedFile, source: &[u8]) {
    super::super::rationale::attach_rationale(file, source);
}
