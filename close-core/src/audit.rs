//! Structured audit events (reference log-only audit pair parity).
//!
//! Every event is one line in <data_root>/audit.log:
//!
//!   [<rfc3339>] <kind> <compact-json-object>
//!
//! The vocabulary mirrors reference's log-only session events that never enter the
//! model transcript: approval/asked, approval/decided, sandbox/mode,
//! approval/policy, permission/preset, sandbox/execution, plus
//! sandbox/escalation. Audit writes are best-effort (never fail the caller)
//! and always redact secret-shaped values through the journal's scrubber.

use serde_json::Value;

thread_local! {
    static TEST_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only thread-local audit root: events emitted on this thread go here
/// instead of the real user data directory.
pub fn with_test_root<T>(root: &std::path::Path, f: impl FnOnce() -> T) -> T {
    let previous = TEST_ROOT.with(|slot| slot.borrow_mut().replace(root.to_path_buf()));
    struct Restore(Option<std::path::PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_ROOT.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(previous);
    f()
}

fn active_root() -> std::path::PathBuf {
    TEST_ROOT
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(crate::journal::data_root)
}

/// Emit one structured audit event under the active data root.
pub fn emit(kind: &str, fields: Value) {
    emit_at(&active_root(), kind, fields);
}

/// Root-scoped emit so tests never write the real user audit log.
pub fn emit_at(root: &std::path::Path, kind: &str, fields: Value) {
    let payload = crate::journal::redact_secrets(&fields.to_string());
    crate::journal::append_audit_at(root, &format!("{kind} {payload}"));
}

/// Read every parsed event of one kind from a root's audit.log (tests + CLI
/// inspection). Unparseable lines are skipped, never fabricated.
pub fn events_of(root: &std::path::Path, kind: &str) -> Vec<Value> {
    let path = root.join("audit.log");
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let marker = format!(" {kind} ");
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(idx) = line.find(&marker) {
            if let Ok(value) = serde_json::from_str::<Value>(&line[idx + marker.len()..]) {
                out.push(value);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_one_line_json_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        emit_at(dir.path(), "approval/asked", serde_json::json!({"id": "a1", "tool": "run_shell"}));
        emit_at(dir.path(), "approval/decided", serde_json::json!({"id": "a1", "outcome": "allowed-once"}));
        let asked = events_of(dir.path(), "approval/asked");
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0]["id"], "a1");
        assert_eq!(asked[0]["tool"], "run_shell");
        let decided = events_of(dir.path(), "approval/decided");
        assert_eq!(decided[0]["outcome"], "allowed-once");
        // An event kind is matched as a whole token, not a substring.
        assert!(events_of(dir.path(), "approval/ask").is_empty());
    }

    #[test]
    fn secret_shaped_values_are_redacted_before_hitting_disk() {
        let dir = tempfile::tempdir().unwrap();
        emit_at(
            dir.path(),
            "sandbox/execution",
            serde_json::json!({"detail": "api_key=sk-1234567890abcdef"}),
        );
        let text = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
        assert!(!text.contains("sk-1234567890abcdef"), "{text}");
        assert!(text.contains("REDACTED"), "{text}");
    }
}
