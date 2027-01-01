//! v2.2.0 — session list paging, filtering and sorting pushed into SQL.
//!
//! The contract these tests pin:
//!   * LIMIT/OFFSET and ORDER BY happen in SQLite, and total comes from one
//!     COUNT(*) over the SAME filter — not from loading every row and counting
//!     in memory;
//!   * search is a bound PARAMETER with % and _ escaped, so a wildcard or an
//!     injection payload is just text and can never change the query;
//!   * every ordering ends in the row id, so two conversations with the same
//!     updated_at can never land on two pages (or vanish between them);
//!   * GET /api/sessions with none of the paging parameters still returns the
//!     old bare array, so existing clients keep working unchanged.
//!
//! Everything here runs through the shipped Db and the shipped router.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::db::{Db, SessionListOpts, SessionSort};
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn tmp_db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("paging.db")).unwrap();
    (dir, db)
}

/// A page request with everything else left at its default.
fn page(page: u32, page_size: u32) -> SessionListOpts {
    SessionListOpts {
        page,
        page_size,
        ..Default::default()
    }
}

fn ids(db: &Db, opts: &SessionListOpts) -> (Vec<String>, i64) {
    let (rows, total) = db.list_sessions_page(opts).unwrap();
    (rows.into_iter().map(|r| r.id).collect(), total)
}

/// Seven ordinary chats one day apart, one Close orchestrator, one archived
/// chat, one pin (on an older row so pinned-first is distinguishable from
/// recency) and one folder move.
fn seed(db: &Db) {
    db.create_folder("work", "Work", "2025-11-01T00:00:00Z")
        .unwrap();
    for (id, title, ts) in [
        ("s1", "Alpha", "2026-01-01T00:00:00Z"),
        ("s2", "Beta", "2026-01-02T00:00:00Z"),
        ("s3", "Gamma", "2026-01-03T00:00:00Z"),
        ("s4", "Delta", "2026-01-04T00:00:00Z"),
        ("s5", "\u{4e2d}\u{6587} \u{4f1a}\u{8bdd}", "2026-01-05T00:00:00Z"),
        ("s6", "50% off", "2026-01-06T00:00:00Z"),
        ("s7", "under_score", "2026-01-07T00:00:00Z"),
    ] {
        db.create_session(id, title, ts).unwrap();
    }
    db.create_session_kind("close1", "Close orchestrator", "2026-01-08T00:00:00Z", "close")
        .unwrap();
    db.create_session("arch1", "Old news", "2025-12-01T00:00:00Z")
        .unwrap();
    db.set_session_archived("arch1", true).unwrap();
    db.set_session_pinned("s2", true).unwrap();
    db.set_session_folder("s4", "work").unwrap();
}

/// Non-archived rows in the seeded fixture: s1..s7 + close1.
const SEEDED_VISIBLE: i64 = 8;

fn seeded_state() -> (tempfile::TempDir, Arc<ServerState>, axum::Router) {
    let (dir, db) = tmp_db();
    seed(&db);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "owner-token".to_string(),
    ));
    let app = router(state.clone());
    (dir, state, app)
}

async fn call(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", "Bearer owner-token")
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn session_ids(json: &serde_json::Value) -> Vec<String> {
    json["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .map(|s| s["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

// ---------------------------------------------------------------- paging

/// A page holds exactly the requested number of rows.
#[test]
fn one_page_holds_exactly_page_size_rows() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let (rows, total) = ids(&db, &page(1, 3));
    assert_eq!(rows.len(), 3, "page_size must bound the page");
    assert_eq!(total, SEEDED_VISIBLE);
}

/// Pages are disjoint and together cover the whole list: no row is served
/// twice and none is skipped.
#[test]
fn every_page_is_disjoint_and_the_union_is_the_whole_list() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let mut seen: Vec<String> = Vec::new();
    for p in 1..=3 {
        let (rows, total) = ids(&db, &page(p, 3));
        assert_eq!(total, SEEDED_VISIBLE, "total is per filter, not per page");
        seen.extend(rows);
    }
    assert_eq!(seen.len(), SEEDED_VISIBLE as usize, "3 + 3 + 2");
    let distinct: BTreeSet<&String> = seen.iter().collect();
    assert_eq!(distinct.len(), seen.len(), "a row must not appear on two pages");
}

/// total describes the filter; asking past the end still reports it.
#[test]
fn total_survives_a_page_past_the_end() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let (rows, total) = ids(&db, &page(99, 3));
    assert!(rows.is_empty(), "a page past the end is empty");
    assert_eq!(total, SEEDED_VISIBLE, "total is COUNT(*), not rows.len()");
}

/// page=0 reads as the first page; page_size=0 means "use the default".
#[test]
fn zero_page_and_zero_page_size_fall_back() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let (zero, total) = ids(&db, &page(0, 0));
    assert_eq!(total, SEEDED_VISIBLE);
    assert_eq!(zero, ids(&db, &page(1, close_gui::db::DEFAULT_SESSION_PAGE_SIZE)).0);
    assert_eq!(zero.len(), SEEDED_VISIBLE as usize, "the default page is big enough for the fixture");
}

/// A hostile ?page_size= cannot make one response serialise the whole table.
#[test]
fn page_size_is_capped() {
    let (_dir, db) = tmp_db();
    for i in 0..210 {
        db.create_session(&format!("s{i:03}"), &format!("t{i}"), "2026-01-01T00:00:00Z")
            .unwrap();
    }
    let (rows, total) = db.list_sessions_page(&page(1, 10_000)).unwrap();
    assert_eq!(total, 210);
    assert_eq!(
        rows.len(),
        close_gui::db::MAX_SESSION_PAGE_SIZE as usize,
        "one page may not exceed the cap"
    );
}

// ------------------------------------------------------------- filtering

#[test]
fn search_finds_a_chinese_title() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let opts = SessionListOpts {
        search: Some("\u{4f1a}\u{8bdd}".to_string()),
        ..page(1, 20)
    };
    let (rows, total) = ids(&db, &opts);
    assert_eq!(rows, vec!["s5".to_string()], "CJK substring search matches");
    assert_eq!(total, 1);
}

#[test]
fn search_is_case_insensitive_and_partial() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let opts = SessionListOpts {
        search: Some("alph".to_string()),
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &opts).0, vec!["s1".to_string()]);
}

#[test]
fn kind_filter_returns_only_that_kind() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let close = SessionListOpts {
        kind: Some("close".to_string()),
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &close), (vec!["close1".to_string()], 1));

    let chat = SessionListOpts {
        kind: Some("chat".to_string()),
        ..page(1, 20)
    };
    let (rows, total) = ids(&db, &chat);
    assert_eq!(total, SEEDED_VISIBLE - 1, "the orchestrator is not a chat");
    assert!(!rows.contains(&"close1".to_string()));
}

#[test]
fn folder_filter_returns_only_that_folder() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let work = SessionListOpts {
        folder_id: Some("work".to_string()),
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &work), (vec!["s4".to_string()], 1));

    let default_folder = SessionListOpts {
        folder_id: Some(close_gui::db::DEFAULT_FOLDER_ID.to_string()),
        ..page(1, 20)
    };
    let (rows, total) = ids(&db, &default_folder);
    assert_eq!(total, SEEDED_VISIBLE - 1);
    assert!(!rows.contains(&"s4".to_string()), "a moved conversation leaves the default folder");
}

#[test]
fn archived_rows_are_hidden_by_default_and_reachable_explicitly() {
    let (_dir, db) = tmp_db();
    seed(&db);

    let (rows, total) = ids(&db, &page(1, 20));
    assert_eq!(total, SEEDED_VISIBLE);
    assert!(!rows.contains(&"arch1".to_string()), "archived is excluded by default");

    let with_archived = SessionListOpts {
        include_archived: true,
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &with_archived).1, SEEDED_VISIBLE + 1);

    let only_archived = SessionListOpts {
        only_archived: true,
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &only_archived), (vec!["arch1".to_string()], 1));
}

// --------------------------------------------------------------- ordering

#[test]
fn sort_recent_is_newest_first() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let opts = SessionListOpts {
        sort: SessionSort::Recent,
        ..page(1, 20)
    };
    assert_eq!(
        ids(&db, &opts).0,
        vec!["close1", "s7", "s6", "s5", "s4", "s3", "s2", "s1"]
    );
}

#[test]
fn sort_title_is_alphabetical() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let opts = SessionListOpts {
        sort: SessionSort::Title,
        ..page(1, 20)
    };
    let (rows, _) = db.list_sessions_page(&opts).unwrap();
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "50% off",
            "Alpha",
            "Beta",
            "Close orchestrator",
            "Delta",
            "Gamma",
            "under_score",
            "\u{4e2d}\u{6587} \u{4f1a}\u{8bdd}",
        ]
    );
}

#[test]
fn sort_pinned_first_puts_the_pin_on_top() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let (rows, _) = ids(&db, &page(1, 20));
    assert_eq!(rows[0], "s2", "the pinned, older conversation comes first");
    assert_eq!(
        &rows[1..],
        &["close1", "s7", "s6", "s5", "s4", "s3", "s1"],
        "the rest stay newest-first"
    );
}

/// updated_at has second resolution, so ties are common. The id tie-breaker is
/// what keeps paging stable: every page is deterministic and the pages are
/// disjoint.
#[test]
fn identical_timestamps_do_not_duplicate_or_drop_rows() {
    let (_dir, db) = tmp_db();
    for id in ["t1", "t2", "t3", "t4", "t5"] {
        db.create_session(id, id, "2026-01-01T00:00:00Z").unwrap();
    }
    let (first, _) = ids(&db, &page(1, 2));
    assert_eq!(first, vec!["t5".to_string(), "t4".to_string()], "ties fall back to id DESC");
    assert_eq!(ids(&db, &page(1, 2)).0, first, "the same query is repeatable");

    let mut seen: Vec<String> = Vec::new();
    for p in 1..=3 {
        seen.extend(ids(&db, &page(p, 2)).0);
    }
    assert_eq!(seen, vec!["t5", "t4", "t3", "t2", "t1"], "every tied row appears exactly once");
}

// -------------------------------------------------- injection / escaping

/// "%" is a title character, not a wildcard: LIKE patterns are escaped before
/// they are bound.
#[test]
fn percent_and_underscore_are_literal() {
    let (_dir, db) = tmp_db();
    seed(&db);
    let percent = SessionListOpts {
        search: Some("%".to_string()),
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &percent), (vec!["s6".to_string()], 1), "only the title containing %");

    let underscore = SessionListOpts {
        search: Some("_".to_string()),
        ..page(1, 20)
    };
    assert_eq!(ids(&db, &underscore), (vec!["s7".to_string()], 1), "only the title containing _");
}

/// Search is a bound parameter, so SQL in the search box is just a search term
/// that matches nothing — and the table is still there afterwards.
#[test]
fn sql_injection_payload_is_only_a_search_term() {
    let (_dir, db) = tmp_db();
    seed(&db);

    for payload in ["' OR 1=1 --", "'; DROP TABLE sessions; --", "\\' OR '1'='1"] {
        let opts = SessionListOpts {
            search: Some(payload.to_string()),
            ..page(1, 20)
        };
        let (rows, total) = ids(&db, &opts);
        assert!(rows.is_empty(), "payload {payload:?} must match no title");
        assert_eq!(total, 0, "payload {payload:?} must not widen the filter");
    }

    assert_eq!(
        db.list_sessions().unwrap().len(),
        SEEDED_VISIBLE as usize,
        "the sessions table survived the payloads"
    );
}

// ------------------------------------------------------------ HTTP routes

/// No paging parameters = the pre-2.2.0 response, byte for byte: a bare array.
#[tokio::test]
async fn the_unpaged_route_keeps_the_legacy_bare_array() {
    let (_dir, state, app) = seeded_state();
    let (status, json) = call(&app, "/api/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert!(json.is_array(), "an old client still gets an array, not an envelope");

    let legacy: Vec<String> = state
        .db
        .list_sessions()
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    let served: Vec<String> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(served, legacy, "same rows, same order as list_sessions()");
    assert_eq!(served.len(), SEEDED_VISIBLE as usize);
}

/// Any paging parameter switches to the envelope with a real total.
#[tokio::test]
async fn the_paged_route_returns_a_page_and_a_real_total() {
    let (_dir, _state, app) = seeded_state();
    let (status, json) = call(&app, "/api/sessions?page=2&page_size=3&sort=title").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
    assert_eq!(json["total"], SEEDED_VISIBLE);
    assert_eq!(json["page"], 2);
    assert_eq!(json["page_size"], 3);
    assert_eq!(
        session_ids(&json),
        vec!["close1", "s4", "s3"],
        "rows 4-6 of the title order"
    );
}

/// ?kind= and ?search= reach SQL, and a CJK/percent term survives URL decoding.
#[tokio::test]
async fn the_route_passes_kind_search_and_folder_through() {
    let (_dir, _state, app) = seeded_state();

    let (_, close) = call(&app, "/api/sessions?kind=close").await;
    assert_eq!(close["total"], 1);
    assert_eq!(session_ids(&close), vec!["close1"]);

    let (_, percent) = call(&app, "/api/sessions?search=%25").await;
    assert_eq!(percent["total"], 1, "%25 decodes to a literal percent");
    assert_eq!(session_ids(&percent), vec!["s6"]);

    let (_, folder) = call(&app, "/api/sessions?folder_id=work").await;
    assert_eq!(folder["total"], 1);
    assert_eq!(session_ids(&folder), vec!["s4"]);
}

/// An injection payload sent over HTTP changes nothing but the search term.
#[tokio::test]
async fn the_route_is_not_injectable() {
    let (_dir, state, app) = seeded_state();
    let (status, json) = call(&app, "/api/sessions?search=%27%20OR%201%3D1%20--").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 0);
    assert!(session_ids(&json).is_empty());
    assert_eq!(
        state.db.list_sessions().unwrap().len(),
        SEEDED_VISIBLE as usize,
        "the payload was a search term, not SQL"
    );
}

/// Garbage parameters fall back to the defaults instead of failing the request.
#[tokio::test]
async fn bad_paging_parameters_fall_back_to_defaults() {
    let (_dir, _state, app) = seeded_state();
    let (status, json) = call(&app, "/api/sessions?sort=bogus&page=abc&page_size=-1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], SEEDED_VISIBLE);
    assert_eq!(json["page"], 1);
    assert_eq!(json["page_size"], close_gui::db::DEFAULT_SESSION_PAGE_SIZE);
    assert_eq!(session_ids(&json).len(), SEEDED_VISIBLE as usize);
}
