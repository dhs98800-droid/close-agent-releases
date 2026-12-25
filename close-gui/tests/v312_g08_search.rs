//! v3.1.2 G08: full-text conversation search (DB, HTTP API, UI contract).
//!
//! Every test exercises public crate APIs or the shipped router, so the same
//! file compiles on the unfixed baseline and fails on behaviour (not symbols).

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::db::{Db, SearchOpts, SearchScope};
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_g08_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_g08_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
    close_core::config::Config::invalidate_cache();
}

fn config_lock() -> std::sync::MutexGuard<'static, ()> {
    CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

struct TestApp {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    _dir: tempfile::TempDir,
    db_path: PathBuf,
}

fn make_app() -> TestApp {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("g08.db");
    let db = Db::open_at(&db_path).unwrap();
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(1000);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "g08-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    TestApp {
        state,
        app,
        token,
        _dir: dir,
        db_path,
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn get(t: &TestApp, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {}", t.token))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    let resp = t.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

fn drop_table(path: &PathBuf, table: &str) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};")).unwrap();
}

fn slice_utf16(text: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut u = 0usize;
    for ch in text.chars() {
        let next = u + ch.len_utf16();
        if u >= start && u < end {
            out.push(ch);
        }
        u = next;
        if u >= end {
            break;
        }
    }
    out
}

fn temp_db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("g08.db")).unwrap();
    (dir, db)
}

// ---------------------------------------------------------------- DB search

#[test]
fn db_search_returns_grouped_snippets_and_message_location() {
    let (_dir, db) = temp_db();
    db.create_session("s1", "Release notes", "2026-03-01T10:00:00Z").unwrap();
    db.create_session("s2", "Other chat", "2026-03-02T10:00:00Z").unwrap();
    let m1 = db
        .add_message(
            "s1",
            "user",
            "Please summarize the 3.1.0 release changes about full text search",
            None,
            "2026-03-01T10:01:00Z",
        )
        .unwrap();
    let m2 = db
        .add_message(
            "s1",
            "assistant",
            "The v3.1.0 changelog says 会话全文搜索上线 with FTS5 trigram snippets",
            None,
            "2026-03-01T10:02:00Z",
        )
        .unwrap();
    db.add_message("s2", "assistant", "unrelated answer", None, "2026-03-02T10:02:00Z")
        .unwrap();

    let resp = db
        .search_all(&SearchOpts {
            query: "全文搜索".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.scope, "all");
    assert!(resp.title_matches.is_empty());
    assert_eq!(resp.total_hits, 1, "one Chinese message hit: {resp:?}");
    assert_eq!(resp.content_groups.len(), 1);
    let g = &resp.content_groups[0];
    assert_eq!(g.session.id, "s1");
    assert_eq!(g.session.title, "Release notes");
    assert_eq!(g.hits.len(), 1);
    let h = &g.hits[0];
    assert_eq!(h.message_id, m2, "hit points at the persisted message row");
    assert_eq!(h.seq, 2);
    assert_eq!(h.role, "assistant");
    assert!(h.snippet.contains("全文搜索"), "snippet: {}", h.snippet);
    assert!(!h.highlights.is_empty(), "snippet has highlight ranges");
    let marked = slice_utf16(&h.snippet, h.highlights[0].start, h.highlights[0].end);
    assert_eq!(marked, "全文搜索", "highlight range slices to the matched term");
    assert_eq!(resp.index_status, "ok");
    assert!(resp.sessions.iter().any(|s| s.id == "s1"));

    // ASCII multi-term AND query.
    let resp = db
        .search_all(&SearchOpts {
            query: "release changes".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.total_hits, 1);
    assert_eq!(resp.content_groups[0].hits[0].message_id, m1);
}

#[test]
fn db_search_splits_title_and_content_scopes() {
    let (_dir, db) = temp_db();
    db.create_session("t1", "Project Falcon", "2026-03-01T00:00:00Z").unwrap();
    db.add_message("t1", "user", "the dolphinkey deployment", None, "2026-03-01T00:01:00Z")
        .unwrap();

    let all_title = db
        .search_all(&SearchOpts {
            query: "Falcon".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all_title.title_matches.len(), 1);
    assert_eq!(all_title.title_matches[0].id, "t1");
    assert_eq!(all_title.total_hits, 0);
    assert!(all_title.content_groups.is_empty());
    assert_eq!(all_title.sessions.len(), 1, "legacy sessions carries the title match");

    let title_scope = db
        .search_all(&SearchOpts {
            query: "Falcon".into(),
            scope: SearchScope::Title,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(title_scope.title_matches.len(), 1);

    let content_for_title_word = db
        .search_all(&SearchOpts {
            query: "Falcon".into(),
            scope: SearchScope::Content,
            ..Default::default()
        })
        .unwrap();
    assert!(content_for_title_word.title_matches.is_empty());
    assert!(content_for_title_word.content_groups.is_empty());

    let content_scope = db
        .search_all(&SearchOpts {
            query: "dolphinkey".into(),
            scope: SearchScope::Content,
            ..Default::default()
        })
        .unwrap();
    assert!(content_scope.title_matches.is_empty());
    assert_eq!(content_scope.content_groups.len(), 1);
    assert_eq!(content_scope.content_groups[0].session.id, "t1");

    let title_scope_no_content = db
        .search_all(&SearchOpts {
            query: "dolphinkey".into(),
            scope: SearchScope::Title,
            ..Default::default()
        })
        .unwrap();
    assert!(title_scope_no_content.title_matches.is_empty());
    assert!(title_scope_no_content.content_groups.is_empty());
    assert_eq!(title_scope_no_content.total_hits, 0);
}

#[test]
fn db_search_archive_time_and_pagination() {
    let (_dir, db) = temp_db();
    db.create_session("active1", "Alpha report", "2026-01-05T08:00:00Z").unwrap();
    db.add_message("active1", "user", "needle in january", None, "2026-01-05T08:01:00Z")
        .unwrap();

    db.create_session("archived1", "Archived needle", "2026-01-06T08:00:00Z").unwrap();
    db.set_session_archived("archived1", true).unwrap();
    db.add_message("archived1", "user", "needle in archive", None, "2026-01-06T08:01:00Z")
        .unwrap();

    db.create_session("old1", "Old notes", "2025-12-01T08:00:00Z").unwrap();
    db.add_message("old1", "user", "needle last year", None, "2025-12-01T08:01:00Z")
        .unwrap();

    let default = db
        .search_all(&SearchOpts {
            query: "needle".into(),
            ..Default::default()
        })
        .unwrap();
    let ids: Vec<&str> = default
        .content_groups
        .iter()
        .map(|g| g.session.id.as_str())
        .collect();
    assert!(ids.contains(&"active1") && ids.contains(&"old1"));
    assert!(!ids.contains(&"archived1"), "archived hidden by default");
    assert!(default.title_matches.iter().all(|s| s.id != "archived1"));
    assert_eq!(default.total_hits, 2);

    let with_archived = db
        .search_all(&SearchOpts {
            query: "needle".into(),
            include_archived: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(with_archived.total_hits, 3);
    assert!(with_archived.content_groups.iter().any(|g| g.session.id == "archived1"));
    assert!(with_archived.title_matches.iter().any(|s| s.id == "archived1"));

    let only_archived = db
        .search_all(&SearchOpts {
            query: "needle".into(),
            only_archived: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(only_archived.total_hits, 1);
    assert_eq!(only_archived.content_groups.len(), 1);
    assert_eq!(only_archived.content_groups[0].session.id, "archived1");
    assert_eq!(only_archived.title_matches.len(), 1);
    assert_eq!(only_archived.title_matches[0].id, "archived1");

    let january = db
        .search_all(&SearchOpts {
            query: "needle".into(),
            include_archived: true,
            since: Some("2026-01-01".into()),
            until: Some("2026-01-31".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(january.total_hits, 2, "December is outside the January range");
    assert!(january.content_groups.iter().all(|g| g.session.id != "old1"));

    // Pagination across three matching messages in one new conversation.
    db.create_session("paged", "Paged", "2026-02-01T00:00:00Z").unwrap();
    let mut expected = Vec::new();
    for i in 0..3 {
        let id = db
            .add_message(
                "paged",
                "user",
                &format!("paginationword entry {i}"),
                None,
                &format!("2026-02-01T00:0{i}:00Z"),
            )
            .unwrap();
        expected.push(id);
    }
    let page1 = db
        .search_all(&SearchOpts {
            query: "paginationword".into(),
            limit: 2,
            offset: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page1.total_hits, 3);
    assert_eq!(page1.content_groups[0].hits.len(), 2);
    assert_eq!(page1.limit, 2);
    assert_eq!(page1.offset, 0);
    assert!(page1.has_more);
    let page2 = db
        .search_all(&SearchOpts {
            query: "paginationword".into(),
            limit: 2,
            offset: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page2.total_hits, 3);
    let page2_ids: Vec<i64> = page2
        .content_groups
        .iter()
        .flat_map(|g| g.hits.iter().map(|h| h.message_id))
        .collect();
    assert_eq!(page2_ids.len(), 1);
    assert!(!page2.has_more);
    let p1_ids: Vec<i64> = page1
        .content_groups
        .iter()
        .flat_map(|g| g.hits.iter().map(|h| h.message_id))
        .collect();
    for id in &p1_ids {
        assert!(expected.contains(id));
    }
    assert!(!p1_ids.contains(&page2_ids[0]));

    // Empty query keeps the list contract and respects archived filter.
    let empty = db
        .search_all(&SearchOpts {
            query: "   ".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(empty.total_hits, 0);
    assert!(empty.content_groups.is_empty());
    assert!(!empty.sessions.is_empty());
    assert!(empty.sessions.iter().all(|s| !s.archived));
    let empty_archived = db
        .search_all(&SearchOpts {
            query: String::new(),
            only_archived: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(empty_archived.sessions.len(), 1);
    assert_eq!(empty_archived.sessions[0].id, "archived1");

    // Time-bound validation is a user-facing error, not a panic.
    let bad = close_gui::db::normalize_search_time_range(Some("not-a-date"), None);
    assert!(bad.is_err());
    let backwards = close_gui::db::normalize_search_time_range(
        Some("2026-02-01"),
        Some("2026-01-01"),
    );
    assert!(backwards.is_err());
    assert_eq!(
        close_gui::db::normalize_search_time("2026-01-31", true).unwrap().as_deref(),
        Some("2026-01-31T23:59:59")
    );
}

#[test]
fn db_search_handles_fts_syntax_and_short_queries() {
    let (_dir, db) = temp_db();
    db.create_session("spec", "Specials", "2026-03-01T00:00:00Z").unwrap();
    let message = r#"we handled alpha*beta (gamma) "quoted phrase" AND OR NOT near:field ^caret -minus %percent% under_score back\slash apostrophe's and go now with 量子纠缠"#;
    let id = db.add_message("spec", "user", message, None, "2026-03-01T00:01:00Z").unwrap();

    for query in [
        "alpha*beta",
        "(gamma)",
        "quoted phrase",
        "AND",
        "OR",
        "NOT",
        "near:field",
        "^caret",
        "-minus",
        "%percent%",
        "under_score",
        "back\\slash",
        "apostrophe's",
    ] {
        let resp = db.search_all(&SearchOpts {
            query: query.into(),
            ..Default::default()
        });
        assert!(resp.is_ok(), "query {query:?} must not error: {:?}", resp.err());
        let resp = resp.unwrap();
        assert!(
            resp.content_groups.iter().any(|g| g.session.id == "spec"),
            "query {query:?} should find the literal message: {resp:?}"
        );
    }

    // FTS operators / punctuation alone must never fail or return 500.
    for query in [
        "\"",
        "\"\"",
        "(",
        ")",
        ":",
        "*",
        "NEAR(",
        "AND OR NOT",
        "foo\"bar",
        "\\",
        "'; DROP TABLE messages;--",
        "***",
    ] {
        assert!(
            db.search_all(&SearchOpts {
                query: query.into(),
                ..Default::default()
            })
            .is_ok(),
            "syntax-only query {query:?} must be safe"
        );
    }

    // Trigram cannot match 1-2 characters; those go through the LIKE fallback.
    let short_en = db
        .search_all(&SearchOpts {
            query: "go".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(short_en.total_hits, 1);
    assert_eq!(short_en.content_groups[0].hits[0].message_id, id);
    let short_zh = db
        .search_all(&SearchOpts {
            query: "量子".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(short_zh.total_hits, 1);

    // Tool rows are not indexed.
    db.add_message("spec", "tool", "tool * marker", None, "2026-03-01T00:02:00Z")
        .unwrap();
    let tool = db
        .search_all(&SearchOpts {
            query: "tool * marker".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tool.total_hits, 0, "tool rows stay out of user search");
}

#[test]
fn db_search_index_stays_in_sync_across_write_fork_truncate_delete_and_compaction() {
    let (_dir, db) = temp_db();
    db.create_session("s", "Sync", "2026-03-01T00:00:00Z").unwrap();
    let m1 = db.add_message("s", "user", "syncmarker alpha", None, "2026-03-01T00:01:00Z").unwrap();

    let hit = |q: &str| -> Vec<(String, i64)> {
        db.search_all(&SearchOpts {
            query: q.into(),
            ..Default::default()
        })
        .unwrap()
        .content_groups
        .into_iter()
        .flat_map(|g| {
            let sid = g.session.id.clone();
            g.hits.into_iter().map(move |h| (sid.clone(), h.message_id))
        })
        .collect()
    };

    assert_eq!(hit("syncmarker"), vec![("s".to_string(), m1)]);

    let m2 = db
        .add_message("s", "assistant", "syncmarker beta", None, "2026-03-01T00:02:00Z")
        .unwrap();
    let both = hit("syncmarker");
    assert_eq!(both.len(), 2);
    assert!(both.iter().any(|(_, id)| *id == m2));

    // Truncate removes the tail message from the index too.
    db.truncate_messages_from("s", m2).unwrap();
    assert_eq!(hit("syncmarker"), vec![("s".to_string(), m1)]);

    // Fork indexes copied messages against the NEW message ids.
    let copied = db.fork_session("s", None, "fork", "2026-03-01T00:03:00Z").unwrap();
    assert_eq!(copied, 1);
    let fork_hits = hit("syncmarker");
    let fork_hit = fork_hits.iter().find(|(sid, _)| sid == "fork").expect("fork is searchable");
    assert_ne!(fork_hit.1, m1, "fork hit uses the copied message id");
    let fork_msgs = db.list_messages("fork").unwrap();
    assert_eq!(fork_hit.1, fork_msgs[0].id);

    // Delete removes the session's hits.
    db.delete_session("s").unwrap();
    let after_delete = hit("syncmarker");
    assert!(after_delete.iter().all(|(sid, _)| sid != "s"));
    assert!(after_delete.iter().any(|(sid, _)| sid == "fork"));

    // Compaction summaries are searchable with role=compaction.
    db.create_session("c", "Compaction", "2026-03-01T00:00:00Z").unwrap();
    let summary_id = db
        .add_compaction_summary("c", "compactmarker historical summary", "2026-03-01T00:05:00Z")
        .unwrap();
    let resp = db
        .search_all(&SearchOpts {
            query: "compactmarker".into(),
            ..Default::default()
        })
        .unwrap();
    let group = resp.content_groups.iter().find(|g| g.session.id == "c").unwrap();
    assert_eq!(group.hits[0].message_id, summary_id);
    assert_eq!(group.hits[0].role, "compaction");

    db.add_message("c", "user", "compactmarker temporary prose", None, "2026-03-01T00:06:00Z")
        .unwrap();
    db.clear_non_system_messages("c").unwrap();
    let after_clear = db
        .search_all(&SearchOpts {
            query: "compactmarker".into(),
            ..Default::default()
        })
        .unwrap();
    let group = after_clear.content_groups.iter().find(|g| g.session.id == "c").unwrap();
    assert_eq!(group.hits.len(), 1, "only the surviving summary remains");
    assert_eq!(group.hits[0].role, "compaction");

    // Existing recall still works against the migrated table.
    assert!(!db.recall("fork", "syncmarker alpha", 5).unwrap().is_empty());
}

#[test]
fn legacy_fts_table_is_migrated_and_missing_index_is_rebuilt() {
    // Hand-build a pre-G08 database: old 4-column message_fts with a row, plus
    // a conversation that predates the backfill.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT 'New chat',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT NOT NULL, tool_calls TEXT, created_at TEXT NOT NULL);
            CREATE VIRTUAL TABLE message_fts USING fts5(
                content, session_id UNINDEXED, role UNINDEXED, ts UNINDEXED, tokenize='trigram');
            INSERT INTO sessions (id,title,created_at,updated_at) VALUES
                ('legacy1','Old conversation','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO messages (session_id,role,content,created_at)
                VALUES ('legacy1','user','legacy needle phrase','2026-01-01T00:01:00Z');
            INSERT INTO message_fts (content,session_id,role,ts)
                VALUES ('legacy needle phrase','legacy1','user','2026-01-01T00:01:00Z');
            "#,
        )
        .unwrap();
    }
    let db = Db::open_at(&path).unwrap();
    let resp = db
        .search_all(&SearchOpts {
            query: "legacy needle".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.total_hits, 1, "legacy conversation becomes searchable: {resp:?}");
    let msg_id = db.list_messages("legacy1").unwrap()[0].id;
    assert_eq!(resp.content_groups[0].hits[0].message_id, msg_id);
    assert_eq!(resp.index_status, "ok");

    // Old code that wrote rows without message_id can no longer mislabel hits;
    // the table now carries the column.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(message_fts)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(|c| c.ok())
            .collect();
        assert!(cols.iter().any(|c| c == "message_id"), "columns: {cols:?}");
    }

    // Empty index while messages exist is backfilled on the next open.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM message_fts", []).unwrap();
    }
    drop(db);
    let db = Db::open_at(&path).unwrap();
    let resp = db
        .search_all(&SearchOpts {
            query: "legacy needle".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.total_hits, 1, "empty index was backfilled at open");

    // Dropping the index at runtime self-heals on the next search.
    drop_table(&path, "message_fts");
    let resp = db
        .search_all(&SearchOpts {
            query: "legacy needle".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.total_hits, 1);
    assert_eq!(resp.index_status, "rebuilt");
    let again = db
        .search_all(&SearchOpts {
            query: "legacy needle".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(again.index_status, "ok");
}

// ---------------------------------------------------------------- HTTP API

#[tokio::test]
async fn http_search_returns_grouped_hits_with_snippets_and_location() {
    let _lock = config_lock();
    let t = make_app();
    t.state
        .db
        .create_session("http1", "HTTP search", "2026-03-01T00:00:00Z")
        .unwrap();
    let mid = t
        .state
        .db
        .add_message(
            "http1",
            "assistant",
            "the httpphrase appears in this answer",
            None,
            "2026-03-01T00:01:00Z",
        )
        .unwrap();
    t.state
        .db
        .create_session("http2", "httpphrase title", "2026-03-02T00:00:00Z")
        .unwrap();

    let uri = format!("/api/sessions/search?q={}", urlencode("httpphrase"));
    let (status, body) = get(&t, &uri).await;
    assert_eq!(status, StatusCode::OK, "search: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["query"], "httpphrase");
    assert_eq!(body["scope"], "all");
    assert_eq!(body["index_status"], "ok");
    let groups = body["content_groups"].as_array().expect("content_groups array");
    assert_eq!(groups.len(), 1, "{body}");
    assert_eq!(groups[0]["session"]["id"], "http1");
    let hit = &groups[0]["hits"][0];
    assert_eq!(hit["message_id"], mid as i64);
    assert!(hit["snippet"].as_str().unwrap().contains("httpphrase"));
    assert!(hit["highlights"].as_array().unwrap().len() >= 1);
    let title_matches = body["title_matches"].as_array().unwrap();
    assert_eq!(title_matches.len(), 1);
    assert_eq!(title_matches[0]["id"], "http2");
    let sessions = body["sessions"].as_array().unwrap();
    assert!(sessions.iter().any(|s| s["id"] == "http1"));
    assert!(sessions.iter().any(|s| s["id"] == "http2"));
    assert_eq!(body["total_hits"], 1);
    assert_eq!(body["total_sessions"], 2);
    assert_eq!(body["has_more"], false);

    // scope=content drops the title-only match; scope=title drops the hit.
    let (_, content) = get(&t, &format!("/api/sessions/search?q=httpphrase&scope=content")).await;
    assert_eq!(content["title_matches"].as_array().unwrap().len(), 0);
    assert_eq!(content["content_groups"].as_array().unwrap().len(), 1);
    let (_, title) = get(&t, &format!("/api/sessions/search?q=httpphrase&scope=title")).await;
    assert_eq!(title["title_matches"].as_array().unwrap().len(), 1);
    assert_eq!(title["content_groups"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn http_search_filters_validates_and_never_500s_on_syntax_chars() {
    let _lock = config_lock();
    let t = make_app();
    t.state.db.create_session("a1", "Active", "2026-01-05T00:00:00Z").unwrap();
    t.state
        .db
        .add_message("a1", "user", "httpneedle literal alpha*beta (gamma)", None, "2026-01-05T00:01:00Z")
        .unwrap();
    t.state.db.create_session("ar1", "Archived title", "2026-01-06T00:00:00Z").unwrap();
    t.state.db.set_session_archived("ar1", true).unwrap();
    t.state
        .db
        .add_message("ar1", "user", "httpneedle archived", None, "2026-01-06T00:01:00Z")
        .unwrap();
    t.state
        .db
        .add_message("a1", "assistant", "httpneedle second hit", None, "2026-01-05T00:02:00Z")
        .unwrap();

    // Validation errors are 400 with human messages.
    for (uri, code) in [
        ("/api/sessions/search?q=x&scope=nope", "bad_scope"),
        ("/api/sessions/search?q=x&limit=abc", "bad_limit"),
        ("/api/sessions/search?q=x&offset=-1", "bad_offset"),
        ("/api/sessions/search?q=x&since=notadate", "bad_time_range"),
        (
            "/api/sessions/search?q=x&since=2026-02-01&until=2026-01-01",
            "bad_time_range",
        ),
    ] {
        let (status, body) = get(&t, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(body["error"], code, "{uri}: {body}");
        assert!(!body["message"].as_str().unwrap_or("").is_empty());
    }

    // FTS syntax characters are data, never 500.
    for q in ["\"", "(gamma)", "alpha*beta", "AND OR NOT", "near:field", "'; DROP TABLE messages;--"] {
        let (status, body) = get(&t, &format!("/api/sessions/search?q={}", urlencode(q))).await;
        assert_eq!(status, StatusCode::OK, "query {q:?} must not 500: {body}");
    }
    let (_, syntax_hit) = get(&t, &format!("/api/sessions/search?q={}", urlencode("alpha*beta"))).await;
    assert_eq!(syntax_hit["total_hits"], 1, "literal special-char query finds content: {syntax_hit}");

    // Empty query keeps the list behavior.
    let (status, empty) = get(&t, "/api/sessions/search").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["ok"], true);
    assert_eq!(empty["total_hits"], 0);
    assert_eq!(empty["sessions"].as_array().unwrap().len(), 1);
    assert!(empty["sessions"].as_array().unwrap().iter().all(|s| s["id"] != "ar1"));

    // Archive filters.
    let (_, archived) = get(&t, "/api/sessions/search?q=httpneedle&archived=1").await;
    assert_eq!(archived["total_hits"], 3);
    assert_eq!(archived["content_groups"].as_array().unwrap().len(), 2);
    let (_, only) = get(&t, "/api/sessions/search?q=httpneedle&archived=only").await;
    assert_eq!(only["total_hits"], 1);
    assert_eq!(only["content_groups"][0]["session"]["id"], "ar1");

    // Time range + pagination.
    let (_, ranged) = get(
        &t,
        "/api/sessions/search?q=httpneedle&archived=1&since=2026-01-06&until=2026-01-06",
    )
    .await;
    assert_eq!(ranged["total_hits"], 1);
    assert_eq!(ranged["content_groups"][0]["session"]["id"], "ar1");
    let (_, page1) = get(&t, "/api/sessions/search?q=httpneedle&limit=1&offset=0").await;
    assert_eq!(page1["total_hits"], 2);
    assert_eq!(page1["limit"], 1);
    assert_eq!(page1["has_more"], true);
    let (_, page2) = get(&t, "/api/sessions/search?q=httpneedle&limit=1&offset=1").await;
    assert_eq!(page2["has_more"], false);
    assert_eq!(page2["content_groups"][0]["hits"].as_array().unwrap().len(), 1);
    let (_, clamped) = get(&t, "/api/sessions/search?q=httpneedle&limit=500").await;
    assert_eq!(clamped["limit"], 100, "limit is capped and echoed");
}

#[tokio::test]
async fn http_search_rebuilds_missing_index_instead_of_500() {
    let _lock = config_lock();
    let t = make_app();
    t.state.db.create_session("m1", "Missing index", "2026-03-01T00:00:00Z").unwrap();
    t.state
        .db
        .add_message("m1", "user", "rebuildneedle here", None, "2026-03-01T00:01:00Z")
        .unwrap();
    drop_table(&t.db_path, "message_fts");
    let (status, body) = get(&t, "/api/sessions/search?q=rebuildneedle").await;
    assert_eq!(status, StatusCode::OK, "missing index must not 500: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["total_hits"], 1);
    assert_eq!(body["index_status"], "rebuilt");
    let (_, again) = get(&t, "/api/sessions/search?q=rebuildneedle").await;
    assert_eq!(again["index_status"], "ok");
    assert_eq!(again["total_hits"], 1);
}

// ------------------------------------------------------------ UI contract

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn fn_body(js: &str, marker: &str) -> String {
    let start = js.find(marker).unwrap_or_else(|| panic!("missing {marker}"));
    let rest = &js[start..];
    let open = rest.find('{').unwrap();
    let bytes = rest.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return rest[..=i].to_string();
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced body for {marker}")
}

#[test]
fn search_ui_is_wired_to_the_full_text_api_with_safe_highlight_nodes() {
    let html = web("index.html");
    for needle in [
        "id=\"session-search-panel\"",
        "id=\"search-results\"",
        "id=\"search-more\"",
        "id=\"search-include-archived\"",
        "data-i18n-placeholder=\"session.search\"",
        "data-i18n-aria-label=\"search.panel.aria\"",
    ] {
        assert!(html.contains(needle), "index.html missing {needle}");
    }
    let sessions = web("app-sessions.js");
    for needle in [
        "/api/sessions/search?",
        "params.set(\"scope\", \"all\")",
        "function renderSessionSearch",
        "function scheduleSessionContentSearch",
        "function jumpToSearchHit",
        "function revealSearchHit",
        "loadEarlierHistory().then(attempt)",
        "search-jump-target",
        "sessionContentSearch.archived",
        "onclick",
    ] {
        if needle == "onclick" {
            assert!(
                !sessions.contains("onclick") && !sessions.contains("innerHTML += \"<mark"),
                "search results must not use inline HTML injection"
            );
            continue;
        }
        assert!(sessions.contains(needle), "app-sessions.js missing {needle}");
    }
    let highlight_fn = fn_body(&sessions, "function renderHighlightedText(");
    assert!(highlight_fn.contains("createElement(\"mark\")"));
    assert!(highlight_fn.contains("textContent"));
    assert!(!highlight_fn.contains("innerHTML"), "highlighting must use text nodes, not innerHTML");
    let shell = web("app-shell.js");
    assert!(
        shell.contains("scheduleSessionContentSearch(next)"),
        "the sidebar input must drive the full-text panel"
    );
    let css = web("style.css");
    assert!(css.contains(".search-panel"));
    assert!(css.contains(".msg.search-jump-target"));
}

#[test]
fn search_i18n_keys_exist_in_both_languages() {
    let core = web("i18n-core.js");
    let en_at = core.find("\n  en: {").expect("en block");
    let zh_at = core.find("\n  zh: {").expect("zh block");
    assert!(en_at < zh_at);
    let en = &core[en_at..zh_at];
    let after_zh = &core[zh_at..];
    let zh_end = after_zh.find("\n};").unwrap_or(after_zh.len());
    let zh = &after_zh[..zh_end];
    for key in [
        "session.search",
        "search.panel.aria",
        "search.archived",
        "search.archivedTag",
        "search.searching",
        "search.noResults",
        "search.failed",
        "search.retry",
        "search.titles",
        "search.messages",
        "search.summary",
        "search.titleOnlySummary",
        "search.more",
        "search.loadingMore",
        "search.hitGone",
        "search.role.user",
        "search.role.assistant",
        "search.role.compaction",
        "search.role.other",
        "search.indexRebuilt",
        "search.degraded",
    ] {
        let line = format!("\"{key}\":");
        assert!(en.contains(&line), "EN missing {key}");
        assert!(zh.contains(&line), "ZH missing {key}");
    }
    let en_placeholder = en
        .lines()
        .find(|l| l.contains("\"session.search\":"))
        .unwrap();
    assert!(en_placeholder.contains("titles and messages"), "placeholder advertises content search");
    let zh_placeholder = zh
        .lines()
        .find(|l| l.contains("\"session.search\":"))
        .unwrap();
    assert!(zh_placeholder.contains("消息"), "zh placeholder advertises message search");
}


#[test]
fn search_highlight_helpers_split_utf16_and_escape_text() {
    let sessions = web("app-sessions.js");
    let split = fn_body(&sessions, "function splitHighlightSegments(");
    let compute = fn_body(&sessions, "function computeHighlightRanges(");
    let render = fn_body(&sessions, "function renderHighlightedText(");
    let script = format!(
        r#"
{split}
{compute}
{render}
function show(segs) {{
  return segs.map(function (s) {{ return (s.hit ? "1:" : "0:") + s.text; }}).join("|");
}}
print(show(splitHighlightSegments("alpha beta gamma", [{{start: 6, end: 10}}])));
print(show(splitHighlightSegments("世界你好", [{{start: 0, end: 2}}, {{start: 4, end: 7}}, {{start: 1, end: 3}}])));
print(show(splitHighlightSegments("😀 token", [{{start: 0, end: 2}}])));
print(show(splitHighlightSegments("abc", [])));
print(JSON.stringify(computeHighlightRanges("Release Notes", "notes release")));
var made = [];
var document = {{
  createElement: function (tag) {{
    return {{ tagName: tag, textContent: "", innerHTML: null, children: [],
      appendChild: function (c) {{ this.children.push(c); }} }};
  }},
  createTextNode: function (t) {{ return {{ text: String(t) }}; }}
}};
var host = document.createElement("span");
renderHighlightedText(host, "a<b>c", [{{start: 1, end: 4}}]);
print(host.children.map(function (c) {{
  return c.tagName ? ("<" + c.tagName + ">" + c.textContent + "</" + c.tagName + ">") : c.text;
}}).join(""));
"#,
        split = split,
        compute = compute,
        render = render
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "0:alpha |1:beta|0: gamma", "basic slice: {out}");
    assert_eq!(
        lines[1], "1:世界你|0:好",
        "overlapping/out-of-range UTF-16 ranges are clamped and merged: {out}"
    );
    assert_eq!(lines[2], "1:😀|0: token", "surrogate pair offsets are UTF-16 units: {out}");
    assert_eq!(lines[3], "0:abc");
    assert!(lines[4].contains("\"start\":8") && lines[4].contains("\"end\":13"), "title highlight ranges: {out}");
    assert!(lines[4].contains("\"start\":0") && lines[4].contains("\"end\":7"), "both terms found: {out}");
    assert_eq!(lines[5], "a<mark><b></mark>c", "text is rendered through text nodes, not innerHTML: {out}");
}

