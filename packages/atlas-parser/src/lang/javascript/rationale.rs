//! JavaScript and TypeScript rationale capture.
//!
//! The shared scanner captures `//`, `/*`, and `/**` comment forms and
//! docstring-style leading block comments for JavaScript-family files.

use atlas_core::model::ParsedFile;

/// Attach JavaScript/TypeScript rationale markers to owning nodes.
pub(crate) fn attach(file: &mut ParsedFile, source: &[u8]) {
    super::super::rationale::attach_rationale(file, source);
}
