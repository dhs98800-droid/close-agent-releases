//! v3.0.3 B-03 — the live tok/s figure appears ONCE per turn.
//!
//! It used to be attached to every assistant bubble (the function mirrors it
//! into each bubble as it streams), so one turn with eight thinking rows printed
//! the same "37.4 tok/s" eight times on one screen. The number belongs to the
//! run, so the run's FIRST bubble carries it and the rest carry nothing.

mod common;

use std::path::Path;

fn app_chat_js() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("app-chat.js"),
    )
    .expect("app-chat.js")
}

/// The one function under test, sliced from the real source.
fn ensure_bubble_fn() -> String {
    let js = app_chat_js();
    let start = js
        .find("function tokRateEnsureBubble(bubble) {")
        .expect("tokRateEnsureBubble must exist");
    let end = js[start..]
        .find("\nfunction tokRateStart(")
        .map(|i| start + i)
        .expect("tokRateStart must follow it");
    js[start..end].to_string()
}

#[test]
fn thirty_bubbles_carry_exactly_one_rate_node() {
    let script = format!(
        r#"
var tokBubbleEls = [];
var tokReceiptOwner = null;
function makeHost() {{
  return {{ children: [], appendChild: function (el) {{ el.parentNode = this; this.children.push(el); }},
           insertBefore: function (el) {{ el.parentNode = this; this.children.push(el); }} }};
}}
var document = {{ createElement: function () {{
  return {{ className: "", textContent: "", parentNode: null,
           setAttribute: function () {{}},
           classList: {{ remove: function () {{}} }} }};
}} }};
var hosts = [];
var bubbles = [];
for (var i = 0; i < 30; i++) {{
  var host = makeHost();
  hosts.push(host);
  bubbles.push({{ _caret: null, _tokRate: null, querySelector: function () {{ return this._host; }}, _host: host }});
}}
for (var j = 0; j < bubbles.length; j++) tokRateEnsureBubble(bubbles[j]);
var nodes = 0;
for (var k = 0; k < hosts.length; k++) nodes += hosts[k].children.length;
print(nodes);
"#
    );
    let src = format!("{}\n{}", ensure_bubble_fn(), script);
    let out = common::eval(&src);
    assert_eq!(
        out, "1",
        "one screen of 30 rows must show the rate once, got {out}"
    );
}

#[test]
fn the_owner_is_reset_with_the_turn() {
    let js = app_chat_js();
    assert!(
        js.contains("var tokReceiptOwner = null;"),
        "the per-turn owner must be declared"
    );
    assert!(
        js.contains("tokReceiptOwner = null;"),
        "a new turn must release the old receipt"
    );
}
