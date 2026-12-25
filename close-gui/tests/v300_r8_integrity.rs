//! v3.0 R8-H2: the database must not keep what the user deleted, and must not
//! be written to once it is damaged.
//!
//! Both claims are measured on the file, not on the API: the first reads the
//! tables directly, the second corrupts a real page and opens it again.

use rusqlite::Connection;

fn temp_db_path(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("close_r8_h2_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("r8.db")
}

#[test]
fn deleting_a_conversation_leaves_no_orphaned_rows() {
    let path = temp_db_path("orphans");
    {
        let db = close_gui::db::Db::open_at(&path).expect("db opens");
        db.create_session("s1", "One", "2026-01-01T00:00:00Z").unwrap();
        db.create_session("s2", "Two", "2026-01-01T00:00:00Z").unwrap();
        for i in 0..5 {
            db.add_message("s1", "user", &format!("hello {i}"), None, "2026-01-01T00:00:01Z")
                .unwrap();
        }
        for i in 0..3 {
            db.add_message("s2", "user", &format!("other {i}"), None, "2026-01-01T00:00:02Z")
                .unwrap();
        }
        db.delete_session("s1").unwrap();
    }
    // A second connection reads what is actually on disk.
    let conn = Connection::open(&path).unwrap();
    let orphans: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id NOT IN (SELECT id FROM sessions)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0, "a deleted conversation leaves no messages behind");
    let left: i64 = conn.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 3, "the other conversation is untouched");
    // I-70: this line used to assert `fk == 0 || fk == 1`, which is true for
    // both possible answers and therefore proved nothing. It cannot be replaced
    // with a fixed expectation either: the value on a PLAIN connection depends on
    // the SQLite build (the bundled one compiles with
    // SQLITE_DEFAULT_FOREIGN_KEYS=1, a system library usually does not). What
    // matters is the connection the app runs on, and that is asserted where it
    // can be observed — `the_production_constructor_applies_the_same_contract`
    // reads the pragma through `Db` itself.
    // (No pragma assertion here — see the note above: on a plain connection the
    // answer depends on the SQLite build, so any fixed expectation would be a
    // claim about the toolchain rather than about this code.)
}


/// I-03: the constructor the APP runs must apply the same contract as the one
/// the tests use.
///
/// Before this, `Db::open()` opened the file bare: no `foreign_keys` pragma (so
/// the schema's ON DELETE CASCADE never fired in production) and no integrity
/// pre-flight (so a damaged database was written to, turning a bad page into a
/// lost conversation). Every test in this file used `open_at`, i.e. the path the
/// app never takes — which is why a green suite proved nothing.
///
/// The second half corrupts a real file and asks the PRODUCTION constructor to
/// open it: refusing is the contract.
#[test]
fn the_production_constructor_applies_the_same_contract() {
    let dir = std::env::temp_dir().join(format!("close_prod_open_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The only test in this binary that uses the env-derived path.
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);

    {
        let db = close_gui::db::Db::open().expect("the production constructor must open");
        assert!(
            db.foreign_keys_enabled(),
            "Db::open() must turn foreign_keys ON: it is per connection and OFF by default"
        );
        db.create_session("s-prod", "One", "2026-01-01T00:00:00Z")
            .expect("usable");
    }

    // A file that is not a database must be refused, not written to.
    std::fs::write(dir.join("close.db"), b"this is not a sqlite database").unwrap();
    let refused = close_gui::db::Db::open();
    assert!(
        refused.is_err(),
        "Db::open() must refuse a damaged database instead of writing into it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_page_is_reported_with_the_copy_that_was_kept() {
    let path = temp_db_path("corrupt");
    {
        let db = close_gui::db::Db::open_at(&path).expect("db opens");
        db.create_session("s1", "One", "2026-01-01T00:00:00Z").unwrap();
        for i in 0..50 {
            db.add_message("s1", "user", &format!("row {i}"), None, "2026-01-01T00:00:01Z")
                .unwrap();
        }
    }
    // Overwrite a page in the middle of the file: schema is intact, the table
    // content is not. That is the shape a bad disk produces.
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let len = f.metadata().unwrap().len();
        f.seek(SeekFrom::Start(len / 2)).unwrap();
        f.write_all(&[0x5A; 512]).unwrap();
    }

    let err = match close_gui::db::Db::open_at(&path) {
        Ok(_) => panic!("a damaged database must not open"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("damaged") && msg.contains("corrupt-"),
        "the error names the problem and the copy that was kept: {msg}"
    );
    let dir = path.parent().unwrap();
    let kept = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().contains("corrupt-"));
    assert!(kept, "a copy of the damaged file is kept beside it");
}
