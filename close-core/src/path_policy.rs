//! Unified path policy — ONE implementation of "is this path dangerous?"
//! and "are these two paths the same file?" for every file tool.
//!
//! Before v1.0.70 each tool carried its own copy:
//!
//! * `read_file` had the strict list (system roots, credential files).
//! * `smart_apply` had a weaker substring list that missed `C:\Windows`,
//!   `/System`, `/Library` and symlinked targets.
//! * `file_session` lower-cased every path on every OS, so `Foo.rs` and
//!   `foo.rs` collided on case-sensitive APFS/Linux.
//!
//! That divergence meant the same path could be refused by one tool and
//! accepted by another (audit B-06) and two distinct files could share one
//! session/CAS key (audit B-11). This module is the single source of truth.
//!
//! Policy is REFUSE-ONLY: dangerous paths are rejected with a reason. No
//! confirmation prompt is ever introduced here (invariant I1).

use std::path::{Component, Path, PathBuf};

/// Why a path is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathRefusal {
    /// OS / program directory (`C:\Windows`, `/System`, `/usr`, ...).
    SystemDirectory,
    /// Credential-bearing file (`.env`, `id_rsa`, `*.pem`, ...).
    Credentials,
}

impl PathRefusal {
    pub fn reason(&self) -> &'static str {
        match self {
            PathRefusal::SystemDirectory => "system directory",
            PathRefusal::Credentials => "credential file",
        }
    }
}

/// Segments that mark an OS / program directory. Compared against a
/// normalized, separator-uniform, lower-cased string that always carries a
/// leading `/` and a trailing `/`, so both `.../windows/` and a bare
/// `c:/windows` are matched.
/// Windows / program-directory segments.
///
/// v3.0.6 (P1): these used to be matched ANYWHERE in every path, so on POSIX an
/// ordinary project directory called `boot/`, `efi/` or `recovery/` was refused
/// as a "system directory" -- `src/boot/loader.rs` and `firmware/efi/vars.rs`
/// could not be written at all.
///
/// They are now matched ANYWHERE only when the path is Windows-SHAPED (`/c:/…`,
/// a UNC share, a WSL `/mnt/c/…`), and ROOT-ANCHORED otherwise: on POSIX
/// `/boot/` is the OS directory while `./boot/` is the project's own.
const WINDOWS_SEGMENTS: &[&str] = &[
    "/windows/",
    "/winnt/",
    "/system32/",
    "/syswow64/",
    "/winsxs/",
    "/pagefile.sys/",
    "/hiberfil.sys/",
    "/swapfile.sys/",
    "/program files/windowsapps/",
    "/programdata/microsoft/windows defender/",
    "/program files/",
    "/program files (x86)/",
    "/recovery/",
    "/$recycle.bin/",
    "/system volume information/",
    "/boot/",
    "/efi/",
    "/config.msi/",
];

/// macOS / Unix system roots. These are matched ROOT-ANCHORED only: a project
/// folder that happens to be called `system` or `library` must stay editable,
/// which a substring match would break.
const UNIX_ROOTS: &[&str] = &[
    "/etc/",
    "/private/etc/",
    "/private/var/",
    "/var/",
    "/usr/",
    "/bin/",
    "/sbin/",
    "/system/",
    "/library/",
    "/cores/",
    "/dev/",
];

/// Does this normalized path denote a Windows filesystem?
///
/// Three spellings reach a Windows volume from here:
///
/// * `/c:/windows/...`   a drive-letter path (native Windows, and `C:` normalizes
///                        to this);
/// * `//server/share/...` a UNC share;
/// * `/mnt/c/windows/...` a WSL mount of a lettered drive.
///
/// Only for these is a segment like `/windows/` an OS directory wherever it
/// appears. On a plain POSIX path the same segment is just a name.
fn is_windows_shaped(norm: &str) -> bool {
    let bytes = norm.as_bytes();
    // "/c:/"
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/'
    {
        return true;
    }
    // "//server/share/"
    if norm.starts_with("//") {
        return true;
    }
    // "/mnt/c/"
    if bytes.len() >= 7
        && norm.starts_with("/mnt/")
        && bytes[5].is_ascii_alphabetic()
        && bytes[6] == b'/'
    {
        return true;
    }
    false
}

/// Credential file names (lower-cased, exact).
const CREDENTIAL_NAMES: &[&str] = &[
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "known_hosts",
    ".netrc",
    ".pgpass",
    ".git-credentials",
];

/// Credential file suffixes (lower-cased).
const CREDENTIAL_SUFFIXES: &[&str] = &[
    ".pem", ".key", ".pfx", ".p12", ".keystore", ".jks", ".kdbx",
];

/// Normalize a path into a comparable string:
///
/// * `/` and `\` are unified to `/`
/// * `.` components are dropped and `..` is resolved lexically
/// * a Windows drive letter keeps its `c:` prefix but the string always starts
///   with `/`, so `C:\Windows\x` and `/c:/windows/x` compare equal
/// * the result always ends with `/` (unless it is just `/`) so segment
///   matching needs no special case
///
/// The comparison itself is case-insensitive: on Windows that matches NTFS, and
/// on POSIX system directories are spelled canonically, so lower-casing only
/// ever makes the guard STRICTER, never weaker.
pub fn normalize_for_match(path: &Path) -> String {
    let mut out = String::new();
    // Split a Windows drive prefix off so `C:foo` stays distinguishable.
    let raw = path.to_string_lossy().replace('\\', "/");
    // P2-65: a UNC spelling (`\\\\server\share\...` / `//server/share/...`)
    // must keep its leading double slash — Path::components collapses it to a
    // single '/', which made is_windows_shaped's UNC arm unreachable and let a
    // UNC `.../Windows/System32` path escape the Windows-segment check.
    let is_unc = raw.starts_with("//") && !raw.starts_with("///");
    let (prefix, rest) = match raw.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => {
            (Some(raw[..2].to_lowercase()), raw[2..].to_string())
        }
        _ => (None, raw.clone()),
    };
    if let Some(drive) = &prefix {
        out.push('/');
        out.push_str(drive);
    }
    for comp in Path::new(&rest).components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => {}
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(pos) = out.rfind('/') {
                    out.truncate(pos);
                }
            }
            Component::Normal(seg) => {
                out.push('/');
                out.push_str(&seg.to_string_lossy());
            }
        }
    }
    if is_unc && !out.starts_with("//") {
        out.insert(0, '/');
    }
    let mut s = out.to_lowercase();
    if !s.ends_with('/') {
        s.push('/');
    }
    if s.is_empty() {
        s.push('/');
    }
    s
}

/// Resolve symlinks as far as possible.
///
/// `canonicalize` fails for paths that do not exist yet (a file about to be
/// created), so fall back to canonicalizing the deepest existing ancestor and
/// re-appending the remainder. This keeps a symlinked parent directory from
/// smuggling a write into a protected tree.
pub fn resolve_real(path: &Path) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return c;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(c) = cur.canonicalize() {
            let mut out = c;
            for seg in tail.iter().rev() {
                out.push(seg);
            }
            return out;
        }
        match (cur.file_name().map(|s| s.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) if parent.as_os_str().len() > 0 => {
                tail.push(name);
                cur = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// True when the normalized path names a credential file.
pub fn is_credentials_path(norm: &str) -> bool {
    let name = norm.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if name.is_empty() {
        return false;
    }
    if CREDENTIAL_NAMES.contains(&name) {
        return true;
    }
    if name == ".env" || name.starts_with(".env.") {
        return true;
    }
    CREDENTIAL_SUFFIXES.iter().any(|suf| name.ends_with(suf))
}

/// Why `path` is refused, if it is.
///
/// Both the literal path and its symlink-resolved form are tested, so a symlink
/// pointing at `/System` cannot bypass the guard.
pub fn refusal(path: &Path) -> Option<PathRefusal> {
    let mut candidates = vec![normalize_for_match(path)];
    let real = resolve_real(path);
    let real_norm = normalize_for_match(&real);
    if real_norm != candidates[0] {
        candidates.push(real_norm);
    }
    for norm in &candidates {
        // macOS user scratch space lives under /var/folders (canonical
        // /private/var/folders). It is user-writable, not system-critical, so it
        // is exempt from the SYSTEM-DIRECTORY rule — but NOT from the credential
        // rule: a `.env` written into a temp dir is still a credential file.
        let is_scratch = norm.starts_with("/var/folders/")
            || norm.starts_with("/private/var/folders/");
        // v3.0.6 (P1): a Windows segment only means "the OS directory" when the
        // path is Windows-shaped. A POSIX path is compared root-anchored, so a
        // project's own `boot/` or `efi/` stays editable while `/boot/` does not.
        let windows_shaped = is_windows_shaped(norm);
        let hits_windows_segment = if windows_shaped {
            WINDOWS_SEGMENTS.iter().any(|seg| norm.contains(seg))
        } else {
            WINDOWS_SEGMENTS.iter().any(|seg| norm.starts_with(seg))
        };
        if !is_scratch
            && (hits_windows_segment || UNIX_ROOTS.iter().any(|root| norm.starts_with(root)))
        {
            return Some(PathRefusal::SystemDirectory);
        }
        if is_credentials_path(norm) {
            return Some(PathRefusal::Credentials);
        }
    }
    None
}

/// Convenience: is this path refused at all?
/// v3.0 R8-H4: does this path reach outside the workspace root once symlinks
/// are followed?
///
/// The OS sandbox confines CHILD processes; a tool that writes in-process (this
/// one) was not confined at all, so a symlink inside the workspace pointing at
/// a file outside it silently wrote through. The judgment is on the RESOLVED
/// path: a link is exactly the case where the written-to name lies about the
/// destination.
pub fn escapes_root(path: &Path, root: &Path) -> Option<PathBuf> {
    let real_root = resolve_real(root);
    let target = if path.exists() || path.symlink_metadata().is_ok() {
        resolve_real(path)
    } else {
        let parent = path.parent()?;
        resolve_real(parent).join(path.file_name()?)
    };
    if target.starts_with(&real_root) {
        None
    } else {
        Some(target)
    }
}

pub fn is_refused(path: &Path) -> bool {
    refusal(path).is_some()
}

/// The identity key for a path: two paths with the same key refer to the same
/// file.
///
/// Case handling follows the PLATFORM, not a global rule:
///
/// * Windows / macOS: NTFS and APFS are case-insensitive by default, so the key
///   is lower-cased. This is what makes "the user opened `Foo.rs`, the tool was
///   asked for `foo.rs`" resolve to one entry.
/// * Linux (and any other POSIX target): names are case-SENSITIVE, so the key
///   keeps its original case — `Foo.rs` and `foo.rs` are two different files and
///   must never share a session/CAS slot (audit B-11).
///
/// Separators are always unified so a key built from a `\`-path and one built
/// from a `/`-path still match on Windows.
pub fn identity_key(path: &Path) -> String {
    let resolved = path
        .canonicalize()
        .unwrap_or_else(|_| absolute_lexical(path));
    let s = resolved.to_string_lossy().replace('\\', "/");
    if cfg!(any(windows, target_os = "macos")) {
        s.to_lowercase()
    } else {
        s
    }
}

/// True when case differences are significant on this platform's filesystem.
pub fn is_case_sensitive_fs() -> bool {
    !cfg!(any(windows, target_os = "macos"))
}

/// Make a path absolute without touching the filesystem.
fn absolute_lexical(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => path.to_path_buf(),
    }
}

/// True when both paths resolve to the same file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    identity_key(a) == identity_key(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_system_dir_is_refused_with_backslashes() {
        assert_eq!(
            refusal(Path::new(r"C:\Windows\System32\drivers\etc\hosts")),
            Some(PathRefusal::SystemDirectory)
        );
    }

    #[test]
    fn windows_system_dir_is_refused_with_forward_slashes() {
        assert_eq!(
            refusal(Path::new("C:/Windows/System32/config/SAM")),
            Some(PathRefusal::SystemDirectory)
        );
    }

    #[test]
    fn windows_system_dir_is_refused_case_insensitively() {
        assert_eq!(
            refusal(Path::new(r"c:\wInDoWs\notepad.exe")),
            Some(PathRefusal::SystemDirectory)
        );
    }

    #[test]
    fn bare_windows_root_is_refused() {
        // No trailing separator: the segment matcher must still catch it.
        assert_eq!(
            refusal(Path::new(r"C:\Windows")),
            Some(PathRefusal::SystemDirectory)
        );
    }

    #[test]
    fn program_files_is_refused() {
        assert!(is_refused(Path::new(r"C:\Program Files\App\a.exe")));
    }

    #[test]
    fn macos_system_roots_are_refused() {
        for p in ["/System/Library/x", "/usr/bin/x", "/etc/hosts", "/Library/x"] {
            assert!(is_refused(Path::new(p)), "{p} must be refused");
        }
    }

    #[test]
    fn macos_var_folders_scratch_is_allowed() {
        // Temp files live here; blocking them breaks every tool that touches a
        // temp path.
        assert!(!is_refused(Path::new("/var/folders/xy/abc/T/close.txt")));
        assert!(!is_refused(Path::new("/private/var/folders/xy/abc/T/x.txt")));
    }

    #[test]
    fn ordinary_project_path_is_allowed() {
        assert!(!is_refused(Path::new("/Users/me/proj/src/main.rs")));
        assert!(!is_refused(Path::new(r"C:\Users\me\proj\src\main.rs")));
    }

    #[test]
    fn project_dir_named_system_is_not_falsely_refused() {
        // Only root-anchored system roots count; a project folder that happens
        // to be called "system" must stay editable.
        assert!(!is_refused(Path::new("/Users/me/work/system/mod.rs")));
    }

    #[test]
    fn env_and_key_files_are_refused() {
        for name in [".env", ".env.local", "id_rsa", "server.pem", "tls.key"] {
            let p = Path::new("/Users/me/proj").join(name);
            assert_eq!(
                refusal(&p),
                Some(PathRefusal::Credentials),
                "{name} must be refused"
            );
        }
    }

    #[test]
    fn any_dotenv_prefixed_file_is_refused() {
        // `.env.local`, `.env.production`, `.env.example` all hold (or may hold)
        // credentials. This matches the rule read_file has always applied.
        for name in [".env.local", ".env.production", ".env.example"] {
            let p = Path::new("/Users/me/proj").join(name);
            assert_eq!(refusal(&p), Some(PathRefusal::Credentials), "{name}");
        }
        // A file that merely CONTAINS "env" is not a credential file.
        assert!(!is_refused(Path::new("/Users/me/proj/env.md")));
        assert!(!is_refused(Path::new("/Users/me/proj/server-env.txt")));
    }

    #[test]
    fn parent_dir_components_are_resolved_lexically() {
        let norm = normalize_for_match(Path::new("/a/b/../c/./d.txt"));
        assert_eq!(norm, "/a/c/d.txt/");
    }

    #[test]
    fn identity_key_separator_unification() {
        // Both spellings of the same Windows path must produce one key.
        let a = identity_key(Path::new(r"C:\Users\me\Foo.rs"));
        let b = identity_key(Path::new("C:/Users/me/Foo.rs"));
        assert_eq!(a, b);
    }

    #[test]
    fn identity_key_follows_platform_case_semantics() {
        let upper = identity_key(Path::new("/tmp/Foo.rs"));
        let lower = identity_key(Path::new("/tmp/foo.rs"));
        if is_case_sensitive_fs() {
            assert_ne!(upper, lower, "POSIX must keep Foo.rs and foo.rs distinct");
        } else {
            assert_eq!(upper, lower, "case-insensitive FS folds the two together");
        }
    }

    #[test]
    fn same_file_is_reflexive() {
        let p = Path::new("/Users/me/proj/a.rs");
        assert!(same_file(p, p));
    }

    #[test]
    fn resolve_real_keeps_nonexistent_tail() {
        let mut p = std::env::temp_dir();
        p.push("close-agent-does-not-exist-xyz");
        p.push("deep");
        p.push("file.txt");
        let r = resolve_real(&p);
        assert!(r.ends_with("file.txt"), "tail must be preserved: {}", r.display());
    }
    // ---- v3.0.6 P1: a Windows segment is not a POSIX segment --------------

    /// The reported bug: a project directory called `boot/` was refused as a
    /// system directory, because `/boot/` was matched ANYWHERE on every path.
    #[cfg(unix)]
    #[test]
    fn a_project_directory_named_boot_or_efi_is_editable() {
        for p in [
            "/Users/me/proj/src/boot/loader.rs",
            "/Users/me/proj/firmware/efi/vars.rs",
            "/Users/me/proj/recovery/plan.md",
            "/Users/me/proj/tools/pagefile.sys/notes.txt",
        ] {
            assert!(!is_refused(Path::new(p)), "{p} is an ordinary project path");
        }
    }

    /// ...while the OS directories themselves are still refused, on every
    /// platform spelling.
    #[test]
    fn the_real_os_directories_are_still_refused() {
        for p in [
            "/boot/vmlinuz",
            "/efi/boot/bootx64.efi",
            r"C:\Windows\System32\x",
            "C:/Windows/System32/x",
            r"D:\Projects\app\boot\x.rs",
            "/mnt/c/Windows/System32/x",
        ] {
            assert_eq!(
                refusal(Path::new(p)),
                Some(PathRefusal::SystemDirectory),
                "{p} must still be refused"
            );
        }
    }

    /// A POSIX path is NOT Windows-shaped, and the three Windows spellings are.
    #[test]
    fn windows_shape_detection() {
        assert!(is_windows_shaped("/c:/windows/"));
        assert!(is_windows_shaped("//server/share/x/"));
        assert!(is_windows_shaped("/mnt/c/windows/"));
        assert!(!is_windows_shaped("/users/me/proj/boot/"));
        assert!(!is_windows_shaped("/boot/"));
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-65: Path::components collapsed "\\server\share" to "/server/share",
    /// so the UNC branch of is_windows_shaped was unreachable and a UNC
    /// Windows directory escaped the system-directory refusal.
    #[test]
    fn p2_65_unc_windows_paths_are_windows_shaped_and_refused() {
        let unc = normalize_for_match(Path::new(r"\\fileserver\share\Windows\System32\config"));
        assert!(unc.starts_with("//"), "UNC prefix lost: {unc}");
        assert_eq!(
            refusal(Path::new(r"\\fileserver\share\Windows\System32\config")),
            Some(PathRefusal::SystemDirectory)
        );
        // A plain project directory called boot/ stays editable. The POSIX
        // spelling of a relative project path only exists on a POSIX host.
        #[cfg(unix)]
        assert!(!is_refused(Path::new("src/boot/loader.rs")));
    }
}
