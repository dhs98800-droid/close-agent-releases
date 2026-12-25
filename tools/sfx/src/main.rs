use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAGIC: &[u8; 8] = b"CLSFX001";

fn fail(msg: &str) -> ! {
    eprintln!("[close-sfx] {msg}");
    std::process::exit(1);
}

/// Map an archive entry name onto a path relative to the destination.
///
/// The archive has a single top-level folder ("Close Agent 1.0.x/"), which is
/// stripped so the payload lands directly in `dest`. Everything after that must
/// be a plain relative path, component by component: `..`, a root, or a
/// drive/UNC prefix means the entry is dropped, not sanitised. Joining a path
/// with an absolute one returns the absolute one, so a "sanitised" absolute
/// entry would still write outside the destination.
fn safe_relative(raw: &str) -> Option<PathBuf> {
    // Archive names use either separator depending on who built it.
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty() {
        return None;
    }
    // Absolute shapes first: a root (`/etc/x`), a UNC share (`//server/x`) and a
    // drive path (`C:/x`) all either escape the destination or mean nothing in a
    // payload. Checked on the raw text so the rule is the same on every host.
    if normalized.starts_with('/') {
        return None;
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    // Then every component: `..` is refused wherever it appears, `.` and empty
    // components are dropped.
    let mut parts: Vec<&str> = Vec::new();
    for component in normalized.split('/') {
        match component {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    // A trailing separator is a directory entry. The top-level folder maps to the
    // destination itself, so nothing is written for it.
    if normalized.ends_with('/') {
        return None;
    }
    // The archive wraps everything in one top-level folder ("Close Agent 1.0.x/");
    // a name that is already relative to the payload root is kept as one file.
    let rel = if parts.len() > 1 { &parts[1..] } else { &parts[..] };
    Some(PathBuf::from(rel.join("/")))
}

fn dest_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let d = base.join("CloseAgent").join("1.0.69");
    let _ = fs::create_dir_all(&d);
    d
}

/// WebView2 Runtime client GUID used by the Evergreen installer.
// Only the Windows branch of `webview2_installed` reads this; the constant
// is otherwise dead on a macOS/Linux host, which is where `cargo check`
// usually runs.
#[cfg_attr(not(windows), allow(dead_code))]
const WV2_CLIENT_GUID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

/// True when the Microsoft Edge WebView2 Runtime is already installed.
///
/// The Evergreen runtime registers itself under `EdgeUpdate\Clients`; the
/// `pv` (product version) value is present only on a completed install. The
/// 64-bit registry view is checked first because that is where the x64
/// runtime registers itself, then the 32-bit view (which is where a 32-bit
/// host or an x86 runtime registers), then the per-user view.
#[cfg(windows)]
fn webview2_installed() -> bool {
    for hive in [
        r"HKLM\SOFTWARE\WOW6432Node",
        r"HKLM\SOFTWARE",
        r"HKCU\SOFTWARE",
    ] {
        let key = format!(r"{hive}\Microsoft\EdgeUpdate\Clients\{WV2_CLIENT_GUID}");
        let ok = Command::new("reg")
            .args(["query", &key, "/v", "pv"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return true;
        }
    }
    for base in [
        r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application",
        r"C:\Program Files\Microsoft\EdgeWebView\Application",
    ] {
        if Path::new(base).is_dir() {
            return true;
        }
    }
    false
}

#[cfg(not(windows))]
fn webview2_installed() -> bool {
    true
}

/// Install the bundled WebView2 Evergreen Standalone Installer when the
/// runtime is missing.
///
/// The installer ships inside the payload (`WebView2/MicrosoftEdgeWebView2RuntimeInstallerX64.exe`),
/// so this works fully OFFLINE — no download, no bootstrapper, no network.
/// That is what makes the single-file exe dependency-self-contained: a clean
/// Windows machine with no WebView2 (bare Win10 LTSC, stripped OEM images,
/// offline intranet machines) still gets a working app.
fn ensure_webview2(dest: &Path) {
    if webview2_installed() {
        return;
    }
    let installer = dest.join("WebView2").join("MicrosoftEdgeWebView2RuntimeInstallerX64.exe");
    if !installer.is_file() {
        eprintln!(
            "[close-sfx] WebView2 Runtime is missing and no bundled installer was found at {}",
            installer.display()
        );
        return;
    }
    eprintln!("[close-sfx] WebView2 Runtime not found — installing the bundled copy (offline)...");
    match Command::new(&installer)
        .args(["/silent", "/install"])
        .status()
    {
        Ok(st) if st.success() => {
            eprintln!("[close-sfx] WebView2 Runtime installed.");
        }
        Ok(st) => {
            eprintln!("[close-sfx] WebView2 installer exited with {st}.");
        }
        Err(e) => {
            eprintln!("[close-sfx] WebView2 installer could not be started: {e}");
        }
    }
}

fn main() {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => fail(&format!("cannot locate self: {e}")),
    };
    let mut f = match fs::File::open(&exe) {
        Ok(f) => f,
        Err(e) => fail(&format!("cannot open self: {e}")),
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < 16 {
        fail("payload missing");
    }
    if f.seek(SeekFrom::End(-16)).is_err() {
        fail("payload missing");
    }
    let mut tail = [0u8; 16];
    if f.read_exact(&mut tail).is_err() {
        fail("payload missing");
    }
    if &tail[0..8] != MAGIC {
        fail("payload missing");
    }
    // v1.0.94: `plen` comes from the file's own trailer, i.e. from whoever
    // built (or tampered with) the executable. `16 + plen` overflowed for a
    // crafted near-u64::MAX value (panic in debug, wraparound in release that
    // then let the subtraction below underflow). Checked arithmetic turns a
    // malformed exe into a clean error instead.
    let plen_u64 = u64::from_le_bytes(tail[8..16].try_into().unwrap());
    let Some(total) = plen_u64.checked_add(16) else {
        fail("payload corrupted");
    };
    if plen_u64 == 0 || (len as u64) < total {
        fail("payload corrupted");
    }
    let plen = plen_u64 as usize;
    let start = (len as u64 - total) as usize;
    if f.seek(SeekFrom::Start(start as u64)).is_err() {
        fail("payload corrupted");
    }
    let mut payload = vec![0u8; plen];
    if f.read_exact(&mut payload).is_err() {
        fail("payload corrupted");
    }

    let dest = dest_dir();
    let mut ar = match zip::ZipArchive::new(Cursor::new(payload)) {
        Ok(a) => a,
        Err(e) => fail(&format!("payload is not a valid archive: {e}")),
    };

    for i in 0..ar.len() {
        let mut entry = match ar.by_index(i) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let raw = entry.name().to_string();
        // Only a plain relative path may be written. Absolute entries, drive/
        // UNC prefixes and `..` are dropped: `dest.join("/etc/x")` is "/etc/x",
        // so an absolute name used to discard `dest` entirely and write wherever
        // the archive said (KRN-020).
        let Some(rel) = safe_relative(&raw) else {
            continue;
        };
        let out = dest.join(&rel);
        // Belt and braces: whatever the name looked like, the target must stay
        // inside the destination directory.
        if !out.starts_with(&dest) {
            continue;
        }
        if entry.is_dir() {
            let _ = fs::create_dir_all(&out);
            continue;
        }
        if let Some(p) = out.parent() {
            let _ = fs::create_dir_all(p);
        }
        let mut o = match fs::File::create(&out) {
            Ok(o) => o,
            Err(_) => continue,
        };
        let _ = io::copy(&mut entry, &mut o);
        // Preserve the executable bit from the archive (Unix attrs); on Windows
        // this is a no-op, but it keeps the macOS test path faithful.
        if let Some(mode) = entry.unix_mode() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode));
            }
            #[cfg(not(unix))]
            let _ = mode;
        }
    }

    let target = dest.join("Close Agent.exe");
    if !target.is_file() {
        fail("extracted app missing");
    }
    // Make sure the WebView2 runtime exists before the GUI starts — the
    // bundled installer is used, so this works without network access.
    ensure_webview2(&dest);
    match Command::new(&target).spawn() {
        Ok(_) => {}
        Err(e) => fail(&format!("cannot launch app: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(raw: &str) -> Option<String> {
        safe_relative(raw).map(|p| p.to_string_lossy().replace('\\', "/"))
    }

    #[test]
    fn a_normal_entry_loses_only_the_top_folder() {
        assert_eq!(kept("Close Agent 1.0.69/close.exe").as_deref(), Some("close.exe"));
        assert_eq!(kept("Close Agent 1.0.69/python/python.exe").as_deref(), Some("python/python.exe"));
        // A payload without a wrapping folder still works.
        assert_eq!(kept("close.exe").as_deref(), Some("close.exe"));
        // "." components vanish, then the wrapper folder is dropped.
        assert_eq!(kept("./a/./b.txt").as_deref(), Some("b.txt"));
    }

    /// KRN-020: `..` at any depth is dropped, not normalised.
    #[test]
    fn traversal_entries_are_dropped() {
        assert_eq!(kept("../evil.txt"), None);
        assert_eq!(kept("Close Agent 1.0.69/../evil.txt"), None);
        assert_eq!(kept("Close Agent 1.0.69/a/../../evil.txt"), None);
        assert_eq!(kept("a/.."), None);
        assert_eq!(kept("\\..\\evil.txt"), None);
    }

    /// KRN-020: an absolute entry used to replace `dest` outright, because
    /// `Path::join` with an absolute path ignores the base.
    #[test]
    fn absolute_and_prefixed_entries_are_dropped() {
        assert_eq!(kept("/etc/cron.d/evil"), None);
        // Not absolute: an empty component is dropped, so it lands inside dest.
        assert_eq!(kept("Close Agent 1.0.69//etc/evil").as_deref(), Some("etc/evil"));
        assert_eq!(kept("C:/Windows/system32/evil.dll"), None);
        assert_eq!(kept("\\\\server\\share\\evil.exe"), None);
    }

    #[test]
    fn a_bare_top_folder_is_not_written() {
        assert_eq!(kept("Close Agent 1.0.69/"), None);
        assert_eq!(kept(""), None);
        assert_eq!(kept("/"), None);
    }
}

