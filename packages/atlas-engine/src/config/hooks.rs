//! Hook behavior configuration.
//!
//! The search guard is advisory by default and fails open on every error path.
//! `strict` is explicit opt-in and only denies the first Read/Grep of indexed,
//! fresh code once per session.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Search-guard behavior for `pre-tool-use` hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchGuardMode {
    /// No guard output.
    Off,
    /// Advisory nudge naming a better Atlas command (default).
    #[default]
    Nudge,
    /// Deny the first Read/Grep of fresh indexed code once per session.
    Strict,
}

impl SearchGuardMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Nudge => "nudge",
            Self::Strict => "strict",
        }
    }
}

/// `[hooks]` configuration block.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksConfig {
    /// Search-guard mode: `off`, `nudge` (default), or `strict`.
    pub search_guard: SearchGuardMode,
    /// Regenerate `.atlas/docs/` report, wiki, and diagrams after commit/merge.
    pub refresh_docs: bool,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            search_guard: SearchGuardMode::Nudge,
            refresh_docs: false,
        }
    }
}

impl HooksConfig {
    pub fn validate(&self) -> Result<()> {
        Ok(())
    }
}
