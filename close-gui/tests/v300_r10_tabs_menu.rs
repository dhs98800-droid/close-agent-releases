//! v3.0 R10-A2: the + menu has to CLOSE.
//!
//! The model already set `menuOpen = false` when an entry was chosen, and
//! the menu still stayed on screen. The reason was not the flag: the menu is
//! painted into the panel BODY host, and `render()` cleared the strip host and
//! the empty-state host but never that one. So the flag said "closed", the
//! repaint drew no new menu, and the old menu's DOM sat there for ever — with
//! its six entries still clickable.
//!
//! These tests drive the real `ws-tabs.js` under the DOM shim, through the
//! same click/Escape paths the browser fires.

mod common;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn run(body: &str) -> String {
    let dom = web("tests/dom.js");
    let tabs = web("ws-tabs.js");
    let script = format!(
        r#"
var self = {{}};
{dom}
{tt}
var CloseTabs = self.CloseTabs;
var doc = self.CloseTestDom.createDocument();
// Three hosts, exactly like the page: the strip in the header, the empty
// state in its own box, and the panel BODY the + menu is painted into
// (#ws-empty and #ws-body are different nodes — that difference is the bug:
// clearing the empty state never cleared the menu).
var strip = doc.createElement("div");
var empty = doc.createElement("div");
var body = doc.createElement("div");
var model = CloseTabs.create({{ document: doc }});
model.render(strip, empty, body);
function menuCount() {{ return body.querySelectorAll(".ws-addmenu").length; }}
function entryCount() {{ return body.querySelectorAll(".ws-menu-entry").length; }}
function addBtn() {{ return strip.querySelector(".ws-tab-add"); }}
function expanded() {{
  var b = addBtn();
  return b ? b.getAttribute("aria-expanded") : "no-add";
}}
function openMenu() {{
  addBtn().click();
}}
function entry(kind) {{
  var list = body.querySelectorAll(".ws-menu-entry");
  for (var i = 0; i < list.length; i += 1) if (list[i].getAttribute("data-kind") === kind) return list[i];
  return null;
}}
// One tab first, so the strip (and its +) exists.
model.open("browser");
{body}
"#,
        dom = dom,
        tt = tabs,
        body = body
    );
    common::eval(&script)
}

#[test]
fn choosing_an_entry_closes_the_menu_and_the_plus_reports_collapsed() {
    let out = run(r#"
openMenu();
print("open-menu=" + menuCount());
print("open-expanded=" + expanded());
entry("canvas").click();
print("after-menu=" + menuCount());
print("after-entries=" + entryCount());
print("after-expanded=" + expanded());
print("after-tabs=" + model.state().tabs.map(function (t) { return t.kind; }).join(","));
"#);
    assert_eq!(out.lines().next(), Some("open-menu=1"), "the + must open a menu:\n{out}");
    assert!(
        out.lines().nth(1) == Some("open-expanded=true"),
        "the + must report itself expanded while the menu is up:\n{out}"
    );
    assert!(
        out.lines().nth(2) == Some("after-menu=0"),
        "choosing an entry must take .ws-addmenu out of the DOM:\n{out}"
    );
    assert!(
        out.lines().nth(3) == Some("after-entries=0"),
        "no menu entry may survive the choice:\n{out}"
    );
    assert!(
        out.lines().nth(4) == Some("after-expanded=false"),
        "aria-expanded must go back to false — otherwise a screen reader keeps \
         announcing an open menu that is gone:\n{out}"
    );
    assert!(
        out.lines().nth(5) == Some("after-tabs=browser,canvas"),
        "the chosen entry still opens its tab:\n{out}"
    );
}

#[test]
fn a_click_anywhere_outside_the_menu_closes_it() {
    let out = run(r#"
openMenu();
print("open=" + menuCount());
doc.dispatch("click", { target: doc.createElement("div") });
print("after-outside=" + menuCount());
print("expanded=" + expanded());
"#);
    assert_eq!(out.lines().next(), Some("open=1"), "{out}");
    assert!(
        out.lines().nth(1) == Some("after-outside=0"),
        "a click outside the strip and the menu must close it:\n{out}"
    );
    assert!(out.lines().nth(2) == Some("expanded=false"), "{out}");
}

#[test]
fn the_escape_key_closes_it() {
    let out = run(r#"
openMenu();
print("open=" + menuCount());
doc.dispatch("keydown", { key: "Escape" });
print("after-esc=" + menuCount());
print("expanded=" + expanded());
"#);
    assert_eq!(out.lines().next(), Some("open=1"), "{out}");
    assert!(
        out.lines().nth(1) == Some("after-esc=0"),
        "Escape must close the menu — it is the keyboard user's only way out \
         that does not involve clicking something else:\n{out}"
    );
    assert!(out.lines().nth(2) == Some("expanded=false"), "{out}");
}

#[test]
fn a_click_inside_the_menu_does_not_close_it() {
    // The "anywhere else" rule must not eat the menu's own clicks: a click on
    // its padding is not a choice, and closing on it would make the menu feel
    // like it dismisses itself.
    let out = run(r#"
openMenu();
var menu = body.querySelector(".ws-addmenu");
doc.dispatch("click", { target: menu });
print("inside-menu=" + menuCount());
// A real click on an entry (what the browser dispatches): the entry's own
// listener chooses a tab and the menu goes away with it.
entry("browser").click();
print("after-entry=" + menuCount());
print("tabs=" + model.state().tabs.map(function (t) { return t.kind; }).join(","));
"#);
    assert_eq!(
        out.lines().next(),
        Some("inside-menu=1"),
        "a click on the menu's own surface must keep it open:\n{out}"
    );
    assert!(out.lines().nth(1) == Some("after-entry=0"), "{out}");
    assert!(out.lines().nth(2) == Some("tabs=browser,browser"), "{out}");
}
