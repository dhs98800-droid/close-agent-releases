use super::*;

/// P2-60 same-family: with_parent_ctx must restore PARENT_CTX on unwind.
#[test]
fn p2_60_parent_ctx_bridge_restores_after_panic() {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = with_parent_ctx(ParentContext::default(), || panic!("boom"));
    }));
    assert!(r.is_err());
    assert!(
        PARENT_CTX.with(|s| s.borrow().is_none()),
        "parent context bridge leaked after panic"
    );
}
