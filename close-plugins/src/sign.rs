//! Plugin signing (T1-1): detached ed25519 signatures over the wasm bytes.
//!
//! **Private-key policy (hard requirement):** the signing private key is NEVER
//! generated into, written to, or committed in this repository. It lives on the
//! user's own machine at
//! `~/.close-code/plugins/keys/id_ed25519` (created by `close plugin keygen`).
//! Only public keys enter the trust list `~/.close-code/plugins/trusted_keys/`
//! (or the optional embedded constant below). `close plugin add` installs a
//! plugin only if a detached signature verifies against a trusted key.
//!
//! Scheme: sign `blake3(wasm)` with ed25519; the 64-byte signature is stored as
//! hex in `<file>.sig`. blake3 also gives fast integrity checking.

use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey, Verifier};

/// Identity/keys for the plugin trust chain live here (outside the repo).
pub fn keys_dir() -> PathBuf {
    crate::plugins_dir().join("keys")
}
pub fn private_key_path() -> PathBuf {
    keys_dir().join("id_ed25519")
}
pub fn public_key_path() -> PathBuf {
    keys_dir().join("id_ed25519.pub")
}
pub fn trusted_keys_dir() -> PathBuf {
    crate::plugins_dir().join("trusted_keys")
}

/// Optional built-in trust anchor (hex-encoded ed25519 public key).
/// `None` by default — trust comes from the user's own trust list. A private key
/// is never embedded.
pub const EMBEDDED_TRUSTED_PUBKEY: Option<&str> = None;

pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn to_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn parse_vk(hexstr: &str) -> Option<VerifyingKey> {
    let raw = from_hex(hexstr)?;
    let arr: [u8; 32] = raw.try_into().ok()?;
    VerifyingKey::from_bytes(&arr).ok()
}

/// All trusted public keys: the embedded anchor (if any) + the user trust list.
pub fn load_trusted_keys() -> Vec<VerifyingKey> {
    let mut out = Vec::new();
    if let Some(hexp) = EMBEDDED_TRUSTED_PUBKEY {
        if let Some(k) = parse_vk(hexp) {
            out.push(k);
        }
    }
    if let Ok(rd) = std::fs::read_dir(trusted_keys_dir()) {
        for e in rd.flatten() {
            if let Ok(text) = std::fs::read_to_string(e.path()) {
                if let Some(k) = parse_vk(&text) {
                    out.push(k);
                }
            }
        }
    }
    out
}

/// Verify a detached signature (hex, over `blake3(wasm)`) against `keys`.
pub fn verify_wasm(bytes: &[u8], sig_hex: &str, keys: &[VerifyingKey]) -> Result<(), String> {
    if keys.is_empty() {
        return Err(
            "no trusted plugin keys — run `close plugin keygen` (creates a key on this machine) \
             or drop a public key hex into ~/.close-code/plugins/trusted_keys/"
                .to_string(),
        );
    }
    let sig_bytes = from_hex(sig_hex).ok_or_else(|| "signature is not valid hex".to_string())?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| format!("malformed signature: {e}"))?;
    let digest = blake3::hash(bytes);
    for k in keys {
        if k.verify(digest.as_bytes(), &sig).is_ok() {
            return Ok(());
        }
    }
    Err("signature does not match any trusted plugin key".to_string())
}

/// Generate a keypair on THIS machine (never in the repo) and auto-trust it.
/// Returns the public key.
pub fn keygen() -> anyhow::Result<VerifyingKey> {
    std::fs::create_dir_all(keys_dir())?;
    std::fs::create_dir_all(trusted_keys_dir())?;
    if private_key_path().exists() {
        anyhow::bail!(
            "refusing to overwrite existing private key at {}",
            private_key_path().display()
        );
    }
    let mut sk_bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut sk_bytes);
    let sk = SigningKey::from_bytes(&sk_bytes);
    let vk = sk.verifying_key();
    std::fs::write(private_key_path(), to_hex(&sk.to_bytes()))?;
    let pubhex = to_hex(vk.as_bytes());
    std::fs::write(public_key_path(), &pubhex)?;
    std::fs::write(trusted_keys_dir().join(format!("{pubhex}.pub")), &pubhex)?;
    Ok(vk)
}

/// Sign a file with the local private key; returns the hex signature.
pub fn sign_file(path: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(path)?;
    sign_bytes(&bytes)
}

/// Sign arbitrary bytes with the local private key; returns the hex signature.
///
/// Same scheme as every other signature in the product: ed25519 over
/// `blake3(bytes)`. v3.0.6 uses it for a release manifest, whose canonical
/// document is what `close-core::update` verifies — one keypair policy for
/// plugins and updates means the user learns one key format.
pub fn sign_bytes(bytes: &[u8]) -> anyhow::Result<String> {
    let sk_hex = std::fs::read_to_string(private_key_path())
        .map_err(|_| anyhow::anyhow!("no private key at {} — run `close plugin keygen`", private_key_path().display()))?;
    let raw: [u8; 32] = from_hex(&sk_hex)
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid private key file at {}", private_key_path().display()))?;
    let sk = SigningKey::from_bytes(&raw);
    let sig = sk.sign(blake3::hash(bytes).as_bytes());
    Ok(to_hex(&sig.to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kp() -> SigningKey {
        let mut b = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut b);
        SigningKey::from_bytes(&b)
    }

    fn sig_for(sk: &SigningKey, data: &[u8]) -> String {
        to_hex(&sk.sign(blake3::hash(data).as_bytes()).to_bytes())
    }

    #[test]
    fn signature_round_trip() {
        let sk = kp();
        let data = b"\0asm fake plugin bytes";
        let sig = sig_for(&sk, data);
        assert!(verify_wasm(data, &sig, &[sk.verifying_key()]).is_ok());
    }

    #[test]
    fn tampered_byte_fails() {
        let sk = kp();
        let mut data = b"\0asm plugin payload".to_vec();
        let sig = sig_for(&sk, &data);
        data[3] ^= 0x01; // flip one byte
        let err = verify_wasm(&data, &sig, &[sk.verifying_key()]).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn wrong_key_fails() {
        let a = kp();
        let b = kp();
        let data = b"plugin";
        let sig = sig_for(&a, data);
        assert!(verify_wasm(data, &sig, &[b.verifying_key()]).is_err());
    }

    #[test]
    fn no_trusted_keys_is_rejected() {
        let sk = kp();
        let data = b"plugin";
        let sig = sig_for(&sk, data);
        let err = verify_wasm(data, &sig, &[]).unwrap_err();
        assert!(err.contains("no trusted plugin keys"), "{err}");
    }

    #[test]
    fn bad_hex_rejected() {
        let sk = kp();
        assert!(verify_wasm(b"x", "zzzz", &[sk.verifying_key()]).is_err());
    }
}
