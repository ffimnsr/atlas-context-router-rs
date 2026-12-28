use super::*;

use atlas_store_markdown::MarkdownRecord;

#[test]
fn rewrite_session_markdown_drops_legacy_repo_root() {
    let (_dir, mut store) = open_store(100, 1024);
    let session = session_id();
    seed_session(&mut store, &session);
    store
        .append_event(NewSessionEvent {
            session_id: session.clone(),
            event_type: SessionEventType::SessionStart,
            priority: 0,
            payload: serde_json::json!({ "seed": true }),
            created_at: Some("2020-01-01T00:00:00Z".to_owned()),
        })
        .unwrap();

    let relative = std::path::Path::new("sessions")
        .join(session.as_str())
        .join("events.md");
    let record = store.markdown.read_record(&relative).unwrap();
    let mut frontmatter = record.frontmatter;
    frontmatter.set(
        "repo_root",
        atlas_store_markdown::Value::str("/legacy/root"),
    );
    store
        .markdown
        .write_record(&relative, &MarkdownRecord::new(frontmatter, record.body))
        .unwrap();
    assert!(
        std::fs::read_to_string(store.markdown.absolute(&relative))
            .unwrap()
            .contains("repo_root: \"/legacy/root\"")
    );

    let rewritten = store.rewrite_session_markdown().unwrap();
    assert_eq!(rewritten, 1);
    let record = store.markdown.read_record(&relative).unwrap();
    assert!(
        record.frontmatter.get_str("repo_root").is_none(),
        "legacy roots must be dropped from session ledgers"
    );
}

#[test]
fn replaces_identifier_tokens_in_text_columns_only() {
    let (_dir, mut store) = open_store(100, 1024);
    store
        .conn
        .execute_batch(
            "CREATE TABLE replace_probe (
                 id TEXT PRIMARY KEY,
                 body TEXT NOT NULL,
                 count INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO replace_probe VALUES ('probe', 'old-id and old-id', 7);",
        )
        .unwrap();

    let changed = store
        .replace_text_references(&[("old-id".to_owned(), "new-id".to_owned())])
        .unwrap();
    assert_eq!(changed, 1);

    let (body, count): (String, i64) = store
        .conn
        .query_row(
            "SELECT body, count FROM replace_probe WHERE id = 'probe'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(body, "new-id and new-id");
    assert_eq!(count, 7, "non-text columns must not be touched");

    let unchanged = store
        .replace_text_references(&[("missing".to_owned(), "other".to_owned())])
        .unwrap();
    assert_eq!(unchanged, 0);
}
