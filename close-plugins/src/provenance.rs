//! Provenance and source protection for local plugin installs.
//!
//! Local-first: there is no network fetch here. Every file-system path must
//! stay beneath its package root (lexical and canonical checks), sizes are
//! bounded, and package hashes / signatures are verified before anything is
//! written to the install directory.

use std::path::{Component, Path, PathBuf};

/// Hard ceiling for a market index document (4 MiB).
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;
/// Hard ceiling for one plugin artifact (32 MiB).
pub const MAX_PACKAGE_BYTES: u64 = 32 * 1024 * 1024;

/// Resolve a relative path beneath root, refusing every escape.
pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let rel = relative.trim();
    if rel.is_empty() {
        return Err("path must not be empty".into());
    }
    if rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\0') {
        return Err(format!("path '{rel}' must be relative"));
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(format!("path '{rel}' must be relative"));
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) => {}
            Component::CurDir => {}
            _ => return Err(format!("path '{rel}' must not contain '..' or a root prefix")),
        }
    }
    let joined = root.join(rel_path);
    // P2-7: canonicalization failures are errors, never a silent `Ok(joined)`.
    // The root must exist and the deepest existing ancestor of the target must
    // canonicalize; otherwise containment cannot be proven, so we fail closed.
    let root_real = root
        .canonicalize()
        .map_err(|e| format!("package root '{}' cannot be resolved: {e}", root.display()))?;
    let mut probe = joined.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name().map(|n| n.to_os_string()) else {
            return Err(format!("path '{rel}' cannot be resolved beneath its package root"));
        };
        tail.push(name);
        if !probe.pop() {
            return Err(format!("path '{rel}' cannot be resolved beneath its package root"));
        }
    }
    let real = probe
        .canonicalize()
        .map_err(|e| format!("path '{rel}' cannot be verified: {e}"))?;
    if !real.starts_with(&root_real) {
        return Err(format!("path '{rel}' resolves outside its package root"));
    }
    let mut out = real;
    for part in tail.iter().rev() {
        out.push(part);
    }
    Ok(out)
}

/// Hex-encoded blake3 of bytes.
pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Hex-encoded SHA-256 of bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verify one artifact against the expected hashes in the index.
pub fn verify_integrity(
    bytes: &[u8],
    expected_blake3: Option<&str>,
    expected_sha256: Option<&str>,
    require_any: bool,
) -> Result<(), String> {
    if expected_blake3.is_none() && expected_sha256.is_none() {
        return if require_any {
            Err("package has no integrity hash; refusing an unverifiable source".into())
        } else {
            Ok(())
        };
    }
    if let Some(want) = expected_blake3.filter(|s| !s.trim().is_empty()) {
        if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("blake3 integrity must be 64 hex characters".into());
        }
        if !constant_time_eq(&blake3_hex(bytes), want) {
            return Err("blake3 mismatch".into());
        }
    }
    if let Some(want) = expected_sha256.filter(|s| !s.trim().is_empty()) {
        if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("sha256 integrity must be 64 hex characters".into());
        }
        if !constant_time_eq(&sha256_hex(bytes), want) {
            return Err("sha256 mismatch".into());
        }
    }
    Ok(())
}

/// True when an id is safe as a single path component for installs.
pub fn safe_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_blocks_escapes_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("close-prov-{}-{}", std::process::id(), blake3_hex(b"x")));
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        assert!(safe_join(&dir, "pkg/file.txt").unwrap().starts_with(dir.canonicalize().unwrap()));
        assert!(safe_join(&dir, "../outside").is_err());
        assert!(safe_join(&dir, "/etc/passwd").is_err());
        assert!(safe_join(&dir, "pkg/../../x").is_err());
        #[cfg(unix)]
        {
            let outside = std::env::temp_dir().join(format!("close-prov-out-{}-{}", std::process::id(), blake3_hex(b"out")));
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("pkg/link")).unwrap();
            assert!(safe_join(&dir, "pkg/link/secret").is_err());
        }
        // P2-7: a missing/unresolvable root must be an error, not Ok(joined).
        let missing = dir.join("does-not-exist");
        assert!(safe_join(&missing, "file.txt").is_err(), "missing root must fail closed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn integrity_verification_detects_mismatch_and_requires_a_hash() {
        let bytes = b"hello plugin";
        let b3 = blake3_hex(bytes);
        let s2 = sha256_hex(bytes);
        assert_eq!(b3.len(), 64);
        assert_eq!(s2.len(), 64);
        assert!(verify_integrity(bytes, Some(&b3), Some(&s2), true).is_ok());
        assert!(verify_integrity(bytes, Some(&b3), None, true).is_ok());
        assert!(verify_integrity(bytes, Some(&"0".repeat(64)), None, true).unwrap_err().contains("blake3 mismatch"));
        assert!(verify_integrity(bytes, None, Some(&"0".repeat(64)), true).unwrap_err().contains("sha256 mismatch"));
        assert!(verify_integrity(bytes, None, None, true).is_err());
        assert!(verify_integrity(bytes, None, None, false).is_ok());
        assert!(verify_integrity(bytes, Some("zz"), None, true).is_err());
    }

    #[test]
    fn plugin_ids_are_safe_and_bounded() {
        assert!(safe_plugin_id("hello-plugin_1"));
        assert!(!safe_plugin_id("../evil"));
        assert!(!safe_plugin_id("Upper"));
        assert!(!safe_plugin_id(""));
    }
}
