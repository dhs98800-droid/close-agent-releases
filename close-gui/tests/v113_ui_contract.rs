//! v1.0.113 UI contract guards that can be checked without a browser.
//!
//! These are intentionally string-level: the real WKWebView acceptance run is
//! still required, but a control that lands in the WRONG pane is a regression
//! the static tree can catch immediately.

use std::fs;

fn html() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/index.html");
    fs::read_to_string(path).expect("web/index.html is readable")
}

/// The max-output-token control is a GLOBAL setting. It must live in the
/// General pane, not inside the add-model sheet: the sheet's save path
/// (`addProfile`) never posts it, so a control there is a dead knob.
#[test]
fn max_output_tokens_lives_in_the_general_pane() {
    let body = html();
    let general = body
        .find("data-pane=\"general\"")
        .expect("general pane exists");
    let safety = body
        .find("data-pane=\"safety\"")
        .expect("safety pane exists");
    let section = &body[general..safety];
    assert!(
        section.contains("id=\"set-max-tokens\""),
        "set-max-tokens must be inside the General pane"
    );
    assert_eq!(
        body.matches("id=\"set-max-tokens\"").count(),
        1,
        "the control must exist exactly once"
    );

    let modal = body.find("id=\"model-modal\"").expect("model modal exists");
    let settings = body.find("id=\"settings-drawer\"").expect("settings drawer exists");
    assert!(
        !body[modal..settings].contains("id=\"set-max-tokens\""),
        "the add-model sheet must not contain the global token budget"
    );
}

/// The add-model sheet is a modal: it must be closable by backdrop and Escape.
/// The backdrop handler is in app.js; Escape is wired at document level.
#[test]
fn model_sheet_is_dismissible() {
    let js = close_gui::server::app_js_source();
    assert!(js.contains("modelModal.addEventListener(\"mousedown\""), "backdrop close missing");
    assert!(js.contains("e.key === \"Escape\" && modelModal"), "Escape close missing");
    assert!(
        js.contains("if (modelModal && !modelModal.classList.contains(\"hidden\")) return;"),
        "the global Escape handler must not close Settings behind the model sheet"
    );
}
