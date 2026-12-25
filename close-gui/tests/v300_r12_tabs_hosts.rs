//! v3.0 R12-A: the three tab hosts, nested EXACTLY as the page nests them.
//!
//! The bug a user found on the installed build: closing every tab never got the
//! six cards back. Worse, they were never there to begin with — the panel body
//! is blank from the first paint.
//!
//! Cause: `render()` cleared its menu host to drop a stale + menu, and the real
//! caller passed `#ws-body` as that host. In the page `#ws-empty` lives INSIDE
//! `#ws-body`, and so do the six `.ws-view` sections. Clearing the body removed
//! the empty state's own node — the cards were then drawn into a detached
//! element — and removed every panel view with it.
//!
//! Why the R10 suite stayed green: it built the three hosts as SIBLINGS
//! (`var body = doc.createElement("div")`), so clearing the "menu host" could
//! not hurt the empty state. The fixtures were flatter than the page. These
//! tests build the header/body nesting of `close-gui/web/index.html` instead,
//! which is the only way this class of bug can show up under a DOM shim.

mod common;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Run `body` against the shipped ws-tabs.js, with #ws-tabs / #ws-menu inside a
/// header and #ws-empty inside #ws-body — the page's nesting, node for node.
fn run(body: &str) -> String {
    let dom = web("tests/dom.js");
    let tabs = web("ws-tabs.js");
    let script = r#"
var self = {};
__DOM__
__TABS__
var CloseTabs = self.CloseTabs;
var doc = self.CloseTestDom.createDocument();
// ---------- the real nesting (close-gui/web/index.html:405,412,424) ----------
var head = doc.createElement("header");
head.className = "ws-head";
var strip = doc.createElement("div");
strip.setAttribute("id", "ws-tabs");
var menuLayer = doc.createElement("div");
menuLayer.setAttribute("id", "ws-menu");
head.appendChild(strip);
head.appendChild(menuLayer);
var body = doc.createElement("div");
body.setAttribute("id", "ws-body");
var empty = doc.createElement("div");
empty.setAttribute("id", "ws-empty");
body.appendChild(empty);
for (var i = 0; i < 6; i += 1) {
  var view = doc.createElement("section");
  view.className = "ws-view";
  view.setAttribute("data-ws-view", "v" + i);
  body.appendChild(view);
}
var model = CloseTabs.create({ document: doc });
model.render(strip, empty, menuLayer);

function ancestry(node, want) {
  var n = node;
  while (n) { if (n === want) return true; n = n.parentElement || null; }
  return false;
}
function emptyInBody() { return ancestry(empty, body) ? "yes" : "no"; }
function cards() { return empty.querySelectorAll(".ws-entry").length; }
function views() { return body.querySelectorAll(".ws-view").length; }
function tabs() { return strip.querySelectorAll(".ws-tab").length; }
function bodyKids() { return body.children.length; }
function menuInLayer() { return menuLayer.querySelectorAll(".ws-addmenu").length; }
function menuInBody() { return body.querySelectorAll(".ws-addmenu").length; }
function addBtn() { return strip.querySelector(".ws-tab-add"); }
function openMenu() { addBtn().click(); }
function menuEntry(kind) {
  var list = menuLayer.querySelectorAll(".ws-menu-entry");
  for (var i = 0; i < list.length; i += 1) if (list[i].getAttribute("data-kind") === kind) return list[i];
  return null;
}
function closeTab(i) {
  var btns = strip.querySelectorAll(".ws-tab-x");
  btns[i].click();
}
__BODY__
"#
    .replace("__DOM__", &dom)
    .replace("__TABS__", &tabs)
    .replace("__BODY__", body);
    common::eval(&script)
}

fn line(out: &str, n: usize) -> &str {
    out.lines().nth(n).unwrap_or("<missing>")
}

#[test]
fn the_empty_state_is_drawn_inside_the_body_that_render_never_clears() {
    let out = run(r#"
print("cards=" + cards());
print("empty-in-body=" + emptyInBody());
print("views=" + views());
print("menu-in-layer=" + menuInLayer());
"#);
    assert_eq!(line(&out, 0), "cards=6", "an empty workbench must offer the six cards:\n{out}");
    assert_eq!(
        line(&out, 1),
        "empty-in-body=yes",
        "#ws-empty is a CHILD of #ws-body in index.html; render() must leave that \
         parent alone or the cards are painted into a detached node:\n{out}"
    );
    assert_eq!(
        line(&out, 2),
        "views=6",
        "#ws-body also holds the six .ws-view sections — clearing it deleted the \
         browser, files, terminal, canvas, side-chat and sub-agent panes:\n{out}"
    );
}

#[test]
fn closing_the_last_tab_returns_the_six_cards_with_the_hosts_intact() {
    let out = run(r#"
model.open("browser");
model.open("files");
print("open-tabs=" + tabs());
print("open-cards=" + cards());
print("open-views=" + views());
closeTab(1);
print("one-left=" + tabs());
closeTab(0);
print("closed-tabs=" + tabs());
print("closed-cards=" + cards());
print("closed-empty-in-body=" + emptyInBody());
print("closed-views=" + views());
print("closed-body-kids=" + bodyKids());
"#);
    assert_eq!(line(&out, 0), "open-tabs=2", "{out}");
    assert_eq!(line(&out, 1), "open-cards=0", "the cards go away with the first tab:\n{out}");
    assert_eq!(line(&out, 4), "closed-tabs=0", "{out}");
    assert_eq!(
        line(&out, 5),
        "closed-cards=6",
        "closing the last tab must land on the six cards — this is the reported bug:\n{out}"
    );
    assert_eq!(
        line(&out, 6),
        "closed-empty-in-body=yes",
        "the cards must be in the document, not inside a detached host:\n{out}"
    );
    assert_eq!(line(&out, 7), "closed-views=6", "{out}");
    assert_eq!(
        line(&out, 8),
        "closed-body-kids=7",
        "#ws-body must still be exactly #ws-empty + the six views:\n{out}"
    );
}

#[test]
fn the_plus_menu_is_painted_into_its_own_layer_and_leaves_the_body_alone() {
    let out = run(r#"
model.open("browser");
openMenu();
print("menu-in-layer=" + menuInLayer());
print("menu-in-body=" + menuInBody());
print("empty-in-body=" + emptyInBody());
menuEntry("terminal").click();
print("after-menu-in-layer=" + menuInLayer());
print("after-tabs=" + tabs());
print("after-cards=" + cards());
"#);
    assert_eq!(line(&out, 0), "menu-in-layer=1", "the + menu must live in #ws-menu:\n{out}");
    assert_eq!(
        line(&out, 1),
        "menu-in-body=0",
        "#ws-body is the panels' container — the menu must not be painted into it:\n{out}"
    );
    assert_eq!(line(&out, 2), "empty-in-body=yes", "{out}");
    assert_eq!(line(&out, 3), "after-menu-in-layer=0", "{out}");
    assert_eq!(line(&out, 4), "after-tabs=2", "{out}");
}

#[test]
fn a_host_that_contains_the_empty_state_is_refused_even_if_a_caller_passes_it() {
    // The old wiring, deliberately: menu host = the panel body. The guard must
    // refuse to clear a host that holds #ws-empty, so the worst outcome is a
    // stale menu — never a deleted panel body.
    let out = run(r#"
var wrong = CloseTabs.create({ document: doc });
wrong.render(strip, empty, body);
wrong.open("browser");
print("cards=" + cards());
print("empty-in-body=" + emptyInBody());
print("views=" + views());
print("body-kids=" + bodyKids());
"#);
    assert_eq!(
        line(&out, 1),
        "empty-in-body=yes",
        "clearing #ws-body detaches #ws-empty; the guard exists so no caller can \
         do it again:\n{out}"
    );
    assert_eq!(
        line(&out, 3),
        "body-kids=7",
        "#ws-body must keep #ws-empty + the six views whatever host a caller passes:\n{out}"
    );
}

#[test]
fn the_page_wires_the_menu_layer_and_the_empty_state_to_the_right_hosts() {
    // The DOM tests above prove the model is right. This one pins the CALLER:
    // the defect was a single argument in workspace.js, and a shim test with
    // perfect fixtures would still have passed it.
    let page = web("index.html");
    let tabs_at = page.find("id=\"ws-tabs\"").expect("index.html lost #ws-tabs");
    let menu_at = page.find("id=\"ws-menu\"").expect("index.html has no #ws-menu layer");
    let body_at = page.find("id=\"ws-body\"").expect("index.html lost #ws-body");
    let empty_at = page.find("id=\"ws-empty\"").expect("index.html lost #ws-empty");
    assert!(
        tabs_at < menu_at && menu_at < body_at,
        "the menu layer must sit after the strip and before the body"
    );
    assert!(
        body_at < empty_at,
        "#ws-empty belongs INSIDE #ws-body — that nesting is what made clearing \
         the body destructive"
    );

    let js = web("workspace.js");
    assert!(
        js.contains("TABS.render(host, $(\"ws-empty\"), $(\"ws-menu\"))"),
        "workspace.js must pass the menu LAYER, not #ws-body"
    );
    assert!(
        !js.contains("TABS.render(host, $(\"ws-empty\"), $(\"ws-body\"))"),
        "workspace.js still passes #ws-body as the menu host"
    );
}
