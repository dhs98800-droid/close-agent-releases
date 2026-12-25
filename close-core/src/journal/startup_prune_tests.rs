use super::*;

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_prune_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn pair(root: &Path, task: &str) {
    let j = store_root_at(root).join(task);
    let t = trash_root_at(root).join(task);
    std::fs::create_dir_all(&j).unwrap();
    std::fs::create_dir_all(&t).unwrap();
    std::fs::write(j.join("manifest.json"), b"{}").unwrap();
    std::fs::write(t.join("file.bak"), b"original").unwrap();
}

fn has_pair(root: &Path, task: &str) -> bool {
    store_root_at(root).join(task).is_dir() && trash_root_at(root).join(task).is_dir()
}

fn has_no_pair(root: &Path, task: &str) -> bool {
    !store_root_at(root).join(task).exists() && !trash_root_at(root).join(task).exists()
}

fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(15));
}

#[test]
fn keeps_the_newest_task_of_every_conversation() {
    let r = root("newest");
    pair(&r, "p95-sa-old");
    tick();
    pair(&r, "p95-sa-new");
    tick();
    pair(&r, "p95-sb-only");
    set_task_session("p95-sa-old", "p95-sess-A");
    set_task_session("p95-sa-new", "p95-sess-A");
    set_task_session("p95-sb-only", "p95-sess-B");

    prune_startup_at_with_limits(&r, 64, u64::MAX);

    assert!(
        has_no_pair(&r, "p95-sa-old"),
        "a superseded turn of a conversation is reclaimed"
    );
    assert!(
        has_pair(&r, "p95-sa-new"),
        "the newest turn of that conversation survives"
    );
    assert!(
        has_pair(&r, "p95-sb-only"),
        "another conversation must never lose its rollback (audit BUG-01)"
    );
    let _ = std::fs::remove_dir_all(&r);
}

#[test]
fn removes_whole_pairs_and_never_half_of_one() {
    let r = root("pairs");
    for t in ["p95-v-a", "p95-v-b", "p95-v-c"] {
        pair(&r, t);
        tick();
    }

    // Cap the store at one pair; the other two must go as whole pairs.
    prune_startup_at_with_limits(&r, 1, u64::MAX);

    let mut kept = 0;
    for t in ["p95-v-a", "p95-v-b", "p95-v-c"] {
        let j = store_root_at(&r).join(t).exists();
        let tr = trash_root_at(&r).join(t).exists();
        assert_eq!(
            j, tr,
            "task {t}: half of a pair was deleted (store={j} trash={tr}) — undo would fail"
        );
        if j {
            kept += 1;
        }
    }
    assert_eq!(kept, 1, "the resource valve keeps exactly the cap");
    let _ = std::fs::remove_dir_all(&r);
}

#[test]
fn never_deletes_a_task_with_no_recorded_conversation() {
    let r = root("unrecorded");
    for t in ["p95-u1", "p95-u2", "p95-u3"] {
        pair(&r, t);
        tick();
    }
    prune_startup_at_with_limits(&r, 64, u64::MAX);
    for t in ["p95-u1", "p95-u2", "p95-u3"] {
        assert!(
            has_pair(&r, t),
            "an unrecorded task is its own conversation: uncommitted work must not be auto-deleted"
        );
    }
    let _ = std::fs::remove_dir_all(&r);
}

#[test]
fn the_conversation_mapping_is_persisted_for_the_next_start() {
    let r = root("persist");
    set_task_session("p95-persist-a", "p95-sess-pa");
    set_task_session("p95-persist-b", "p95-sess-pb");
    persist_task_sessions_to(&r);

    let raw = std::fs::read_to_string(session_store_path(&r)).unwrap();
    assert!(
        raw.contains("p95-persist-a") && raw.contains("p95-sess-pa"),
        "A persisted: {raw}"
    );
    assert!(
        raw.contains("p95-persist-b") && raw.contains("p95-sess-pb"),
        "B persisted: {raw}"
    );
    let _ = std::fs::remove_dir_all(&r);
}

#[test]
fn an_empty_store_is_a_no_op() {
    let r = root("empty");
    prune_startup_at_with_limits(&r, 8, 8);
    assert!(
        !session_store_path(&r).exists(),
        "nothing to prune, nothing written"
    );
    let _ = std::fs::remove_dir_all(&r);
}
