//! v3.0.6 — automatic updates are ON out of the box, and the signature gate
//! has no off switch.
//!
//! Everything here is offline. `Nothing` panics if a request is ever attempted
//! (that is how "switched off means no traffic" is proven), `Canned` is a
//! URL -> bytes map. No test downloads a real package: the refusal tests stop
//! before the asset URL is touched, which is exactly the property they assert.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::config::Config;
use close_core::update::*;
use ed25519_dalek::Signer;

// ---------------------------------------------------------------------------
// transports
// ---------------------------------------------------------------------------

/// A network that must never be used.
struct Nothing;

impl Transport for Nothing {
    fn fetch(&self, url: &str, _etag: Option<&str>) -> Result<Fetched> {
        panic!("no check should have been attempted, but {url} was fetched")
    }
    fn stream(&self, url: &str, _sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<()> {
        panic!("no download should have been attempted, but {url} was streamed")
    }
}

/// A URL -> bytes map. Unknown URLs answer 404 (fetch) / an error (stream).
struct Canned {
    files: parking_lot::Mutex<BTreeMap<String, Vec<u8>>>,
    hits: AtomicUsize,
}

impl Canned {
    fn new(url: &str, body: String) -> Arc<Self> {
        let mut files = BTreeMap::new();
        files.insert(url.to_string(), body.into_bytes());
        Arc::new(Self {
            files: parking_lot::Mutex::new(files),
            hits: AtomicUsize::new(0),
        })
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Transport for Canned {
    fn fetch(&self, url: &str, _etag: Option<&str>) -> Result<Fetched> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        match self.files.lock().get(url) {
            Some(body) => Ok(Fetched { status: 200, etag: None, body: body.clone() }),
            None => Ok(Fetched { status: 404, etag: None, body: Vec::new() }),
        }
    }
    fn stream(&self, url: &str, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<()> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let body = self
            .files
            .lock()
            .get(url)
            .cloned()
            .ok_or_else(|| UpdateError::Network(format!("{url}: not in the fixture")))?;
        sink(&body);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// signed releases
// ---------------------------------------------------------------------------

fn key(seed: u8) -> ed25519_dalek::SigningKey {
    let mut bytes = [7u8; 32];
    bytes[0] = seed;
    ed25519_dalek::SigningKey::from_bytes(&bytes)
}

fn pubkey_hex(k: &ed25519_dalek::SigningKey) -> String {
    to_hex(k.verifying_key().as_bytes())
}

fn body(version: &str, key: &str, url: &str) -> String {
    format!(
        r#"{{"version":"{version}","published_at":"2026-12-01T00:00:00Z","notes_url":"https://e.invalid/notes",
            "platforms":{{"{key}":{{"url":"{url}","sha256":"{}","size":7,"kind":"app-bundle-zip"}}}}}}"#,
        "a".repeat(64)
    )
}

/// What a release script produces: the canonical document, signed.
fn signed(version: &str, k: &ed25519_dalek::SigningKey) -> String {
    let unsigned = body(version, platform_key(), "https://e.invalid/pkg.zip");
    let mut m: Manifest = serde_json::from_str(&unsigned).expect("fixture manifest");
    let sig = k.sign(blake3::hash(&m.canonical()).as_bytes());
    m.signature = Some(to_hex(&sig.to_bytes()));
    serde_json::to_string(&m).expect("signed manifest")
}

const CURRENT: &str = "3.0.6";

fn service(
    cfg: UpdateConfig,
    keys: Vec<String>,
    transport: Arc<dyn Transport>,
    data: &Path,
) -> Arc<Service> {
    let paths = UpdatePaths::new(data.join("update"));
    Service::with_client(
        paths,
        Box::new(move || {
            UpdateClient::with_transport(cfg.clone(), CURRENT, transport.clone()).with_keys(keys.clone())
        }),
    )
}

fn direct(url: &str) -> UpdateConfig {
    UpdateConfig { url: url.to_string(), ..Default::default() }
}

// ---------------------------------------------------------------------------
// defaults
// ---------------------------------------------------------------------------

#[test]
fn automatic_updates_are_on_out_of_the_box() {
    let c = UpdateConfig::default();
    assert!(c.enabled, "an installed build looks for updates by itself");
    assert_eq!(c.interval_hours(), DEFAULT_CHECK_HOURS, "6 h unless changed");
    assert!(c.source().is_none());
    assert!(
        !c.is_usable(),
        "on, but with no source: nothing is checked and nothing is fetched"
    );

    let cfg = Config::default();
    assert!(
        cfg.update.enabled,
        "the app's own default config must carry the same switch"
    );
}

#[test]
fn a_partial_update_table_keeps_the_switch_on() {
    // The trap this guards: `#[serde(default)]` on a bool yields false, so a
    // user who already had `[update] repo = "..."` would have been silently
    // opted OUT by the upgrade.
    let partial: UpdateConfig =
        toml::from_str("repo = \"owner/name\"").expect("a [update] table with a source");
    assert!(partial.enabled, "a source without an `enabled` line means ON");
    assert_eq!(partial.interval_hours(), DEFAULT_CHECK_HOURS);
    assert!(partial.is_usable(), "and it is actually usable");

    // ...and the switch can still be turned off, on purpose.
    let off: UpdateConfig = toml::from_str("enabled = false").expect("explicit off");
    assert!(!off.enabled);
    assert!(!off.is_usable());
}

#[test]
fn a_switched_off_update_never_touches_the_network() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cfg = UpdateConfig { enabled: false, ..direct("https://e.invalid/latest.json") };
    let svc = service(cfg, vec![pubkey_hex(&key(1))], Arc::new(Nothing), tmp.path());

    let st = svc.check_now(true);
    assert_eq!(st.state, UpdateState::Idle);
    assert!(st.available.is_none());
    assert!(
        st.check_error.is_none(),
        "switched off is not an error to report: {:?}",
        st.check_error
    );
}

// ---------------------------------------------------------------------------
// the three settings surfaces share one validator
// ---------------------------------------------------------------------------

#[test]
fn the_check_frequency_is_configurable_within_bounds() {
    let mut c = UpdateConfig::default();
    assert_eq!(
        apply_setting(&mut c, "update-check-hours", "12").expect("12"),
        "check every 12 h"
    );
    assert_eq!(c.interval_hours(), 12);

    assert_eq!(
        apply_setting(&mut c, "update-check-hours", "0").expect("0 = default"),
        format!("check every {DEFAULT_CHECK_HOURS} h")
    );
    assert_eq!(c.interval_hours(), DEFAULT_CHECK_HOURS);

    let err = apply_setting(&mut c, "update-check-hours", "200").expect_err("a week is the ceiling");
    assert!(err.contains("168"), "the refusal names the ceiling: {err}");
    assert_eq!(c.interval_hours(), DEFAULT_CHECK_HOURS, "a refused value is not stored");

    let err = apply_setting(&mut c, "update-check-hours", "daily").expect_err("a word is not hours");
    assert!(err.contains("whole hours"), "{err}");
    assert_eq!(c.interval_hours(), DEFAULT_CHECK_HOURS);
}

#[test]
fn the_switch_and_its_inputs_round_trip_through_the_config_file() {
    // settings -> /api/settings -> restart still effective, without a server: the
    // claim under test is that the value survives a save/load of the file the
    // app reads at boot.
    let tmp = tempfile::tempdir().expect("tmp");
    let path = tmp.path().join("config.toml");

    let mut cfg = Config::default();
    assert!(cfg.update.enabled, "the starting point is ON");
    apply_setting(&mut cfg.update, "auto-update", "off").expect("off");
    apply_setting(&mut cfg.update, "update-check-hours", "3").expect("3");
    apply_setting(&mut cfg.update, "update-source", "https://dl.example.com/latest.json")
        .expect("source");
    // save_plaintext: this test must not touch the OS keychain.
    cfg.save_plaintext(&path).expect("write");

    let reloaded = Config::load(&path).expect("load");
    assert!(!reloaded.update.enabled, "OFF survives the restart");
    assert_eq!(reloaded.update.interval_hours(), 3);
    assert_eq!(
        reloaded.update.source_label(),
        "https://dl.example.com/latest.json"
    );

    // ...and back on again.
    let mut again = reloaded;
    apply_setting(&mut again.update, "auto-update", "on").expect("on");
    again.save_plaintext(&path).expect("write");
    assert!(Config::load(&path).expect("load").update.enabled);
}

#[test]
fn the_source_accepts_a_url_or_an_owner_name_and_refuses_junk() {
    let mut c = UpdateConfig::default();
    apply_setting(&mut c, "update-source", "owner/name").expect("github");
    assert_eq!(c.source_label(), "github:owner/name");

    apply_setting(&mut c, "update-source", "https://m.example.com/latest.json").expect("url");
    assert_eq!(c.source_label(), "https://m.example.com/latest.json");

    let err = apply_setting(&mut c, "update-source", "ftp://nope").expect_err("scheme");
    assert!(err.contains("https://"), "the refusal says what is accepted: {err}");
    assert_eq!(
        c.source_label(),
        "https://m.example.com/latest.json",
        "a refused value is not stored"
    );

    apply_setting(&mut c, "update-source", "none").expect("clear");
    assert!(c.source().is_none());
}

#[test]
fn a_bad_public_key_is_refused_before_anything_is_written() {
    let mut c = UpdateConfig::default();
    let err = apply_setting(&mut c, "update-pubkey", "not-a-key").expect_err("junk");
    assert!(err.contains("64 hex"), "{err}");
    let err = apply_setting(&mut c, "update-pubkey", &"z".repeat(64)).expect_err("non-hex");
    assert!(err.contains("64 hex"), "{err}");
}

#[test]
fn the_setting_keys_are_the_documented_four() {
    assert_eq!(
        SETTING_KEYS,
        ["auto-update", "update-check-hours", "update-source", "update-pubkey"]
    );
    for k in SETTING_KEYS {
        assert!(is_setting_key(k));
    }
    let err = apply_setting(&mut UpdateConfig::default(), "update-require-signature", "off")
        .expect_err("no key may weaken verification");
    assert!(err.contains("not an update setting"), "{err}");
}

// ---------------------------------------------------------------------------
// the signature gate
// ---------------------------------------------------------------------------

#[test]
fn a_release_signed_by_an_unknown_key_is_offered_to_nobody() {
    let tmp = tempfile::tempdir().expect("tmp");
    let release = signed("9.9.9", &key(2)); // signed by B
    let transport = Canned::new("https://e.invalid/latest.json", release);
    // ...while this machine only trusts A.
    let svc = service(
        direct("https://e.invalid/latest.json"),
        vec![pubkey_hex(&key(1))],
        transport.clone(),
        tmp.path(),
    );

    let st = svc.check_now(true);
    assert_eq!(st.state, UpdateState::Idle, "an unverifiable release is not an offer");
    assert!(st.available.is_none());
    let err = st.check_error.clone().unwrap_or_default();
    assert!(
        err.to_lowercase().contains("signature"),
        "the reason must say the signature did not match: {err}"
    );
    assert_eq!(transport.hits(), 1, "only the manifest was fetched — no package");
    assert!(svc.download(platform_key()).is_err(), "and nothing can be installed");
}

#[test]
fn an_unsigned_release_is_refused_before_a_byte_is_downloaded() {
    let tmp = tempfile::tempdir().expect("tmp");
    let unsigned = body("9.9.9", platform_key(), "https://e.invalid/pkg.zip");
    let transport = Canned::new("https://e.invalid/latest.json", unsigned);
    let svc = service(
        direct("https://e.invalid/latest.json"),
        vec![pubkey_hex(&key(1))],
        transport.clone(),
        tmp.path(),
    );

    let st = svc.check_now(true);
    assert!(st.available.is_none(), "an unsigned release is never offered");
    let err = st.check_error.clone().unwrap_or_default();
    assert!(err.contains("not signed"), "the reason names the problem: {err}");
    assert_eq!(transport.hits(), 1, "the package URL was never touched");
}

#[test]
fn removing_the_trust_anchor_stops_an_already_offered_update() {
    let tmp = tempfile::tempdir().expect("tmp");
    let signer = key(3);
    let transport = Canned::new("https://e.invalid/latest.json", signed("9.9.9", &signer));
    let trusted = Arc::new(parking_lot::Mutex::new(vec![pubkey_hex(&signer)]));
    let paths = UpdatePaths::new(tmp.path().join("update"));
    let keys = trusted.clone();
    let cfg = direct("https://e.invalid/latest.json");
    let svc = Service::with_client(
        paths,
        Box::new(move || {
            UpdateClient::with_transport(cfg.clone(), CURRENT, transport.clone())
                .with_keys(keys.lock().clone())
        }),
    );

    assert_eq!(svc.check_now(true).state, UpdateState::Available, "verified: offered");

    // The user removes the key (or a profile switch does). The offer on screen
    // is now unbacked, and the download must refuse rather than install it.
    trusted.lock().clear();
    let err = svc.download(platform_key()).expect_err("no anchor, no install");
    assert!(
        matches!(err, UpdateError::Signature(_)),
        "the refusal is a signature refusal, not a network one: {err:?}"
    );
    assert!(err.to_string().contains("trusted update key"), "{err}");
    assert!(
        svc.status().available.is_some(),
        "the offer stays visible so the user can fix the key and retry"
    );
}

#[test]
fn a_cached_manifest_that_no_longer_matches_is_refused_at_download_time() {
    let tmp = tempfile::tempdir().expect("tmp");
    let signer = key(4);
    let transport = Canned::new("https://e.invalid/latest.json", signed("9.9.9", &signer));
    let svc = service(
        direct("https://e.invalid/latest.json"),
        vec![pubkey_hex(&signer)],
        transport.clone(),
        tmp.path(),
    );
    assert_eq!(svc.check_now(true).state, UpdateState::Available);

    // Someone (or a bad mirror) replaces the cached manifest between the check
    // and the install. "It verified an hour ago" must not be enough.
    std::fs::write(
        svc.paths().manifest_cache(),
        signed("9.9.8", &signer).as_bytes(),
    )
    .expect("tamper");

    let err = svc.download(platform_key()).expect_err("stale manifest");
    assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
    assert_eq!(transport.hits(), 1, "the package was still never fetched");
}
