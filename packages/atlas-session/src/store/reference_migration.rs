//! Identifier reference rewriting for artifact identity migrations.
//!
//! Artifact source ids are embedded across durable and derived state: resume
//! snapshots, session event payloads, decision `source_ids_json`, experience
//! URIs, overview packets, and markdown truth files. When an artifact is
//! rekeyed, every persisted reference must follow it. This module rewrites
//! exact identifier tokens in the derived session tables; the caller handles
//! markdown and the content store.

use std::collections::BTreeSet;

use rusqlite::params;

use atlas_core::{AtlasError, Result};

use super::SessionStore;

impl SessionStore {
    /// Replace exact identifier tokens across every `TEXT` column in the
    /// derived session tables.
    ///
    /// FTS tables and their shadow tables are skipped: base-table updates fire
    /// the existing triggers, so the indexes stay consistent. `BLOB` and
    /// numeric columns are never touched. Returns the number of rows updated.
    pub fn replace_text_references(&mut self, replacements: &[(String, String)]) -> Result<usize> {
        if replacements.is_empty() {
            return Ok(0);
        }
        let tables = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT name FROM sqlite_master
                     WHERE type = 'table'
                       AND name NOT LIKE 'sqlite_%'
                       AND instr(name, '_fts') = 0
                     ORDER BY name",
                )
                .map_err(|error| AtlasError::Db(error.to_string()))?;
            stmt.query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| AtlasError::Db(error.to_string()))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| AtlasError::Db(error.to_string()))?
        };

        let tx = self
            .conn
            .transaction()
            .map_err(|error| AtlasError::Db(error.to_string()))?;
        let mut changed = 0usize;
        for table in tables {
            let columns = {
                let mut stmt = tx
                    .prepare(&format!("PRAGMA table_info(\"{table}\")"))
                    .map_err(|error| AtlasError::Db(error.to_string()))?;
                stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })
                .map_err(|error| AtlasError::Db(error.to_string()))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| AtlasError::Db(error.to_string()))?
                .into_iter()
                .filter(|(_, column_type)| column_type.to_ascii_uppercase().contains("TEXT"))
                .map(|(name, _)| name)
                .collect::<BTreeSet<_>>()
            };
            for column in columns {
                for (old, new) in replacements {
                    changed += tx
                        .execute(
                            &format!(
                                "UPDATE \"{table}\" SET \"{column}\" = replace(\"{column}\", ?1, ?2)
                                 WHERE instr(\"{column}\", ?1) > 0"
                            ),
                            params![old, new],
                        )
                        .map_err(|error| AtlasError::Db(error.to_string()))?;
                }
            }
        }
        tx.commit()
            .map_err(|error| AtlasError::Db(error.to_string()))?;
        Ok(changed)
    }
}
