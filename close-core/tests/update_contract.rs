//! v1.3.5 — the auto-update contract, as executable checks.
//!
//! Everything here runs offline: [`FakeTransport`] is the only "network", and
//! every filesystem fixture is a `tempfile::TempDir`. What is asserted is the
//! CONTRACT (hash gate, zip-slip gate, rollback decision, blacklist, one shared
//! state machine), never an implementation detail.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::update::*;

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

/// A small ZIP writer: enough to build a valid archive and the hostile shapes
/// we must refuse.
struct ZipBuilder {
    body: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

impl ZipBuilder {
    fn new() -> Self {
        Self { body: Vec::new(), central: Vec::new(), count: 0 }
    }

    fn add(mut self, name: &str, data: &[u8], mode: u32, deflate: bool) -> Self {
        let offset = self.body.len() as u32;
        let (method, payload) = if deflate {
            use flate2::write::DeflateEncoder;
            use std::io::Write;
            let mut enc = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(data).expect("deflate");
            (8u16, enc.finish().expect("deflate finish"))
        } else {
            (0u16, data.to_vec())
        };
        let name_b = name.as_bytes();
        // local header
        self.body.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        self.body.extend_from_slice(&20u16.to_le_bytes());
        self.body.extend_from_slice(&0x0800u16.to_le_bytes());
        self.body.extend_from_slice(&method.to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes()); // time
        self.body.extend_from_slice(&0u16.to_le_bytes()); // date
        self.body.extend_from_slice(&0u32.to_le_bytes()); // crc (unused)
        self.body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.body.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body.extend_from_slice(name_b);
        self.body.extend_from_slice(&payload);

        // central directory record
        self.central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        self.central.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes()); // unix made-by
        self.central.extend_from_slice(&20u16.to_le_bytes());
        self.central.extend_from_slice(&0x0800u16.to_le_bytes());
        self.central.extend_from_slice(&method.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u32.to_le_bytes());
        self.central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes()); // extra
        self.central.extend_from_slice(&0u16.to_le_bytes()); // comment
        self.central.extend_from_slice(&0u16.to_le_bytes()); // disk
        self.central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        self.central.extend_from_slice(&(mode << 16).to_le_bytes());
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name_b);
        self.count += 1;
        self
    }

    fn finish(self) -> Vec<u8> {
        let cd_off = self.body.len() as u32;
        let cd_size = self.central.len() as u32;
        let mut out = self.body;
        out.extend_from_slice(&self.central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

fn regular(mode: u32) -> u32 {
    mode | 0o100000
}

const GOOD_SHA: &str = "9f2c1e2f5c1a4b3d8e7f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5";

/// The key every fixture release is signed with: one deterministic seed, so a
/// failing signature check reproduces byte for byte.
fn test_signing_key() -> ed25519_dalek::SigningKey {
    let mut seed = [7u8; 32];
    seed[0] = 42;
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

fn test_pubkey_hex() -> String {
    to_hex(test_signing_key().verifying_key().as_bytes())
}

/// v3.0.6: a release is SIGNED, always. This helper does what a release script
/// does — hash the canonical document, sign the digest, put the signature in
/// the document — so every contract test exercises the real gate instead of an
/// unsigned shortcut.
fn sign_manifest(unsigned: &str) -> String {
    use ed25519_dalek::Signer;
    let mut m: Manifest = serde_json::from_str(unsigned).expect("fixture manifest parses");
    let sig = test_signing_key().sign(blake3::hash(&m.canonical()).as_bytes());
    m.signature = Some(to_hex(&sig.to_bytes()));
    serde_json::to_string(&m).expect("a signed manifest serialises")
}

fn manifest_json_unsigned(version: &str, key: &str, url: &str, sha: &str, size: u64, kind: &str) -> String {
    format!(
        r#"{{"version":"{version}","published_at":"2026-01-01T00:00:00Z","notes_url":"https://example.invalid/notes",
            "platforms":{{"{key}":{{"url":"{url}","sha256":"{sha}","size":{size},"kind":"{kind}"}}}}}}"#
    )
}

fn manifest_json(version: &str, key: &str, url: &str, sha: &str, size: u64, kind: &str) -> String {
    sign_manifest(&manifest_json_unsigned(version, key, url, sha, size, kind))
}

/// The injectable network: a map of URL -> bytes, with ETag handling.
#[derive(Default)]
struct FakeTransport {
    files: parking_lot::Mutex<BTreeMap<String, Vec<u8>>>,
    etags: parking_lot::Mutex<BTreeMap<String, String>>,
    fail: parking_lot::Mutex<BTreeMap<String, u16>>,
    hits: AtomicUsize,
    if_none_match_hits: AtomicUsize,
}

impl FakeTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn put(&self, url: &str, body: Vec<u8>, etag: Option<&str>) {
        self.files.lock().insert(url.to_string(), body);
        if let Some(tag) = etag {
            self.etags.lock().insert(url.to_string(), tag.to_string());
        }
    }

    fn fail_with(&self, url: &str, status: u16) {
        self.fail.lock().insert(url.to_string(), status);
    }
}

impl Transport for FakeTransport {
    fn fetch(&self, url: &str, etag: Option<&str>) -> Result<Fetched> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        if let Some(status) = self.fail.lock().get(url).copied() {
            return Ok(Fetched { status, etag: None, body: Vec::new() });
        }
        let body = self
            .files
            .lock()
            .get(url)
            .cloned()
            .ok_or_else(|| UpdateError::Network(format!("{url}: not found")))?;
        let current = self.etags.lock().get(url).cloned();
        if let (Some(sent), Some(tag)) = (etag, current.as_deref()) {
            if sent == tag {
                self.if_none_match_hits.fetch_add(1, Ordering::SeqCst);
                return Ok(Fetched { status: 304, etag: current, body: Vec::new() });
            }
        }
        Ok(Fetched { status: 200, etag: current, body })
    }

    fn stream(&self, url: &str, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<()> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let body = self
            .files
            .lock()
            .get(url)
            .cloned()
            .ok_or_else(|| UpdateError::Network(format!("{url}: not found")))?;
        // Two chunks, so the progress callback is exercised more than once.
        let mid = body.len() / 2;
        if !sink(&body[..mid]) || !sink(&body[mid..]) {
            return Err(UpdateError::Other("download aborted".into()));
        }
        Ok(())
    }
}

fn sha_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    to_hex(&Sha256::digest(bytes))
}

/// A fake install tree: `<tmp>/Close Agent.app` with a binary inside.
fn fake_install(tmp: &Path) -> PathBuf {
    let app = tmp.join("Close Agent.app");
    std::fs::create_dir_all(app.join("Contents/MacOS")).expect("install dir");
    std::fs::write(app.join("Contents/MacOS/Close Agent"), b"old binary").expect("old binary");
    app
}

fn tmp_paths(tmp: &Path) -> UpdatePaths {
    UpdatePaths::new(tmp.join("data").join("update"))
}

// ---------------------------------------------------------------------------
// semver
// ---------------------------------------------------------------------------

#[test]
fn semver_is_numeric_not_lexical() {
    assert!(is_newer("1.3.10", "1.3.9"), "1.3.10 must beat 1.3.9");
    assert!(is_newer("1.4.0", "1.3.99"));
    assert!(is_newer("v2.0.0", "1.99.99"));
    assert!(!is_newer("1.3.5", "1.3.5"));
    assert!(!is_newer("1.3.4", "1.3.5"));
}

#[test]
fn semver_orders_pre_releases_like_the_spec() {
    assert!(is_newer("1.3.5", "1.3.5-beta"), "a release outranks its beta");
    assert!(is_newer("1.3.5-beta.2", "1.3.5-beta.1"));
    assert!(is_newer("1.3.5-beta.10", "1.3.5-beta.9"), "numeric identifiers are numeric");
    assert!(is_newer("1.3.5-rc.1", "1.3.5-beta.9"), "rc ranks above beta");
    assert!(!is_newer("1.3.5-alpha", "1.3.5-beta"));
}

#[test]
fn a_malformed_remote_version_is_never_an_update() {
    assert!(!is_newer("latest", "1.3.4"));
    assert!(!is_newer("1.3", "1.3.4"));
    assert!(!is_newer("1.3.4.5", "1.3.4"));
    assert!(!is_newer("", "1.3.4"));
}

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

#[test]
fn a_well_formed_manifest_parses() {
    let m = Manifest::parse(
        manifest_json("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", GOOD_SHA, 123, "app-bundle-zip").as_bytes(),
    )
    .expect("parse");
    assert_eq!(m.version, "1.3.5");
    let a = m.platforms.get("macos-aarch64").expect("platform");
    assert_eq!(a.size, 123);
    assert_eq!(a.kind, "app-bundle-zip");
    assert_eq!(a.sha256_prefix().len(), 12);
}

#[test]
fn a_manifest_without_sha256_is_refused() {
    // sha256 is mandatory: an unverifiable package must never even become a
    // candidate.
    let err = Manifest::parse(
        manifest_json("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", "", 1, "app-bundle-zip").as_bytes(),
    )
    .expect_err("empty sha256 must be refused");
    assert!(err.to_string().contains("sha256 is required"), "{err}");
}

#[test]
fn a_manifest_with_a_short_hash_is_refused() {
    let err = Manifest::parse(
        manifest_json("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", "abc123", 1, "app-bundle-zip").as_bytes(),
    )
    .expect_err("short sha256 must be refused");
    assert!(err.to_string().contains("sha256"), "{err}");
}

#[test]
fn an_unknown_package_kind_is_refused() {
    let err = Manifest::parse(
        manifest_json("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", GOOD_SHA, 1, "exe").as_bytes(),
    )
    .expect_err("unknown kind must be refused");
    assert!(err.to_string().contains("kind"), "{err}");
}

#[test]
fn a_non_semver_or_empty_manifest_is_refused() {
    for bad in [
        r#"{"version":"latest","platforms":{"a":{"url":"https://x/y","sha256":"0000000000000000000000000000000000000000000000000000000000000000","kind":"portable-zip"}}}"#,
        r#"{"version":"1.3.5","platforms":{}}"#,
        r#"{"version":"1.3.5"}"#,
        r#"not json at all"#,
        r#"{"version":"1.3.5","platforms":{"a":{"url":"file:///x","sha256":"0000000000000000000000000000000000000000000000000000000000000000","kind":"portable-zip"}}}"#,
    ] {
        assert!(Manifest::parse(bad.as_bytes()).is_err(), "should be refused: {bad}");
    }
}

// ---------------------------------------------------------------------------
// signature (optional, ed25519 over the canonical document)
// ---------------------------------------------------------------------------

#[test]
fn a_signed_manifest_verifies_and_a_tampered_one_does_not() {
    let vk = test_pubkey_hex();

    let m =
        Manifest::parse(manifest_json("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", GOOD_SHA, 9, "app-bundle-zip").as_bytes())
            .expect("parse");
    m.verify(&[vk.clone()]).expect("a valid signature must pass");

    let mut tampered = m.clone();
    tampered.version = "9.9.9".to_string();
    assert!(
        tampered.verify(&[vk.clone()]).is_err(),
        "editing the version must invalidate the signature"
    );

    let mut wrong_key = [7u8; 32];
    wrong_key[0] = 8;
    let other = to_hex(ed25519_dalek::SigningKey::from_bytes(&wrong_key).verifying_key().as_bytes());
    assert!(m.verify(&[other]).is_err(), "an untrusted key must not pass");
}

#[test]
fn an_unsigned_manifest_is_never_a_pass() {
    // v3.0.6: the unsigned path is gone — a manifest is the document that
    // names every package hash, so accepting it unauthenticated would accept
    // an attacker's hashes too. The two refusals stay worded differently.
    let mut m =
        Manifest::parse(manifest_json_unsigned("1.3.5", "macos-aarch64", "https://e.invalid/a.zip", GOOD_SHA, 9, "app-bundle-zip").as_bytes())
            .expect("parse");
    let err = m
        .verify(&[test_pubkey_hex()])
        .expect_err("an unsigned manifest must be refused even with a trust anchor");
    assert!(err.to_string().contains("not signed"), "the reason must say so: {err}");

    // A signature that cannot be checked is not a pass either.
    m.signature = Some("00".repeat(64));
    let err = m.verify(&[]).expect_err("signed but no trust anchor must refuse");
    assert!(err.to_string().contains("trusted update key"), "the reason must name the step: {err}");
}

// ---------------------------------------------------------------------------
// download + hash gate
// ---------------------------------------------------------------------------

fn asset_for(url: &str, bytes: &[u8], kind: &str) -> Asset {
    Asset { url: url.to_string(), sha256: sha_of(bytes), size: bytes.len() as u64, kind: kind.to_string() }
}

#[test]
fn a_matching_download_lands_on_disk() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put("https://e.invalid/pkg.zip", b"hello update".to_vec(), Some("etag-1"));
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let asset = asset_for("https://e.invalid/pkg.zip", b"hello update", "portable-zip");
    let seen = std::sync::Mutex::new(Vec::new());
    let path = client
        .download("macos-aarch64", &asset, tmp.path(), &|done, total| {
            seen.lock().expect("lock").push((done, total));
            true
        })
        .expect("download");
    assert_eq!(std::fs::read(&path).expect("read"), b"hello update");
    assert!(!seen.lock().expect("lock").is_empty(), "progress must be reported");
}

#[test]
fn a_sha256_mismatch_deletes_the_package_and_fails() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put("https://e.invalid/pkg.zip", b"actual bytes".to_vec(), None);
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    // The manifest promised a different payload of the SAME length, so the
    // hash gate — not the size gate — is what refuses it.
    let mut asset = asset_for("https://e.invalid/pkg.zip", b"actual bytes", "portable-zip");
    asset.sha256 = sha_of(b"actu@l bytes");
    let err = client
        .download("macos-aarch64", &asset, tmp.path(), &|_, _| true)
        .expect_err("hash mismatch must fail");
    assert!(matches!(err, UpdateError::Sha256 { .. }), "{err}");
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
        .expect("dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(leftovers.is_empty(), "a rejected package must be deleted, found {leftovers:?}");
}

#[test]
fn a_size_mismatch_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put("https://e.invalid/pkg.zip", b"0123456789".to_vec(), None);
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let mut asset = asset_for("https://e.invalid/pkg.zip", b"0123456789", "portable-zip");
    asset.size = 3;
    let err = client.download("k", &asset, tmp.path(), &|_, _| true).expect_err("size must match");
    assert!(matches!(err, UpdateError::Size { .. }), "{err}");
}

#[test]
fn a_manifest_asset_without_a_hash_is_refused_at_download_time() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put("https://e.invalid/pkg.zip", b"x".to_vec(), None);
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let asset = Asset { url: "https://e.invalid/pkg.zip".into(), sha256: String::new(), size: 1, kind: "portable-zip".into() };
    assert!(client.download("k", &asset, tmp.path(), &|_, _| true).is_err());
}

// ---------------------------------------------------------------------------
// check: manifest discovery, ETag, platform selection
// ---------------------------------------------------------------------------

#[test]
fn a_release_without_a_manifest_asset_is_ignored() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put(
        "https://api.github.com/repos/o/n/releases/latest",
        br#"{"tag_name":"v1.3.9","assets":[{"name":"Close.dmg","browser_download_url":"https://e.invalid/Close.dmg"}]}"#
            .to_vec(),
        None,
    );
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let (outcome, avail) = client.check(&tmp_paths(tmp.path())).expect("check");
    assert_eq!(outcome, CheckOutcome::NoManifest);
    assert!(avail.is_none(), "a release without latest.json must not offer an update");
}

#[test]
fn a_newer_release_with_a_platform_asset_is_offered() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.put(
        "https://api.github.com/repos/o/n/releases/latest",
        br#"{"tag_name":"v1.3.5","assets":[{"name":"latest.json","browser_download_url":"https://e.invalid/latest.json"}]}"#
            .to_vec(),
        None,
    );
    let body = manifest_json("1.3.5", platform_key(), "https://e.invalid/a.zip", GOOD_SHA, 10, "app-bundle-zip");
    t.put("https://e.invalid/latest.json", body.into_bytes(), Some("\"v1\""));
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let (outcome, avail) = client.check(&tmp_paths(tmp.path())).expect("check");
    assert_eq!(outcome, CheckOutcome::Available);
    let avail = avail.expect("payload");
    assert_eq!(avail.version, "1.3.5");
    assert!(avail.asset(platform_key()).is_some());
}

#[test]
fn an_etag_hit_reuses_the_cached_manifest_and_still_answers() {
    let tmp = tempfile::tempdir().expect("tmp");
    let paths = tmp_paths(tmp.path());
    let t = FakeTransport::new();
    let body = manifest_json("1.3.5", platform_key(), "https://e.invalid/a.zip", GOOD_SHA, 10, "app-bundle-zip");
    t.put("https://e.invalid/latest.json", body.into_bytes(), Some("\"v7\""));
    let cfg = UpdateConfig { enabled: true, url: "https://e.invalid/latest.json".into(), ..Default::default() };
    let client = UpdateClient::with_transport(cfg.clone(), "1.3.4", t.clone()).with_keys(vec![test_pubkey_hex()]);
    let (first, _) = client.check(&paths).expect("first check");
    assert_eq!(first, CheckOutcome::Available);
    let (second, _) = client.check(&paths).expect("second check");
    assert_eq!(second, CheckOutcome::Available);
    assert_eq!(t.if_none_match_hits.load(Ordering::SeqCst), 1, "the second check must send If-None-Match");
}

#[test]
fn a_release_without_this_platform_is_not_offered() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    let body = manifest_json("1.3.5", "some-other-os", "https://e.invalid/a.zip", GOOD_SHA, 10, "portable-zip");
    t.put("https://e.invalid/latest.json", body.into_bytes(), None);
    let cfg = UpdateConfig { enabled: true, url: "https://e.invalid/latest.json".into(), ..Default::default() };
    let client = UpdateClient::with_transport(cfg, "1.3.4", t).with_keys(vec![test_pubkey_hex()]);
    let (outcome, avail) = client.check(&tmp_paths(tmp.path())).expect("check");
    assert_eq!(outcome, CheckOutcome::NoManifest);
    assert!(avail.is_none());
}

#[test]
fn an_unconfigured_source_checks_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    let client = UpdateClient::with_transport(UpdateConfig::default(), "1.3.4", t.clone()).with_keys(vec![test_pubkey_hex()]);
    let (outcome, _) = client.check(&tmp_paths(tmp.path())).expect("check");
    assert_eq!(outcome, CheckOutcome::NotConfigured);
    assert_eq!(t.hits.load(Ordering::SeqCst), 0, "an unconfigured client must not touch the network");
}

#[test]
fn a_direct_url_source_wins_over_repo() {
    let cfg = UpdateConfig { enabled: true, repo: "o/n".into(), url: "https://mirror.invalid/latest.json".into(), ..Default::default() };
    match cfg.source() {
        Some(ManifestSource::Direct(url)) => assert_eq!(url, "https://mirror.invalid/latest.json"),
        other => panic!("expected the direct URL, got {other:?}"),
    }
}

#[test]
fn repo_must_be_owner_slash_name() {
    assert!(UpdateConfig { enabled: true, repo: "owner/name".into(), ..Default::default() }.is_usable());
    for bad in ["owner", "a/b/c", "a b/c", "", "/name"] {
        let cfg = UpdateConfig { enabled: true, repo: bad.into(), ..Default::default() };
        assert!(!cfg.is_usable(), "{bad:?} must not be usable");
    }
}

// ---------------------------------------------------------------------------
// zip-slip and the strict extractor
// ---------------------------------------------------------------------------

#[test]
fn zip_slip_paths_are_refused() {
    let dest = Path::new("/tmp/dest");
    for evil in ["../escape.txt", "a/../../escape.txt", "/etc/passwd", "C:/Windows/system32/x.dll", "a\\..\\..\\x"] {
        let err = safe_entry_path(dest, evil).expect_err("must refuse the escape");
        assert!(matches!(err, UpdateError::Zip(_)), "{evil}: {err}");
    }
    // A normal nested path still resolves under the destination.
    let ok = safe_entry_path(dest, "Close Agent.app/Contents/MacOS/Close Agent").expect("normal path");
    assert!(ok.starts_with(dest));
    // A leading "./" is not an escape.
    assert!(safe_entry_path(dest, "./a/b").is_ok());
}

#[test]
fn an_archive_with_a_parent_escape_is_refused_before_anything_is_written() {
    let tmp = tempfile::tempdir().expect("tmp");
    let zip = ZipBuilder::new()
        .add("ok.txt", b"fine", regular(0o644), false)
        .add("../escape.txt", b"pwned", regular(0o644), false)
        .finish();
    let dest = tmp.path().join("out");
    let err = extract_zip(&zip, &dest).expect_err("zip slip must be refused");
    assert!(err.to_string().contains("parent-directory escape"), "{err}");
    assert!(!tmp.path().join("escape.txt").exists(), "nothing may be written outside the destination");
}

#[test]
fn an_absolute_entry_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let zip = ZipBuilder::new().add("/etc/evil", b"x", regular(0o644), false).finish();
    assert!(extract_zip(&zip, &tmp.path().join("out")).is_err());
}

#[test]
fn a_symlink_entry_is_refused_by_name() {
    let tmp = tempfile::tempdir().expect("tmp");
    // 0o120000 = symlink. Its "contents" would be the link target.
    let zip = ZipBuilder::new().add("link", b"/etc/passwd", 0o120777, false).finish();
    let err = extract_zip(&zip, &tmp.path().join("out")).expect_err("symlink must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert!(!tmp.path().join("out/link").exists());
}

#[test]
fn a_special_file_entry_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    // 0o010000 = FIFO.
    let zip = ZipBuilder::new().add("pipe", b"", 0o010644, false).finish();
    let err = extract_zip(&zip, &tmp.path().join("out")).expect_err("fifo must be refused");
    assert!(err.to_string().contains("special file"), "{err}");
}

#[test]
fn a_normal_app_bundle_archive_extracts_and_locates_the_bundle() {
    let tmp = tempfile::tempdir().expect("tmp");
    let zip = ZipBuilder::new()
        .add("Close Agent.app/", b"", 0o040755, false)
        .add("Close Agent.app/Contents/", b"", 0o040755, false)
        .add("Close Agent.app/Contents/MacOS/", b"", 0o040755, false)
        .add("Close Agent.app/Contents/MacOS/Close Agent", b"#!/bin/sh\n", regular(0o755), false)
        .add("Close Agent.app/Contents/Info.plist", b"<plist/>", regular(0o644), true)
        .finish();
    let dest = tmp.path().join("out");
    let out = extract_zip(&zip, &dest).expect("extract");
    assert_eq!(out.files.len(), 2, "two regular files");
    assert!(dest.join("Close Agent.app/Contents/Info.plist").is_file());
    let bundle = locate_staged(&dest, PackageKind::AppBundleZip).expect("locate");
    assert_eq!(bundle.file_name().and_then(|n| n.to_str()), Some("Close Agent.app"));
}

#[test]
fn the_extractor_refuses_an_over_large_declared_entry() {
    let tmp = tempfile::tempdir().expect("tmp");
    // Declared uncompressed size above the per-entry cap (the data is tiny).
    let mut z = ZipBuilder::new().add("big.bin", b"x", regular(0o644), false).finish();
    let huge = (MAX_ENTRY_BYTES + 1) as u32;
    let local_uncomp = 22;
    z[local_uncomp..local_uncomp + 4].copy_from_slice(&huge.to_le_bytes());
    let mut i = 0;
    while i + 4 <= z.len() {
        if u32::from_le_bytes([z[i], z[i + 1], z[i + 2], z[i + 3]]) == 0x0201_4b50 {
            z[i + 24..i + 28].copy_from_slice(&huge.to_le_bytes());
            break;
        }
        i += 1;
    }
    assert!(extract_zip(&z, &tmp.path().join("out")).is_err());
}

// ---------------------------------------------------------------------------
// staging: same volume, sibling of the install
// ---------------------------------------------------------------------------

#[test]
fn staging_is_a_sibling_on_the_install_volume() {
    let tmp = tempfile::tempdir().expect("tmp");
    let app = fake_install(tmp.path());
    let stage = ensure_staging(&app).expect("staging");
    assert_eq!(stage.parent(), app.parent(), "staging must be a sibling, so rename stays atomic");
    assert!(same_volume(&app, &stage), "same volume is what makes the swap atomic");
    assert!(stage.is_dir());
}

#[test]
fn a_read_only_install_directory_is_reported_not_half_replaced() {
    let tmp = tempfile::tempdir().expect("tmp");
    let app = fake_install(tmp.path());
    let parent = app.parent().expect("parent").to_path_buf();
    // A path that cannot be written is reported as such, before any rename.
    let missing = parent.join("no-such-dir").join("deeper");
    let err = probe_writable(&missing).expect_err("a missing directory is not writable");
    assert!(matches!(err, UpdateError::NotWritable(_)), "{err}");
    assert!(app.join("Contents/MacOS/Close Agent").exists(), "the old install is untouched");
    // The real permission case, when the filesystem enforces it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro = parent.join("readonly");
        std::fs::create_dir_all(&ro).expect("mkdir");
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let probe = probe_writable(&ro);
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
        if probe.is_err() {
            assert!(matches!(probe, Err(UpdateError::NotWritable(_))));
        }
    }
}

// ---------------------------------------------------------------------------
// state machine + rollback decision
// ---------------------------------------------------------------------------

#[test]
fn the_documented_state_machine_is_the_one_implemented() {
    use UpdateEvent as E;
    use UpdateState as S;
    let path = [
        (S::Idle, E::StartCheck, S::Checking),
        (S::Checking, E::Found, S::Available),
        (S::Available, E::StartDownload, S::Downloading),
        (S::Downloading, E::DownloadOk, S::Verifying),
        (S::Verifying, E::VerifyOk, S::Staging),
        (S::Staging, E::Staged, S::Installing),
        (S::Installing, E::HelperStarted, S::Relaunching),
        (S::Relaunching, E::BootOk, S::Healthy),
    ];
    for (from, ev, want) in path {
        assert_eq!(transition(from, ev).expect("legal"), want, "{from:?} + {ev:?}");
    }
    assert_eq!(transition(S::Relaunching, E::BootTimeout).expect("rollback"), S::RolledBack);
    assert_eq!(transition(S::RolledBack, E::Dismiss).expect("dismiss"), S::Idle);
}

#[test]
fn illegal_transitions_are_errors_not_silent_clamps() {
    use UpdateEvent as E;
    use UpdateState as S;
    // Installing a package that was never verified is exactly the bug this
    // state machine exists to prevent.
    assert!(transition(S::Available, E::HelperStarted).is_err());
    assert!(transition(S::Idle, E::DownloadOk).is_err());
    assert!(transition(S::Healthy, E::BootTimeout).is_err());
    assert!(transition(S::Idle, E::BootOk).is_err());
}

#[test]
fn a_rollback_restores_the_backup_and_the_second_failure_blocks_the_version() {
    assert_eq!(recovery_after_health(true, 0), Recovery::Keep);
    assert_eq!(recovery_after_health(false, 1), Recovery::RestoreBackup);
    assert_eq!(recovery_after_health(false, MAX_FAILURES), Recovery::RestoreBackupAndBlock);
}

// ---------------------------------------------------------------------------
// blacklist / anti-loop
// ---------------------------------------------------------------------------

#[test]
fn a_version_failing_twice_is_blocked_and_a_fresh_one_is_not() {
    let tmp = tempfile::tempdir().expect("tmp");
    let paths = tmp_paths(tmp.path());
    assert!(should_auto_install(read_failure(&paths, "1.3.5").as_ref(), now_secs()), "no record = allowed");
    let r1 = record_failure(&paths, "1.3.5", "boot-timeout", 1_000).expect("record");
    assert_eq!(r1.count, 1);
    assert!(!is_blacklisted(Some(&r1)));
    // Immediately after a rollback the same version must NOT be retried.
    assert!(!should_auto_install(Some(&r1), 1_000));
    assert!(!should_auto_install(Some(&r1), 1_000 + RETRY_COOLDOWN_SECS - 1));
    assert!(should_auto_install(Some(&r1), 1_000 + RETRY_COOLDOWN_SECS), "after the cooldown it may try again");
    let r2 = record_failure(&paths, "1.3.5", "boot-timeout", 2_000).expect("record");
    assert_eq!(r2.count, 2);
    assert!(is_blacklisted(Some(&r2)));
    assert!(!should_auto_install(Some(&r2), 2_000 + 365 * 24 * 3600), "a blocked version never comes back on its own");
    // A different version starts from scratch.
    assert!(should_auto_install(read_failure(&paths, "1.3.6").as_ref(), 2_000));
    clear_failure(&paths, "1.3.5");
    assert!(read_failure(&paths, "1.3.5").is_none());
}

#[test]
fn a_helper_written_marker_without_a_clock_is_treated_as_recent() {
    // cmd.exe may not be able to read a clock; timestamp 0 means "unknown", and
    // the safe reading is "just happened".
    let rec = parse_failure_log("1.3.5", "0 boot-timeout\n").expect("parse");
    assert_eq!(rec.count, 1);
    assert_eq!(rec.at, 0);
    assert!(!should_auto_install(Some(&rec), now_secs()), "unknown time must not allow an immediate retry");
}

#[test]
fn the_startup_scan_reports_the_blocked_versions() {
    let tmp = tempfile::tempdir().expect("tmp");
    let paths = tmp_paths(tmp.path());
    paths.ensure().expect("ensure");
    record_failure(&paths, "1.3.5", "boot-timeout", 10).expect("1");
    record_failure(&paths, "1.3.5", "boot-timeout", 20).expect("2");
    record_failure(&paths, "1.3.6", "writability", 30).expect("3");
    // A marker left by an older build is history, not health.
    std::fs::write(paths.boot_marker("1.3.3"), b"{}").expect("stale marker");
    let blocked = startup_scan(&paths, "1.3.4");
    assert_eq!(blocked.len(), 1, "only 1.3.5 reached the limit: {blocked:?}");
    assert_eq!(blocked[0].version, "1.3.5");
    assert!(!paths.boot_marker("1.3.3").exists(), "a stale marker for another version is cleaned up");
}

// ---------------------------------------------------------------------------
// helper scripts
// ---------------------------------------------------------------------------

fn plan_for(kind: PackageKind, tmp: &Path) -> InstallPlan {
    let app = match kind {
        PackageKind::AppImage => {
            let p = tmp.join("CloseAgent.AppImage");
            std::fs::write(&p, b"old").expect("appimage");
            p
        }
        _ => fake_install(tmp),
    };
    let paths = tmp_paths(tmp);
    InstallPlan {
        kind,
        install_root: app,
        staged: tmp.join(".close-update-staging/new/Close Agent.app"),
        version: "1.3.5".into(),
        old_version: "1.3.4".into(),
        pid: 4242,
        log: paths.install_log(),
        boot_marker: paths.boot_marker("1.3.5"),
        failed_marker: paths.failure_marker("1.3.5"),
        boot_timeout: 30,
    }
}

#[cfg(unix)]

#[test]
fn the_posix_helper_waits_probes_swaps_and_rolls_back() {
    let tmp = tempfile::tempdir().expect("tmp");
    let plan = plan_for(PackageKind::AppBundleZip, tmp.path());
    let s = script_sh(&plan);
    assert!(s.contains("while kill -0 \"$PID\""), "it must wait for the old pid:\n{s}");
    assert!(s.contains("writability probe failed"), "it must probe writability before moving anything");
    assert!(s.contains("fail_update 7 writability"));
    assert!(s.contains(".backup-1.3.4"), "the backup keeps the old version in its name");
    assert!(s.contains("xattr -dr com.apple.quarantine"), "macOS quarantine must be cleared");
    assert!(s.contains("boot-ok-1.3.5"), "it waits for the NEW version's marker");
    assert!(s.contains("failed-1.3.5"), "a rollback leaves a marker");
    assert!(s.contains("install.log"), "it must log somewhere diagnosable");
    assert!(s.contains("mv \"$INSTALL\" \"$BACKUP\""), "the old tree is renamed, never deleted first");
    assert!(s.contains("mv \"$BACKUP\" \"$INSTALL\""), "the rollback restores the backup");
    assert!(s.contains("rm -rf \"$STAGE\""), "the staging copy must not leak after success or rollback");
    // Absolute paths only: the app may be launched from anywhere.
    assert!(s.contains(&format!("LOG=\"{}\"", plan.log.display())));
    assert!(s.contains(&format!("INSTALL=\"{}\"", plan.install_root.display())));
    // Nothing here may point at user data.
    assert!(!s.contains(".toml"), "the helper must not touch config files");
    assert!(!s.contains("api_key"), "the helper must not touch keys");
}

#[cfg(unix)]

#[test]
fn the_appimage_helper_replaces_the_file_and_keeps_it_executable() {
    let tmp = tempfile::tempdir().expect("tmp");
    let plan = plan_for(PackageKind::AppImage, tmp.path());
    let s = script_sh(&plan);
    assert!(s.contains("chmod +x"), "an AppImage must stay executable:\n{s}");
    assert!(s.contains("mv -f"), "the new image replaces the old one");
    assert!(
        s.contains(&format!("rm -f \"{}\"", plan.install_root.display())),
        "a failed swap removes the new file, not a directory tree:\n{s}"
    );
    assert!(!s.contains("rm -rf \"$INSTALL\""), "an AppImage is a file, not a tree");
}

#[test]
fn the_windows_helper_has_the_same_steps() {
    let tmp = tempfile::tempdir().expect("tmp");
    let plan = plan_for(PackageKind::PortableZip, tmp.path());
    let s = script_cmd(&plan);
    assert!(s.starts_with("@echo off"), "{s}");
    assert!(s.contains("tasklist"), "it must wait for the old pid");
    assert!(s.contains("writability probe failed"));
    assert!(s.contains("move \"%INSTALL%\" \"%BACKUP%\""));
    assert!(s.contains("xcopy"), "the portable tree is copied into place");
    assert!(s.contains("boot-ok-1.3.5"));
    assert!(s.contains("failed-1.3.5"));
    assert!(s.contains("install.log"));
    assert!(s.contains(":rollback"));
    assert!(s.contains("rd /s /q \"%STAGE%\""), "the staging copy must not leak");
    assert!(s.contains("Close Agent.exe"), "the relaunch target is the portable exe");
    assert!(!s.contains("xattr"), "no macOS step in the cmd helper");
}

#[test]
fn the_helper_script_for_this_platform_is_the_native_one() {
    let tmp = tempfile::tempdir().expect("tmp");
    let plan = plan_for(native_kind(), tmp.path());
    let s = helper_script(&plan);
    if native_helper_is_cmd() {
        assert!(s.starts_with("@echo off"));
    } else {
        assert!(s.starts_with("#!/bin/sh"));
    }
}

#[test]
fn a_quote_in_a_path_cannot_break_out_of_the_helper() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut plan = plan_for(PackageKind::AppBundleZip, tmp.path());
    plan.install_root = tmp.path().join("Clo\"se $(touch /tmp/pwned) Agent.app");
    let s = script_sh(&plan);
    assert!(s.contains("\\\""), "the quote must be escaped");
    assert!(s.contains("\\$(touch"), "a command substitution must be escaped, not executed: {s}");
    assert!(!s.contains(" \"$(touch"), "an unescaped substitution must not survive: {s}");
    let c = script_cmd(&plan);
    assert!(c.contains("Clo\"se"), "the cmd helper still names the path");
}

#[test]
fn the_install_plan_names_the_backup_after_the_old_version() {
    let tmp = tempfile::tempdir().expect("tmp");
    let plan = plan_for(PackageKind::AppBundleZip, tmp.path());
    let b = plan.backup();
    assert!(b.to_string_lossy().ends_with(".backup-1.3.4"));
    assert_eq!(b.parent(), plan.install_root.parent());
    assert_eq!(plan.boot_marker.file_name().and_then(|n| n.to_str()), Some("boot-ok-1.3.5"));
    assert_eq!(plan.failed_marker.file_name().and_then(|n| n.to_str()), Some("failed-1.3.5"));
    // A leftover backup from an interrupted attempt must never be overwritten
    // or deleted: the next attempt takes a timestamped sibling instead.
    std::fs::create_dir_all(&b).expect("pretend a previous attempt left a backup");
    let second = plan.backup();
    assert_ne!(second, b);
    assert!(second.to_string_lossy().contains(".backup-1.3.4-"), "{second:?}");
    assert!(b.exists(), "the existing backup is kept, never removed");
}

// ---------------------------------------------------------------------------
// service: the whole flow, still offline
// ---------------------------------------------------------------------------

fn service_with(tmp: &Path, bytes: &[u8], kind: &str) -> (Arc<Service>, Arc<FakeTransport>, PathBuf) {
    let paths = tmp_paths(tmp);
    let app = fake_install(tmp);
    let t = FakeTransport::new();
    let body = manifest_json("1.3.5", platform_key(), "https://e.invalid/pkg.zip", &sha_of(bytes), bytes.len() as u64, kind);
    t.put("https://e.invalid/latest.json", body.into_bytes(), Some("\"v1\""));
    t.put("https://e.invalid/pkg.zip", bytes.to_vec(), None);
    let cfg = UpdateConfig { enabled: true, url: "https://e.invalid/latest.json".into(), ..Default::default() };
    let t2 = t.clone();
    let svc = Service::with_client(
        paths,
        Box::new(move || UpdateClient::with_transport(cfg.clone(), "1.3.4", t2.clone()).with_keys(vec![test_pubkey_hex()])),
    );
    svc.set_install_root(app.clone());
    (svc, t, app)
}

// v4.4.0: a .app install tree is not Linux's shape (an AppImage is a FILE,
// see native_kind()), so these four plan/stage tests are unix-macOS/Windows.
#[cfg(not(target_os = "linux"))]
#[cfg(unix)]
#[test]
fn the_service_walks_the_contract_and_stages_inside_the_install_volume() {
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new()
        .add("Close Agent.app/Contents/MacOS/Close Agent", b"new binary", regular(0o755), false)
        .finish();
    let (svc, _t, app) = service_with(tmp.path(), &payload, "app-bundle-zip");

    let st = svc.check_now(true);
    assert_eq!(st.state, UpdateState::Available, "{:?}", st.error);
    assert_eq!(st.available.as_ref().map(|a| a.version.as_str()), Some("1.3.5"));

    let staged = svc.download(platform_key()).expect("download + stage");
    assert_eq!(svc.status().state, UpdateState::Installing);
    assert!(staged.starts_with(app.parent().expect("parent")), "the staged tree must be on the install volume");
    assert!(staged.join("Contents/MacOS/Close Agent").is_file(), "the bundle is unpacked where the helper expects it");

    let (plan, script) = svc.prepare_install().expect("plan");
    assert!(script.contains("while kill -0"), "the helper is ready to be spawned");
    assert!(app.join("Contents/MacOS/Close Agent").is_file(), "planning an install must not touch the live app");
    assert!(plan.install_root.exists(), "the live install is still there after planning");
}

#[test]
fn the_service_refuses_to_stage_a_corrupt_package() {
    let tmp = tempfile::tempdir().expect("tmp");
    let good = ZipBuilder::new().add("Close Agent.app/x", b"x", regular(0o644), false).finish();
    let (svc, t, _app) = service_with(tmp.path(), &good, "app-bundle-zip");
    svc.check_now(true);
    // The server now serves different bytes than the manifest promised.
    t.put("https://e.invalid/pkg.zip", b"corrupted".to_vec(), None);
    let err = svc.download(platform_key()).expect_err("a corrupt package must not stage");
    assert!(matches!(err, UpdateError::Sha256 { .. } | UpdateError::Size { .. }), "{err}");
    assert_eq!(svc.status().state, UpdateState::Available, "the state falls back to 'available', not 'installing'");
}

#[test]
fn the_service_refuses_a_blacklisted_version() {
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new().add("Close Agent.app/x", b"x", regular(0o644), false).finish();
    let (svc, _t, _app) = service_with(tmp.path(), &payload, "app-bundle-zip");
    record_failure(svc.paths(), "1.3.5", "boot-timeout", 1).expect("1");
    record_failure(svc.paths(), "1.3.5", "boot-timeout", 2).expect("2");
    svc.check_now(true);
    let err = svc.download(platform_key()).expect_err("a blocked version must not download");
    assert!(matches!(err, UpdateError::Blacklisted(_, _)), "{err}");
}

#[test]
fn a_failed_check_is_silent_and_keeps_the_state_idle() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    t.fail_with("https://e.invalid/latest.json", 500);
    let cfg = UpdateConfig { enabled: true, url: "https://e.invalid/latest.json".into(), ..Default::default() };
    let t2 = t.clone();
    let svc = Service::with_client(
        tmp_paths(tmp.path()),
        Box::new(move || UpdateClient::with_transport(cfg.clone(), "1.3.4", t2.clone()).with_keys(vec![test_pubkey_hex()])),
    );
    svc.set_install_root(fake_install(tmp.path()));
    let st = svc.check_now(true);
    assert_eq!(st.state, UpdateState::Idle, "a failed check must not paint an error state");
    assert!(st.error.is_none(), "no user-visible error for a failed check");
    assert!(st.check_error.is_some(), "the failure is still recorded for the log");
}

#[test]
fn the_status_json_carries_what_the_ui_needs() {
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new().add("Close Agent.app/x", b"x", regular(0o644), false).finish();
    let (svc, _t, _app) = service_with(tmp.path(), &payload, "app-bundle-zip");
    svc.check_now(true);
    let json = svc.status().to_json();
    assert_eq!(json["state"], "available");
    assert_eq!(json["version"], "1.3.5");
    assert_eq!(json["platform"], platform_key());
    let platforms = json["platforms"].as_array().expect("platforms");
    assert_eq!(platforms.len(), 1);
    assert_eq!(platforms[0]["current"], true);
    assert_eq!(platforms[0]["sha256_prefix"].as_str().map(|s| s.len()), Some(12));
    assert_eq!(platforms[0]["size"], payload.len() as u64);
}

// ---------------------------------------------------------------------------
// user data is out of scope
// ---------------------------------------------------------------------------

#[test]
fn an_install_root_never_contains_user_data() {
    let tmp = tempfile::tempdir().expect("tmp");
    let app = fake_install(tmp.path());
    // The plan's writable surface is the install root, its staging sibling and
    // `<data>/update`. Neither the config root nor the data root may live under
    // the install root, or an update could replace user data.
    let cfg = close_core::paths::config_root();
    let data = close_core::paths::data_root();
    assert!(!cfg.starts_with(&app), "config must not be inside the app bundle");
    assert!(!data.starts_with(&app), "data root must not be inside the app bundle");
    let plan = plan_for(PackageKind::AppBundleZip, tmp.path());
    for p in [plan.backup(), plan.boot_marker.clone(), plan.failed_marker.clone(), plan.log.clone()] {
        assert!(!p.starts_with(&cfg), "{} must not be under the config root", p.display());
    }
    assert!(plan.log.starts_with(tmp.path()), "the install log lives under the data root");
}

#[test]
fn the_platform_key_is_one_of_the_documented_ones() {
    let key = platform_key();
    assert!(
        ["macos-aarch64", "macos-x86_64", "windows-x86_64", "windows-aarch64", "linux-x86_64", "linux-aarch64"]
            .contains(&key)
            || key.ends_with("-unknown")
            || key == "unsupported",
        "unexpected platform key {key}"
    );
    assert!(PackageKind::parse(native_kind().as_str()).is_some());
}

// ---------------------------------------------------------------------------
// cancellation and the one-install-at-a-time lock
// ---------------------------------------------------------------------------

#[test]
fn a_cancelled_download_stops_and_keeps_no_partial_file() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = FakeTransport::new();
    let payload = vec![7u8; 4096];
    t.put("https://e.invalid/pkg.zip", payload.clone(), None);
    let client = UpdateClient::with_transport(
        UpdateConfig { enabled: true, repo: "o/n".into(), ..Default::default() },
        "1.3.4",
        t,
    )
    .with_keys(vec![test_pubkey_hex()]);
    let asset = asset_for("https://e.invalid/pkg.zip", &payload, "portable-zip");
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let err = client
        .download("k", &asset, tmp.path(), &|_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            false // the user pressed cancel on the first progress tick
        })
        .expect_err("a cancelled download must stop");
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the sink must stop on the first refusal");
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
        .expect("dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(leftovers.is_empty(), "a cancelled download must clean up: {leftovers:?}");
}

#[test]
fn a_live_install_lock_blocks_a_second_install_and_a_stale_one_does_not() {
    let tmp = tempfile::tempdir().expect("tmp");
    let paths = tmp_paths(tmp.path());
    let now = now_secs();
    let first = acquire_install_lock(&paths, now).expect("first lock");
    let err = acquire_install_lock(&paths, now).expect_err("a second install must be refused");
    assert!(err.to_string().contains("already in progress"), "{err}");
    drop(first);
    assert!(!paths.install_lock().exists(), "dropping the guard releases the lock");
    // A crash leftover must not block forever.
    let held = acquire_install_lock(&paths, now).expect("lock");
    std::mem::forget(held); // simulate a process that died holding it
    let later = now + INSTALL_LOCK_STALE_SECS + 1;
    let _recovered = acquire_install_lock(&paths, later).expect("a stale lock is replaced");
    // A new build starting up also clears it.
    let _ = std::fs::write(paths.install_lock(), b"stale");
    startup_scan(&paths, "1.3.5");
    assert!(!paths.install_lock().exists(), "starting up means no install is in flight");
}

// ---------------------------------------------------------------------------
// the helper, executed for real (POSIX only)
// ---------------------------------------------------------------------------

/// Build a portable-tree plan whose "app" is a shell script, so the generated
/// helper can be run against a real filesystem. `healthy` decides whether the
/// fake new build writes the boot marker.
#[cfg(unix)]
fn runnable_plan(tmp: &Path, healthy: bool) -> (InstallPlan, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let install = tmp.join("Close Agent");
    std::fs::create_dir_all(&install).expect("install dir");
    // The OLD binary.
    let old = install.join("Close Agent");
    std::fs::write(&old, "#!/bin/sh\necho old\n").expect("old bin");
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).expect("chmod old");

    let staged = tmp.join(".close-update-staging/pkg/new");
    std::fs::create_dir_all(&staged).expect("staged dir");
    let paths = tmp_paths(tmp);
    paths.ensure().expect("update dir");
    let boot = paths.boot_marker("1.3.5");
    let new = staged.join("Close Agent");
    if healthy {
        std::fs::write(&new, format!("#!/bin/sh\necho ok > '{}'\n", boot.display())).expect("new bin");
    } else {
        // Boots, does not report health: the helper must roll back.
        std::fs::write(&new, "#!/bin/sh\nexit 0\n").expect("new bin");
    }
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).expect("chmod new");
    std::fs::write(staged.join("payload.txt"), b"1.3.5").expect("payload");

    let plan = InstallPlan {
        kind: PackageKind::PortableZip,
        install_root: install.clone(),
        staged,
        version: "1.3.5".into(),
        old_version: "1.3.4".into(),
        pid: 999_999, // cannot exist -> the wait loop exits immediately
        log: paths.install_log(),
        boot_marker: boot.clone(),
        failed_marker: paths.failure_marker("1.3.5"),
        boot_timeout: 2,
    };
    (plan, install, boot)
}

#[cfg(unix)]
fn run_script(plan: &InstallPlan) -> std::process::ExitStatus {
    let dir = tempfile::tempdir().expect("script dir");
    let path = dir.path().join("apply.sh");
    std::fs::write(&path, script_sh(plan)).expect("write helper");
    std::process::Command::new("/bin/sh").arg(&path).status().expect("run helper")
}

#[cfg(unix)]
#[test]
fn the_helper_performs_a_real_swap_and_reports_healthy() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (plan, install, boot) = runnable_plan(tmp.path(), true);
    // Resolve the backup location BEFORE the swap: after it exists, `backup()`
    // deliberately returns a fresh timestamped name.
    let backup = plan.backup();
    let status = run_script(&plan);
    assert!(status.success(), "the helper must exit 0 on a healthy boot (log: {:?})", std::fs::read_to_string(&plan.log));
    assert_eq!(std::fs::read_to_string(install.join("payload.txt")).expect("new tree"), "1.3.5");
    assert!(backup.is_dir(), "the old tree is kept as the backup");
    assert!(boot.exists(), "the new build wrote the marker");
    assert!(!plan.staging_root().exists(), "the staging copy is cleaned up after success");
    let log = std::fs::read_to_string(&plan.log).expect("log");
    assert!(log.contains("writability probe ok"), "{log}");
    assert!(log.contains("healthy: boot marker found"), "{log}");
}

#[cfg(unix)]
#[test]
fn the_helper_rolls_back_when_the_new_build_never_reports_health() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (plan, install, boot) = runnable_plan(tmp.path(), false);
    let status = run_script(&plan);
    assert_eq!(status.code(), Some(10), "boot timeout is exit 10 (log: {:?})", std::fs::read_to_string(&plan.log));
    assert!(!install.join("payload.txt").exists(), "the failed new tree is removed");
    assert!(install.join("Close Agent").is_file(), "the old build is back in place");
    assert!(!plan.backup().exists(), "the backup was renamed back");
    assert!(!boot.exists());
    let failed = std::fs::read_to_string(&plan.failed_marker).expect("failure marker");
    assert!(failed.contains("boot-timeout"), "{failed}");
    assert!(!plan.staging_root().exists(), "a rollback also cleans the staging copy");
}

// v4.4.0: a .app install tree is not Linux's shape (an AppImage is a FILE,
// see native_kind()), so these four plan/stage tests are unix-macOS/Windows.
#[cfg(not(target_os = "linux"))]
#[test]
fn a_build_that_is_not_an_install_tree_refuses_to_install_itself() {
    // `cargo tauri dev` / a standalone `close-gui` runs from a plain directory:
    // swapping that for a .app bundle would be nonsense, so planning must fail
    // with a clear reason instead of producing a destructive helper.
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new().add("Close Agent.app/x", b"x", regular(0o644), false).finish();
    let (svc, _t, _app) = service_with(tmp.path(), &payload, "app-bundle-zip");
    svc.check_now(true);
    svc.download(platform_key()).expect("stage");
    let exe = tmp.path().join("close-gui");
    std::fs::write(&exe, b"binary").expect("fake exe");
    svc.set_install_root(exe);
    let err = svc.prepare_install().expect_err("a bare binary is not an install tree");
    assert!(matches!(err, UpdateError::NotAnInstallTree(_)), "{err}");
    assert!(err.to_string().contains("not an application directory"), "{err}");
    assert!(!svc.paths().install_lock().exists(), "a refused plan must not leave the install lock behind");
}

/// v3.1.2 (P2-14): planning must NOT report the helper as started — the
/// state machine only reaches Relaunching after spawn_helper really succeeded.
// v4.4.0: a .app install tree is not Linux's shape (an AppImage is a FILE,
// see native_kind()), so these four plan/stage tests are unix-macOS/Windows.
#[cfg(not(target_os = "linux"))]
#[test]
fn p2_14_prepare_install_does_not_advance_to_relaunching_before_the_helper_is_spawned() {
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new()
        .add("Close Agent.app/Contents/MacOS/Close Agent", b"new binary", regular(0o755), false)
        .finish();
    let (svc, _t, _app) = service_with(tmp.path(), &payload, "app-bundle-zip");
    svc.check_now(true);
    svc.download(platform_key()).expect("download + stage");
    assert_eq!(svc.status().state, UpdateState::Installing);
    let _prepared = svc.prepare_install().expect("plan");
    assert_eq!(
        svc.status().state,
        UpdateState::Installing,
        "prepare_install advanced to relaunching before the helper was spawned"
    );
}

/// v3.1.2 (P2-14): a failed hand-over must leave the busy state so the next
/// check / retry is not blocked for the rest of the process.
// v4.4.0: a .app install tree is not Linux's shape (an AppImage is a FILE,
// see native_kind()), so these four plan/stage tests are unix-macOS/Windows.
#[cfg(not(target_os = "linux"))]
#[test]
fn p2_14_failed_handover_leaves_the_busy_state_and_allows_a_new_check() {
    let tmp = tempfile::tempdir().expect("tmp");
    let payload = ZipBuilder::new()
        .add("Close Agent.app/Contents/MacOS/Close Agent", b"new binary", regular(0o755), false)
        .finish();
    let (svc, _t, _app) = service_with(tmp.path(), &payload, "app-bundle-zip");
    svc.check_now(true);
    svc.download(platform_key()).expect("download + stage");
    let _prepared = svc.prepare_install().expect("plan");
    svc.record_helper_started();
    assert_eq!(svc.status().state, UpdateState::Relaunching, "a real hand-over reaches Relaunching");
    svc.abort_install("could not spawn helper");
    let st = svc.status();
    assert!(!st.state.is_busy(), "state stayed busy after a failed hand-over: {:?}", st.state);
    assert_eq!(st.error.as_deref(), Some("could not spawn helper"));
    let after = svc.check_now(true);
    assert!(
        !after.state.is_busy(),
        "a later update check is blocked by a stale busy state: {:?}",
        after.state
    );
}
