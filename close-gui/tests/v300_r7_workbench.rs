//! v3.0 R7-B: the workbench as a browser — empty state, tabs, plus, close,
//! persistence — driven through the REAL ws-tabs.js against the DOM shim.
//!
//! These are the §C1 / §C2 / §C3 assertions as code, not a screenshot: the
//! module is loaded unchanged, a document is created, and the same click
//! handlers the browser fires are dispatched here.

mod common;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Boot the shim + the tab model, then run `body` with the model in scope.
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
// v3.0 R12-A: the three hosts, nested exactly like close-gui/web/index.html —
// #ws-tabs and #ws-menu in the header, #ws-empty INSIDE #ws-body. The flat
// fixture this used to build ("strip" + "body") was why the shipped bug —
// clearing the body deleted the empty state — could not be seen here.
var strip = doc.createElement("div");
var menu = doc.createElement("div");
var body = doc.createElement("div");
var empty = doc.createElement("div");
body.appendChild(empty);
// A store that keeps the snapshot in memory: persistence is what is being
// tested, not the HTTP layer (that one has its own route test).
var saved = null;
var model = CloseTabs.create({{ document: doc, store: {{ load: function (cb) {{ cb(saved); }}, save: function (s) {{ saved = s; }} }} }});
model.render(strip, empty, menu);
function entries() {{ return empty.querySelectorAll(".ws-entry").length; }}
function tabCount() {{ return strip.querySelectorAll(".ws-tab").length; }}
function byKind(kind) {{
  var list = empty.querySelectorAll(".ws-entry");
  for (var i = 0; i < list.length; i += 1) if (list[i].getAttribute("data-kind") === kind) return list[i];
  return null;
}}
{body}
"#,
        dom = dom,
        tt = tabs,
        body = body
    );
    common::eval(&script)
}

#[test]
fn an_empty_workbench_offers_six_entries_and_one_click_opens_one_tab() {
    let out = run(r#"
print("entries=" + entries());
byKind("browser").click();
print("tabs=" + tabCount());
print("kinds=" + model.state().tabs.map(function (t) { return t.kind; }).join(","));
print("add=" + (strip.querySelector(".ws-tab-add") ? "yes" : "no"));
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "entries=6", "the empty state is the six cards");
    assert_eq!(lines[1], "tabs=1", "one click opens exactly one tab");
    assert_eq!(lines[2], "kinds=browser", "and it is the one that was clicked");
    assert_eq!(lines[3], "add=yes", "the strip carries a + at its end");
}

#[test]
fn a_second_tab_opens_from_the_plus_and_closing_walks_back_to_empty() {
    let out = run(r#"
byKind("browser").click();
strip.querySelector(".ws-tab-add").click();
// The shim matches one simple selector at a time (no descendant combinators),
// so the menu's own class is the handle here — the page uses the same nodes.
print("menu=" + menu.querySelectorAll(".ws-menu-entry").length);
var menuEntries = menu.querySelectorAll(".ws-menu-entry");
for (var i = 0; i < menuEntries.length; i += 1) if (menuEntries[i].getAttribute("data-kind") === "canvas") menuEntries[i].click();
print("tabs=" + tabCount());
print("same-kind-twice=" + (model.open("browser").kind + "," + tabCount()));
// close one, then the rest
var x = strip.querySelector(".ws-tab-x");
x.click();
print("after-one-close=" + tabCount());
model.closeAll();
print("after-all=" + tabCount());
print("empty-again=" + entries());
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "menu=6", "the + offers the same six entries");
    assert_eq!(lines[1], "tabs=2", "picking one from the + makes the second tab: {lines:?}");
    assert_eq!(lines[2], "same-kind-twice=browser,3", "two browsers may be open at once");
    assert_eq!(lines[3], "after-one-close=2");
    assert_eq!(lines[4], "after-all=0");
    assert_eq!(lines[5], "empty-again=6", "closing the last tab returns to the empty state");
}

/// §C3: the SET and the ACTIVE tab survive a reload. `saved` is the store, so a
/// second model built from it is exactly what a restarted app reads.
#[test]
fn the_tab_set_and_the_active_tab_come_back_after_a_restart() {
    let out = run(r#"
byKind("files").click();
model.open("terminal");
model.open("canvas");
model.activate(model.state().tabs[0].id);
// per-tab state must come back too (a browser remembers its address)
model.patch(model.state().tabs[2].id, { url: "https://example.com/a", scrollTop: 120 }, true);
var before = model.state();
print("before=" + before.tabs.map(function (t) { return t.kind; }).join(",") + "/" + (before.active === before.tabs[0].id ? "first" : "other"));
print("saved=" + (saved && saved.tabs ? saved.tabs.length : -1));
// restart: a NEW model reading the SAME store
var reborn = CloseTabs.create({ document: doc, store: { load: function (cb) { cb(saved); }, save: function (s) { saved = s; } } });
reborn.load(function () {});
var after = reborn.state();
print("after=" + after.tabs.map(function (t) { return t.kind; }).join(","));
print("active=" + (after.active === after.tabs[0].id ? "first" : "other"));
print("url=" + after.tabs[2].state.url);
print("scroll=" + after.tabs[2].state.scrollTop);
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "before=files,terminal,canvas/first");
    assert_eq!(lines[1], "saved=3", "every change is written to the store");
    assert_eq!(lines[2], "after=files,terminal,canvas", "the set survives a restart");
    assert_eq!(lines[3], "active=first", "and so does the active tab");
    assert_eq!(lines[4], "url=https://example.com/a", "a tab keeps its own address");
    assert_eq!(lines[5], "scroll=120", "and its own scroll position");
}

/// A persisted blob is user-writable, so it is validated on the way in: an
/// unknown kind or a tab without an id must not become a broken tab.
#[test]
fn an_untrusted_saved_blob_cannot_create_a_broken_tab() {
    let out = run(r#"
model.hydrate({ tabs: [
  { id: "a", kind: "browser", state: {} },
  { id: "b", kind: "not-a-panel", state: {} },
  { kind: "files" },
  { id: "c", kind: "files", state: 7 }
], active: "missing" });
var st = model.state();
print("tabs=" + st.tabs.map(function (t) { return t.kind; }).join(","));
print("active-ok=" + (st.active === "a" ? "first" : "bad"));
print("state-type=" + (typeof st.tabs[1].state));
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "tabs=browser,files", "only the two valid tabs survive");
    assert_eq!(lines[1], "active-ok=first", "a missing active tab falls back to the first");
    assert_eq!(lines[2], "state-type=object", "a non-object state becomes an empty one");
}

/// The review pane's numbers come from a real line diff, never from the file
/// size or a guess.
#[test]
fn the_review_counts_are_the_real_diff() {
    let js = web("review.js");
    let script = format!(
        r#"
var self = {{}};
{js}
var d = self.CloseReview.lineDiff("a\nb\nc\n", "a\nB\nc\nd\n");
print(d.adds + "/" + d.dels);
var same = self.CloseReview.lineDiff("x", "x");
print(same.adds + "/" + same.dels + "/" + same.rows.length);
"#,
        js = js
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "2/1", "b→B is one removed and one added, plus d added");
    assert_eq!(lines[1], "0/0/1", "an unchanged file has no added or removed lines");
}

/// The review pane is wired to the index that already exists, and it renders
/// added/removed rows with the diff colours.
#[test]
fn the_review_reads_the_deliverables_index() {
    let js = web("review.js");
    assert!(js.contains("/api/deliverables?session="), "the index is the deliverables API");
    assert!(js.contains("review-line "), "each diff row carries its kind");
    assert!(js.contains("\"add\"") && js.contains("\"del\""), "added and removed rows are distinguished");
    assert!(js.contains("backup_path"), "the diff compares against the journal's backup");
    let css = web("workspace.css");
    assert!(css.contains(".review-line.add"), "green add rows must exist");
    assert!(css.contains(".review-line.del"), "red delete rows must exist");
}
