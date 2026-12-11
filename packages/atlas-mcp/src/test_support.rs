//! Shared helpers for crate tests.

use camino::Utf8Path;
use tempfile::TempDir;

/// Canonical repo root for a temp fixture.
///
/// Session and content stores persist repo scope as an absolute root. Real
/// callers pass a canonical path, so tests must do the same even when `TMPDIR`
/// itself is reached through a symlink (for example `/var` on macOS).
pub(crate) fn canonical_repo_root(dir: &TempDir) -> String {
    atlas_repo::canonical_filesystem_path(Utf8Path::from_path(dir.path()).expect("utf8 temp path"))
        .expect("canonical temp path")
        .into_string()
}
