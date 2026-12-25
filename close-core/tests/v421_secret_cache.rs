//! v4.2.1 regression: a newly written key must replace the value the boot
//! prewarm cached. The old cache survived `put`, so the next `load_for_write`
//! resolved the old key and a profile switch verified with it (401) and then
//! re-sealed it over the slot the user had just fixed.

use std::sync::Arc;
use std::time::Duration;

use close_core::secrets::{
    cache_key, cached_key, clear_key_cache, delete_bounded, put, resolve, set_store, MemoryStore,
};

#[test]
fn put_refreshes_the_cached_key_and_delete_evicts_it() {
    set_store(Arc::new(MemoryStore::durable()));
    clear_key_cache();
    // Simulate the prewarm: read the old value, cache it.
    let old_ref = put("profile:test", "old-key-7IdY").unwrap();
    cache_key(&old_ref, "old-key-7IdY");
    assert_eq!(cached_key(&old_ref).as_deref(), Some("old-key-7IdY"));

    // The user saves a new key: the write itself must refresh the cache.
    let new_ref = put("profile:test", "new-key-914e").unwrap();
    assert_eq!(new_ref, old_ref);
    assert_eq!(
        cached_key(&old_ref).as_deref(),
        Some("new-key-914e"),
        "a save must not leave the old key in the process cache"
    );
    assert_eq!(resolve(&old_ref).unwrap(), "new-key-914e");

    // Deleting the slot evicts the cached value as well.
    delete_bounded("profile:test", Duration::from_secs(2)).unwrap();
    assert!(
        cached_key(&old_ref).is_none(),
        "a deleted slot must not stay cached"
    );
    set_store(Arc::new(MemoryStore::new()));
}
