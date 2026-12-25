//! v1.0.113 — usage ledger: concurrency, empty table, day bucketing.
//!
//! The ledger is written from the runtime thread of EVERY session, so the
//! interesting questions are "do concurrent turns lose rows?" and "does a row
//! written yesterday stay out of today's bucket?".

use std::sync::Arc;

use close_gui::db::Db;

fn ts_days_ago(days: i64) -> String {
    // Keep it simple and deterministic: derive from the real clock in UTC.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let secs = now - days * 86_400;
    let days_since_epoch = secs / 86_400;
    let rem = secs % 86_400;
    let (y, mo, d) = civil_from_days(days_since_epoch);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[test]
fn concurrent_sessions_do_not_lose_usage_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_at(&dir.path().join("close.db")).unwrap());

    let mut handles = Vec::new();
    for session in 0..8 {
        let db = Arc::clone(&db);
        handles.push(std::thread::spawn(move || {
            for turn in 0..25u64 {
                db.record_usage(
                    &ts_days_ago(0),
                    &format!("session-{session}"),
                    "p1",
                    "deepseek-chat",
                    "openai",
                    100,
                    20,
                    1,
                    500,
                    800,
                )
                .unwrap();
                let _ = turn;
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let v = db.usage_summary(30).unwrap();
    assert_eq!(v["all"]["turns"], 200, "every concurrent insert must be persisted");
    assert_eq!(v["all"]["prompt_tokens"], 20_000);
    assert_eq!(v["all"]["completion_tokens"], 4_000);
    assert_eq!(v["all"]["total_tokens"], 24_000);
    assert_eq!(v["today"]["turns"], 200);
    assert_eq!(v["models"][0]["model"], "deepseek-chat");
    assert_eq!(v["models"][0]["turns"], 200);
}

#[test]
fn an_empty_ledger_reports_zero_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("close.db")).unwrap();
    let v = db.usage_summary(30).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["all"]["turns"], 0);
    assert_eq!(v["today"]["total_tokens"], 0);
    assert!(v["daily"].as_array().unwrap().is_empty());
    assert!(v["models"].as_array().unwrap().is_empty());
}

#[test]
fn old_rows_stay_out_of_the_today_and_week_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("close.db")).unwrap();
    let old = ts_days_ago(40);
    db.record_usage(&old, "s1", "p1", "old-model", "anthropic", 10, 2, 1, 100, 200)
        .unwrap();
    let fresh = ts_days_ago(0);
    db.record_usage(&fresh, "s1", "p1", "new-model", "gemini", 30, 4, 2, 300, 400)
        .unwrap();

    let v = db.usage_summary(30).unwrap();
    assert_eq!(v["all"]["turns"], 2, "all-time keeps everything");
    assert_eq!(v["today"]["turns"], 1, "only today's row is in today");
    assert_eq!(v["week"]["turns"], 1);
    assert_eq!(v["month"]["turns"], 1);
    assert_eq!(v["today"]["prompt_tokens"], 30);
    let daily = v["daily"].as_array().unwrap();
    assert_eq!(daily.len(), 1, "the 30-day series must not contain a 40-day-old row");
    assert_eq!(daily[0]["prompt_tokens"], 30);
}
