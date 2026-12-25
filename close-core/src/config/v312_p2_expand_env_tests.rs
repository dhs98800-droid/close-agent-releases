use super::*;

/// v3.1.2 (P2-19): an unset ${VAR} or unclosed placeholder must survive
/// literally instead of being deleted / swallowing the tail of a key or URL.
#[test]
fn p2_19_expand_env_keeps_unset_unclosed_and_plain_dollar_text() {
    let _g = crate::test_support::lock_env();
    std::env::set_var("CLOSE_V312_SET", "value");
    std::env::remove_var("CLOSE_V312_UNSET");
    assert_eq!(expand_env("${CLOSE_V312_SET}").as_deref(), Some("value"));
    assert_eq!(
        expand_env("${CLOSE_V312_UNSET}").as_deref(),
        Some("${CLOSE_V312_UNSET}"),
        "an unset placeholder was deleted"
    );
    assert_eq!(
        expand_env("sk-$CLOSE_V312_UNSET-123").as_deref(),
        Some("sk-$CLOSE_V312_UNSET-123"),
        "a literal $VAR in a key was truncated"
    );
    assert_eq!(
        expand_env("abc${CLOSE_V312_UNSET").as_deref(),
        Some("abc${CLOSE_V312_UNSET"),
        "an unclosed placeholder swallowed the tail"
    );
    assert_eq!(expand_env("$CLOSE_V312_SET/x").as_deref(), Some("value/x"));
    assert_eq!(expand_env("p@ss$1word").as_deref(), Some("p@ss$1word"));
    std::env::remove_var("CLOSE_V312_SET");
}
