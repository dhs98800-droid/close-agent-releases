//! `categorize_session` — P35: allow the model to tag the current conversation
//! with a category for sidebar filtering. Also provides auto-categorization
//! based on title/content keywords.

use crate::categorize::{categorize_session as auto_categorize, Category};
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use std::collections::HashMap;
use std::sync::{Mutex, LazyLock};

/// Process-wide session→category mapping, keyed by session id.
static SESSION_CATEGORIES: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Get the stored category for a session (returns label string).
pub fn get_category(session_id: &str) -> String {
    hydrate();
    let guard = SESSION_CATEGORIES.lock().unwrap_or_else(|p| p.into_inner());
    guard.get(session_id).cloned().unwrap_or_else(|| "Other".to_string())
}

/// Set the category for a session (process-local).
///
/// Prefer [`set_category_persisted`] from the tool: this one cannot report a
/// failed write.
pub fn set_category(session_id: &str, category: &str) {
    let mut guard = SESSION_CATEGORIES.lock().unwrap_or_else(|p| p.into_inner());
    guard.insert(session_id.to_string(), category.to_string());
}

/// Where the labels live between launches (T-P2-62).
fn store_path() -> std::path::PathBuf {
    crate::paths::data_root().join("session_categories.json")
}

/// Read the on-disk labels into the map ONCE per process.
///
/// T-P2-62: the map was process memory only, so every launch lost every label
/// and the sidebar filter had nothing to read after a restart.
fn hydrate() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(bytes) = std::fs::read(store_path()) else {
            return;
        };
        let Ok(saved) = serde_json::from_slice::<HashMap<String, String>>(&bytes) else {
            tracing::warn!("categorize_session: the saved label file is unreadable; starting empty");
            return;
        };
        let mut guard = SESSION_CATEGORIES.lock().unwrap_or_else(|p| p.into_inner());
        for (k, v) in saved {
            guard.entry(k).or_insert(v);
        }
    });
}

/// Set the label AND write the whole map to disk, reporting a write failure.
pub fn set_category_persisted(session_id: &str, category: &str) -> std::io::Result<()> {
    hydrate();
    // P2-86: serialise AND write while still holding the map lock. Cloning the
    // map and writing outside the lock let two concurrent saves overwrite each
    // other with stale snapshots (one session's label vanished from disk).
    let mut guard = SESSION_CATEGORIES.lock().unwrap_or_else(|p| p.into_inner());
    guard.insert(session_id.to_string(), category.to_string());
    let path = store_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(&*guard)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    std::fs::write(&path, json)
}

/// Auto-categorize a session and store the result.
pub fn auto_categorize_session(session_id: &str, title: &str, content_preview: Option<&str>) -> String {
    let cat = auto_categorize(title, content_preview);
    let label = cat.label().to_string();
    set_category(session_id, &label);
    label
}

pub fn description() -> String {
    "Tag the current conversation with a category for sidebar organization. \
     Categories: Code, Doc, Debug, Design, Data, Other. \
     Call this early in the conversation when you can determine the topic. \
     You can also call it later if the topic changes."
        .to_string()
}

pub struct CategorizeSessionTool;

impl Tool for CategorizeSessionTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "categorize_session".into(),
            description: description(),
            parameters: crate::tool::object_schema(
                vec!["session_id", "category"],
                serde_json::json!({
                    "session_id": {
                        "type": "string",
                        "description": "The current session/task id."
                    },
                    "category": {
                        "type": "string",
                        "enum": ["Code", "Doc", "Debug", "Design", "Data", "Other"],
                        "description": "The category that best describes this conversation."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let category = args.get("category").and_then(|v| v.as_str()).unwrap_or("Other").to_string();

        if session_id.is_empty() {
            // T-P2-61: this was `Ok(ToolOutput::from("error: ..."))` — the tool
            // result was a SUCCESS whose text happened to start with "error:",
            // so the loop, the transcript and any telemetry counted a failed
            // call as a successful one.
            return Err(anyhow::anyhow!(
                "categorize_session: session_id must not be empty — pass the current session/task id"
            ));
        }

        // Validate category
        let valid = Category::all().iter().any(|c| c.label() == category);
        let category = if valid { category } else { "Other".to_string() };

        set_category(&session_id, &category);
        // T-P2-62: the label lived only in this process, so it vanished on the
        // next launch and the sidebar filter had nothing to read. It is also
        // written to the session store (best effort: the in-process copy stays
        // the source of truth for this run, and a failed write is reported
        // rather than hidden).
        let persisted = set_category_persisted(&session_id, &category);
        match persisted {
            Ok(()) => Ok(ToolOutput::from(format!(
                "Categorized the current conversation as: {category}"
            ))),
            Err(e) => Ok(ToolOutput::from(format!(
                "Categorized the current conversation as: {category}\nWARNING: the label could not be saved ({e}), so it will be lost when the app restarts; the in-process label is set for this run."
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_categorizes_code() {
        let cat = auto_categorize_session("s1", "\u{4fee}\u{590d}\u{51fd}\u{6570}\u{7f16}\u{8bd1}\u{9519}\u{8bef}", None);
        assert_eq!(cat, "Code");
        assert_eq!(get_category("s1"), "Code");
    }

    #[test]
    fn manual_categorize() {
        let tool = CategorizeSessionTool;
        let args = serde_json::json!({
            "session_id": "s2",
            "category": "Debug"
        });
        tool.run(args).unwrap();
        assert_eq!(get_category("s2"), "Debug");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-86 (deterministic): the save must hold the map lock THROUGH the disk
    /// write, otherwise a concurrent writer can replace the file with a stale
    /// snapshot. Point the store at a FIFO so the write blocks; while blocked,
    /// the lock must still be held.
    #[cfg(unix)]
    #[test]
    fn p2_86_persisted_save_holds_the_map_lock_through_the_disk_write() {
        let _g = crate::test_support::lock_env();
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_DATA_DIR").ok();
        std::env::set_var("CLOSE_CODE_DATA_DIR", tmp.path());
        // Make sure hydrate() has already run once (it reads without the lock).
        let _ = get_category("p2c-warmup");
        let path = store_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        let _ = std::fs::remove_file(&path);
        let st = std::process::Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(st.success(), "mkfifo failed");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            tx.send(()).unwrap();
            let _ = set_category_persisted("p2c-fifo", "Code");
        });
        rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let lock_held = match super::SESSION_CATEGORIES.try_lock() {
            Ok(g) => {
                drop(g);
                false
            }
            Err(_) => true,
        };
        // Unblock the writer: a reader lets the blocked FIFO open proceed.
        if let Ok(mut reader) = std::fs::File::open(&path) {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
        }
        let _ = handle.join();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        assert!(
            lock_held,
            "the map lock was released BEFORE the disk write finished: a concurrent save can overwrite it with a stale snapshot"
        );
    }

    /// P2-86: the whole map was cloned under the lock and written outside it,
    /// so two concurrent saves could overwrite each other with stale snapshots.
    #[test]
    fn p2_86_concurrent_label_saves_do_not_lose_updates() {
        let _g = crate::test_support::lock_env();
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_DATA_DIR").ok();
        std::env::set_var("CLOSE_CODE_DATA_DIR", tmp.path());
        // Widen the write window so an unlocked snapshot would be stale often.
        for i in 0..2000 {
            set_category(&format!("p2c-seed-{i}"), "Code");
        }
        const THREADS: usize = 32;
        const ROUNDS: usize = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::new();
        for t in 0..THREADS {
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..ROUNDS {
                    // Release all writers together each round; more threads than
                    // cores forces preemption between snapshot and write so an
                    // unlocked write really does overwrite a newer snapshot.
                    b.wait();
                    set_category_persisted(&format!("p2c-t{t}-{i}"), "Code").unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let bytes = std::fs::read(store_path()).unwrap();
        let map: HashMap<String, String> = serde_json::from_slice(&bytes).unwrap();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        for t in 0..THREADS {
            for i in 0..ROUNDS {
                let k = format!("p2c-t{t}-{i}");
                assert!(map.contains_key(&k), "concurrent save lost label {k}");
            }
        }
    }
}
