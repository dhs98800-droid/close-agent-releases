//! v5.3.1 gate: the product ships one built-in language (English) and exposes
//! a public dictionary interface so a user can replace it.
//!
//! The suite pins five contracts:
//!
//!   1. registry: the locale manifest declares exactly one built-in locale,
//!      `en`, and the repository ships no built-in locale overlay;
//!   2. catalogue: the English GUI catalogue is plain ASCII, a schema-v1
//!      dictionary with non-empty values and balanced `{placeholder}` pairs;
//!   3. coverage: every `data-i18n*` attribute of the page resolves in the
//!      English catalogue, so no element can fall back to a raw key;
//!   4. client: the web client has no locale registry and no second built-in
//!      dictionary - it takes its strings from the bootstrap endpoint;
//!   5. server: the server serves the English catalogue and exposes the
//!      dictionary endpoints (status, bootstrap, export, import, activate,
//!      reset).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate lives under repo root")
        .to_path_buf()
}

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn manifest() -> serde_json::Value {
    serde_json::from_str(include_str!("../i18n.manifest.json")).expect("i18n.manifest.json is valid JSON")
}

fn english_dictionary() -> BTreeMap<String, String> {
    let raw = include_str!("../web/lang/en.json");
    let parsed: serde_json::Value =
        serde_json::from_str(raw).expect("the English dictionary is valid JSON");
    assert_eq!(parsed["schema"], 1, "the built-in dictionary is schema v1");
    assert_eq!(parsed["locale"], "en");
    assert_eq!(parsed["fallback"], "en");
    let strings = parsed["strings"]
        .as_object()
        .expect("the dictionary carries a strings object");
    strings
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str()
                    .expect("every dictionary value is a string")
                    .to_string(),
            )
        })
        .collect()
}

fn has_non_latin(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3040..=0x30FF).contains(&u)      // kana
            || (0x3400..=0x4DBF).contains(&u) // CJK extension A
            || (0x4E00..=0x9FFF).contains(&u) // CJK unified ideographs
            || (0xAC00..=0xD7AF).contains(&u) // hangul syllables
            || (0xF900..=0xFAFF).contains(&u) // CJK compatibility ideographs
            || (0xFF00..=0xFFEF).contains(&u) // full-width forms
    })
}

#[test]
fn the_manifest_declares_only_the_built_in_english_locale() {
    let m = manifest();
    let codes: Vec<String> = m["locales"]
        .as_array()
        .expect("the manifest lists locales")
        .iter()
        .map(|l| l["code"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        codes,
        vec!["en".to_string()],
        "the product ships exactly one built-in language"
    );
    assert_eq!(m["fallback"], "en");
    assert_eq!(m["built_in_locales"][0], "en");
    assert_eq!(m["locales"][0]["file"], "lang/en.json");
}

#[test]
fn no_built_in_locale_overlay_is_shipped() {
    let web_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let overlays: Vec<String> = std::fs::read_dir(&web_dir)
        .expect("the web directory exists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("i18n-") && name.ends_with(".js"))
        .collect();
    assert!(
        overlays.is_empty(),
        "a built-in locale overlay came back: {overlays:?}"
    );
}

#[test]
fn the_english_catalogue_is_ascii_complete_and_balanced() {
    let raw = include_str!("../web/lang/en.json");
    assert!(
        raw.is_ascii(),
        "the built-in English catalogue must be plain ASCII so it can be read everywhere"
    );
    let dict = english_dictionary();
    assert!(
        dict.len() > 1000,
        "the English catalogue shrank to {} keys",
        dict.len()
    );
    for (key, value) in &dict {
        assert!(!key.trim().is_empty(), "empty key in the catalogue");
        assert!(!value.trim().is_empty(), "{key} has no English text");
        assert!(
            !has_non_latin(value),
            "{key} leaked a non-English script: {value:?}"
        );
        assert_eq!(
            value.matches('{').count(),
            value.matches('}').count(),
            "unbalanced placeholders in {key}: {value:?}"
        );
    }
    for key in ["app.title", "i18n.current", "i18n.export", "i18n.import", "i18n.reset"] {
        assert!(dict.contains_key(key), "the catalogue is missing {key}");
    }
}

#[test]
fn every_data_i18n_attribute_of_the_page_resolves_in_the_english_catalogue() {
    let dict = english_dictionary();
    let html = web("index.html");
    let mut checked = 0usize;
    let mut rest = html.as_str();
    while let Some(at) = rest.find("data-i18n") {
        let tail = &rest[at..];
        let end = match tail.find('>') {
            Some(e) => e,
            None => break,
        };
        let tag = &tail[..end];
        if let Some(open) = tag.find('"') {
            let after = &tag[open + 1..];
            if let Some(close) = after.find('"') {
                let key = &after[..close];
                if !key.is_empty() {
                    checked += 1;
                    assert!(
                        dict.contains_key(key),
                        "the page asks for {key} but the English catalogue has no such key"
                    );
                }
            }
        }
        rest = &tail[end..];
    }
    assert!(
        checked > 300,
        "the coverage scan only found {checked} data-i18n attributes; the scan is broken"
    );
}

#[test]
fn the_web_client_has_no_locale_registry_and_no_second_dictionary() {
    let core = web("app-core.js");
    assert!(
        !core.contains("UI_LANGS"),
        "the client still carries a built-in locale registry"
    );
    assert!(
        !core.contains("i18n-core.js") && !core.contains("i18n-switch.js"),
        "the client still points at the removed locale assets"
    );
    // The client keeps exactly one dictionary slot and fills it from the
    // bootstrap endpoint.
    assert!(
        core.contains("applyI18nBootstrap"),
        "the client no longer takes its strings from the dictionary endpoint"
    );
    assert!(
        core.contains("\"en\""),
        "the client must keep the English locale code"
    );
}

#[test]
fn the_server_serves_the_english_catalogue_and_the_dictionary_endpoints() {
    let server = include_str!("../src/server.rs");
    assert!(
        server.contains("include_str!(\"../web/lang/en.json\")"),
        "the server does not serve the English catalogue"
    );
    let routing = include_str!("../src/server/routing.rs");
    for route in [
        "/api/i18n/status",
        "/api/i18n/bootstrap",
        "/api/i18n/export",
        "/api/i18n/import",
        "/api/i18n/activate",
        "/api/i18n/reset",
    ] {
        assert!(routing.contains(route), "the route {route} is missing");
    }
}

#[test]
fn the_dictionary_endpoints_are_backed_by_the_shared_store() {
    let handlers = include_str!("../src/server/i18n.rs");
    for call in [
        "close_core::i18n::effective",
        "close_core::i18n::status",
        "close_core::i18n::import_json",
        "close_core::i18n::activate",
        "close_core::i18n::reset",
    ] {
        assert!(
            handlers.contains(call),
            "the GUI does not use the shared dictionary store ({call})"
        );
    }
    // The merge is a fallback merge: the English catalogue is the base and the
    // user dictionary only adds to it.
    let core = include_str!("../../close-core/src/i18n.rs");
    assert!(
        core.contains("pub fn overlay"),
        "the shared store lost the dictionary merge"
    );
    assert!(
        core.contains("pub const SCHEMA_VERSION: u32 = 1;"),
        "the shared store lost its schema version"
    );
}

#[test]
fn the_placeholder_names_of_the_catalogue_are_unique_per_key() {
    let dict = english_dictionary();
    for (key, value) in &dict {
        // A value may be a JSON document (an example configuration); its braces
        // are payload, not placeholders.
        let trimmed = value.trim_start();
        if trimmed.starts_with('{') && serde_json::from_str::<serde_json::Value>(value).is_ok() {
            continue;
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut rest = value.as_str();
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            let name = &after[..close];
            if !name.is_empty() {
                assert!(
                    name.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                    "{key} uses a placeholder name that is not a plain word: {name}"
                );
                assert!(
                    seen.insert(name.to_string()),
                    "{key} repeats the placeholder {name}"
                );
            }
            rest = &after[close + 1..];
        }
    }
}

/// v5.3.1 single-language contract (replaces the old multi-locale registry
/// test): the manifest declares one locale, the page loads no locale overlay,
/// every <script src> of index.html is registered in EMBEDDED_ASSETS and can
/// be fetched anonymously, the English catalogue is plain ASCII JSON, and the
/// boot guard has no language branch or escaped non-Latin text.
#[tokio::test]
async fn single_language_registry_and_page_scripts_are_consistent() {
    // 1. Registry: exactly one built-in locale.
    let m = manifest();
    let codes: Vec<String> = m["locales"]
        .as_array()
        .expect("locales")
        .iter()
        .map(|l| l["code"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(codes, vec!["en".to_string()], "exactly one built-in locale");
    assert_eq!(
        m["built_in_locales"].as_array().expect("built_in_locales").len(),
        1,
        "built_in_locales lists only English"
    );

    // 2. Every <script src> in index.html; no built-in locale overlay.
    let html = web("index.html");
    let mut scripts: Vec<String> = Vec::new();
    let mut rest = html.as_str();
    while let Some(at) = rest.find("<script") {
        let tail = &rest[at..];
        let Some(tag_end) = tail.find('>') else { break };
        let tag = &tail[..tag_end];
        if let Some(so) = tag.find("src=\"") {
            let after = &tag[so + 5..];
            if let Some(e) = after.find('"') {
                scripts.push(after[..e].to_string());
            }
        }
        rest = &tail[tag_end + 1..];
    }
    assert!(scripts.len() > 20, "the page script scan found only {}", scripts.len());
    for src in &scripts {
        assert!(
            !src.starts_with("i18n-"),
            "built-in locale overlay came back: {src}"
        );
    }
    assert!(!html.contains("i18n-core.js") && !html.contains("i18n-switch.js"));

    // 3. Every script is registered in EMBEDDED_ASSETS.
    let server = include_str!("../src/server.rs");
    for src in &scripts {
        let path = format!("/{src}");
        assert!(
            server.contains(&format!("path: \"{path}\"")),
            "index.html loads {src} but EMBEDDED_ASSETS has no entry for {path}"
        );
    }

    // 4. Every script loads anonymously through the real router.
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().expect("temporary single-language test dir");
    let db = close_gui::db::Db::open_at(&dir.path().join("single-lang.db")).expect("test DB");
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "single-lang-token".to_string(),
    ));
    let app = router(state);
    for src in &scripts {
        let uri = format!("/{src}");
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{uri} must load without an API token (registered in EMBEDDED_ASSETS and exempt from auth)"
        );
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.starts_with("application/javascript"),
            "{uri} has wrong Content-Type: {content_type}"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(!body.is_empty(), "{uri} must not be empty");
    }

    // 5. The English catalogue is plain ASCII JSON with the schema fields.
    let raw = include_str!("../web/lang/en.json");
    assert!(raw.is_ascii(), "en.json must be plain ASCII");
    let parsed: serde_json::Value = serde_json::from_str(raw).expect("en.json parses");
    assert_eq!(parsed["schema"], 1);
    assert_eq!(parsed["locale"], "en");

    // 6. The boot guard speaks fixed English: no isZh(), no escaped non-Latin.
    let guard = web("boot-guard.js");
    assert!(!guard.contains("isZh"), "boot-guard.js must not branch on language");
    assert!(!guard.contains("navigator.language"), "boot-guard.js must not read the browser locale");
    assert!(!guard.contains("\\u"), "boot-guard.js must carry no unicode escapes");
    assert!(guard.contains("UI failed to load (details in the console)"));
    assert!(guard.contains("Startup timed out: app.js did not finish initialising within "));
}
