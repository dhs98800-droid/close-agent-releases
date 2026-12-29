//! v5.1.1 — Atelier is the formal GUI mode; the legacy Close mode is retired.
//!
//! Product decision (2026-12-29): the old Close conversation mode is disabled
//! in the GUI and replaced by the self-developed Atelier mode (sidebar entry,
//! new-task menu option and mission workspace). These contracts pin:
//!   * the Atelier entry exists and opens the mission workspace, while every
//!     Close-mode entry point (list tab, new-task option, /api/close/session
//!     creator) is gone from the shipped GUI sources;
//!   * the rail stays dormant when the product page disables the legacy mode;
//!   * viewing a legacy Close conversation never flips the sidebar to the
//!     retired Close list (the reload loop fixed in 5.1.1).
//!
//! The two behaviours are executed for real with `boa_engine`.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one top-level `function name(...) { ... }` out of a shipped file.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped { escaped = false; }
            else if c == b'\\' { escaped = true; }
            else if c == q { quote = None; }
        } else {
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return src[start..=i].to_string(); }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

#[test]
fn atelier_entry_replaces_every_close_mode_entry_point() {
    let html = web("index.html");
    let ia = web("sidebar-ia.js");
    let tools = web("app-tools.js");
    let sessions = web("app-sessions.js");
    let core = web("i18n-core.js");
    let missions = web("close-missions.js");

    // The sidebar entry is Atelier and opens the mission workspace.
    assert!(ia.contains("id: \"atelier\""), "sidebar must expose the Atelier entry");
    assert!(ia.contains("label: \"side.close\""), "entry reuses the side.close label key");
    assert!(ia.contains("CloseMissions.open"), "entry opens the Atelier mission workspace");
    assert!(ia.contains("new-atelier-option"), "new-task menu wires the Atelier option");
    assert!(!ia.contains("/api/close/session"), "GUI must not create legacy Close conversations");
    assert!(!ia.contains("openClose"), "old openClose entry point must be gone");

    // The new-task menu offers Atelier, not Close; the Close list tab is gone.
    assert!(html.contains("id=\"new-atelier-option\""), "Atelier option in the menu");
    assert!(!html.contains("new-close-option"), "old Close option removed");
    assert!(!html.contains("data-kind=\"close\""), "old Close list tab removed");
    assert!(html.contains("data-i18n=\"side.new.close\">Atelier</span>"), "menu label reads Atelier");
    assert!(html.contains("welcome-accent\">Atelier</span>"), "Atelier hero accent");

    // The product page loads the Atelier module which turns the legacy mode off.
    assert!(missions.contains("legacyCloseEnabled: false"), "Atelier module disables legacy Close mode");
    // The list keeps only ordinary chats and never switches to a Close tab.
    assert!(!tools.contains("setKindFilter(want)"), "legacy session must not flip the list (reload loop)");
    assert!(!tools.contains("SidebarIA.openClose"), "no GUI path re-creates a Close conversation");
    assert!(sessions.contains("CloseMissions.open"), "old list opener lands on Atelier");
    assert!(!sessions.contains("SidebarIA.openClose"), "old list opener does not create Close conversations");

    // Every user-visible Close-mode label now says Atelier in both dictionaries.
    for (key, en, zh) in [
        ("side.close", "Atelier", "Atelier"),
        ("side.close.sub", "Local autonomy · missions", "本地自治 · 任务"),
        ("side.new.close", "Atelier", "Atelier"),
        ("side.new.close.sub", "Contracts · proof · ledger", "契约 · 证据 · 账本"),
        ("close.title", "Atelier", "Atelier"),
        ("side.close.new", "New Atelier session", "新建 Atelier 会话"),
    ] {
        let needle_en = format!("\"{key}\": \"{en}\",");
        let needle_zh = format!("\"{key}\": \"{zh}\",");
        assert!(core.contains(&needle_en), "en label missing for {key}: {needle_en}");
        assert!(core.contains(&needle_zh), "zh label missing for {key}: {needle_zh}");
    }
    for stale in [
        "\"side.close\": \"Close list\"",
        "\"side.close.sub\": \"See all Close conversations\"",
        "\"side.new.close\": \"Close\"",
        "\"close.title\": \"Close\"",
    ] {
        assert!(!core.contains(stale), "stale Close-mode label survived: {stale}");
    }
}

#[test]
fn rail_obeys_the_legacy_close_mode_switch() {
    let rail = web("close-rail.js");
    let helper = js_function(&rail, "legacyCloseModeEnabled");
    let script = format!(
        "{helper}\nvar window = {{ CloseAtelierMode: {{ legacyCloseEnabled: false }} }}; var off = legacyCloseModeEnabled(); window = {{}}; var on = legacyCloseModeEnabled(); print(off + \"|\" + on);"
    );
    assert_eq!(common::eval(&script), "false|true", "product page switch off; isolated harness keeps legacy default");
    assert!(rail.contains("legacyCloseModeEnabled() && !!data.close"), "refresh gate must honour the switch");
    assert!(rail.contains("if (!legacyCloseModeEnabled()) { hide(); return; }"), "setSession gate must honour the switch");
}

#[test]
fn viewing_a_legacy_close_session_never_flips_the_list_into_a_reload_loop() {
    let tools = web("app-tools.js");
    let body = js_function(&tools, "afterSessionLoad");
    let script = format!(
        r#"
var sessionLocalQuery = "", sessionSearchQuery = "", currentSessionId = "legacy-1";
var kindFilter = "chat", switches = 0, renders = 0, sessionsCache = [];
var chatTitleEl = {{ textContent: "" }};
function findSession(id) {{ return {{ id: id, kind: "close", title: "Old Close chat" }}; }}
function setKindFilter(k) {{ switches += 1; kindFilter = k; }}
function renderSessions() {{ renders += 1; }}
{body}
afterSessionLoad();
print(switches + "|" + kindFilter + "|" + chatTitleEl.textContent + "|" + renders);
"#
    );
    assert_eq!(
        common::eval(&script),
        "0|chat|Old Close chat|1",
        "a legacy Close session must render the chat list in place, not re-switch kind and reload forever"
    );
}
