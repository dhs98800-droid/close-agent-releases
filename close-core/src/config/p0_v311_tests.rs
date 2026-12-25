use super::*;
use std::sync::Arc;

#[test]
fn seal_slot_failure_clears_a_stale_reference_so_toml_stays_valid() {
    let _guard = crate::secrets::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::secrets::set_store(Arc::new(crate::secrets::MemoryStore::new()));
    let mut key = "sk-new-plaintext".to_string();
    let mut slot = Some("keyring:model".to_string());
    let mut warnings = Vec::new();
    Config::seal_slot("model", &mut key, &mut slot, &mut warnings);
    assert_eq!(
        key, "sk-new-plaintext",
        "plaintext stays when sealing fails"
    );
    assert!(
        slot.is_none(),
        "a stale api_key_ref must be cleared on failure"
    );
    assert!(!warnings.is_empty(), "the caller is told why");
    crate::secrets::set_store(Arc::new(crate::secrets::MemoryStore::durable()));
}
