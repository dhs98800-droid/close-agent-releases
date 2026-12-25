//! Platform utilities.

/// Suppress the Windows console window that flashes when a GUI-subsystem
/// parent spawns a console-subsystem child (cargo, python, powershell, …)
/// without `CREATE_NO_WINDOW`. Pipe/`Stdio::null()` alone does not prevent
/// Windows from allocating a new console for the child.
#[cfg(windows)]
pub fn hide_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
pub fn hide_console(_cmd: &mut std::process::Command) {}

/// Write `bytes` to `path` **atomically**.
///
/// v1.0.72 (audit P0-5): `write_file` and `edit_file` used to call
/// `std::fs::write`, which truncates the destination in place. A crash, a power
/// loss or a full disk in the middle of that call left a half-written file on
/// disk — while the journal had already recorded the change as undoable, so the
/// undo snapshot and the file on disk disagreed.
///
/// The sequence is the standard one: write a sibling temp file, flush it to the
/// platter, then `rename` over the target. `rename` is atomic within a
/// filesystem, so a reader either sees the old file or the new one, never a
/// prefix of the new one.
///
/// Permissions are preserved: `rename` swaps the inode, so a file that was
/// executable (a shell script, a git hook) or had a restricted mode would
/// otherwise silently come back as `0644`.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };

    #[cfg(unix)]
    let prior_mode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| m.mode() & 0o7777)
    };

    // Unique temp name next to the target, so `rename` stays intra-filesystem.
    // v3.0.6 (P2): the temp name was `.<stem>.close-tmp-<pid>-<nanos>`. A file
    // name near NAME_MAX (255 bytes) pushed the temp name over the limit, so
    // `File::create` failed with "File name too long" and the write could never
    // succeed -- the only way to save such a file was to shorten its name.
    // The stem is cut so the whole temp name always fits, on a CHAR boundary.
    let stem = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "close".to_string());
    let stem: String = {
        const ROOM: usize = 160; // well under NAME_MAX once the suffix is added
        if stem.len() <= ROOM {
            stem
        } else {
            let mut cut = ROOM;
            while cut > 0 && !stem.is_char_boundary(cut) {
                cut -= 1;
            }
            stem[..cut].to_string()
        }
    };
    let unique = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::from(d.subsec_nanos()) ^ d.as_secs())
            .unwrap_or(0);
        format!(".{}.close-tmp-{}-{}", stem, std::process::id(), nanos)
    };
    let tmp = parent.join(unique);

    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        // `sync_all` makes the rename *durable* rather than merely ordered:
        // without it the data blocks may still sit in page cache when the
        // directory entry starts pointing at them.
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        if let Some(mode) = prior_mode {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        }
        std::fs::rename(&tmp, path)
    })();

    if result.is_err() {
        // Best-effort cleanup; the original file is untouched at this point.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// True when `path` already exists and is a symlink. Used by the writers to
/// refuse the atomic path: renaming over a symlink replaces the *link*, not the
/// file it points at, which is not what the caller asked for.
/// Take a mutex, recovering from poisoning instead of panicking.
///
/// A `Mutex` is poisoned only when a thread panics *while holding it*. The
/// data itself is usually still structurally sound; refusing to touch it turns
/// one panic into a permanent outage of whatever the lock guards. Several of
/// our locks guard process-wide services — the child-process registry used by
/// Stop/timeout killing, and the per-task read baseline used by the edit
/// conflict check — where "poisoned forever" means the feature silently stops
/// working for the rest of the session.
///
/// Recovery is the right trade here because every critical section is a short,
/// self-contained map/list update: a panic can leave it *incomplete*, never
/// half-mutated in a way that violates the type's invariants.
pub fn lock_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Percent-encode the characters that would end a markdown link destination
/// early. Path separators are deliberately left alone so the value still reads
/// as a path in the transcript.
///
/// v1.0.94 — this used to be the raw filesystem path. A destination containing
/// a space (`/Users/me/My Documents/x.png`, i.e. most real macOS folders) made
/// the whole image line parse as literal text instead of an `<img>`: the model
/// copied the line into its prose and the user saw `![cap](/Users/me/My` — the
/// exact "the picture came through as text" report.
pub fn markdown_image_dest(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for ch in path.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '"' => out.push_str("%22"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '`' => out.push_str("%60"),
            c => out.push(c),
        }
    }
    out
}

/// Alt text for a markdown image. `]` closes the alt span, so it must be
/// escaped or the image never becomes an `<img>`.
pub fn markdown_alt(caption: &str) -> String {
    let mut out = String::with_capacity(caption.len() + 4);
    for ch in caption.chars() {
        match ch {
            ']' => out.push_str("\\]"),
            '[' => out.push_str("\\["),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}

pub fn is_symlink(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Decode captured bytes (process output, source files) to text with a single
/// consistent policy everywhere:
///   1. strip a UTF-8 BOM,
///   2. accept valid UTF-8,
///   3. otherwise fall back to GB18030 (superset of GBK/GB2312 — what Chinese
///      Windows consoles and legacy source files emit).
///
/// This removes the "mojibake" class of bugs where `from_utf8_lossy` turned a GBK
/// console page into U+FFFD. Never fails.
pub fn decode_text(bytes: &[u8]) -> String {
    // P2-56: UTF-16 text with a BOM is text, not binary. decode_text used to
    // hand it to the UTF-8/GB18030 path, which turned every other byte into a
    // NUL or a replacement character.
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(rest);
        return cow.into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(rest);
        return cow.into_owned();
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let (cow, _, _) = encoding_rs::GB18030.decode(bytes);
            cow.into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    // ---- v3.0.6 P2: the temp name must fit, and the env must not panic ----

    /// A file name near NAME_MAX (255) used to produce a temp name that could
    /// never be created, so the write always failed with "File name too long".
    #[test]
    fn write_atomic_handles_a_name_at_the_length_limit() {
        let dir = scratch("longname");
        let long = "a".repeat(240);
        let path = dir.join(&long);
        write_atomic(&path, b"payload").expect("a 240-byte file name must be writable");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "payload");
        // No temp file is left behind.
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("close-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `env::vars()` panics on a non-Unicode variable, which took down every
    /// hook and MCP start. The names are read lossily now.
    #[test]
    fn scrub_secret_env_survives_a_non_unicode_variable() {
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let _g = crate::test_support::lock_env();
            let key = OsStr::from_bytes(b"CLOSE_TEST_BAD_KEY\xff");
            std::env::set_var(key, OsStr::from_bytes(b"\xff\xfe"));
            std::env::set_var("CLOSE_TEST_API_KEY", "secret");
            let mut cmd = std::process::Command::new("true");
            scrub_secret_env(&mut cmd); // must not panic
            std::env::remove_var(key);
            std::env::remove_var("CLOSE_TEST_API_KEY");
            let env: Vec<_> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().to_string(), v.is_none()))
                .collect();
            assert!(
                env.iter().any(|(k, removed)| k == "CLOSE_TEST_API_KEY" && *removed),
                "the credential must still be removed"
            );
        }
    }
    #[test]
    fn decode_text_utf8_and_bom() {
        assert_eq!(decode_text("hello \u{4f60}\u{597d}".as_bytes()), "hello \u{4f60}\u{597d}");
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice("hi".as_bytes());
        assert_eq!(decode_text(&with_bom), "hi");
    }

    #[test]
    fn decode_text_gbk_fallback() {
        // The CJK sample below, encoded in GBK, is C4 E3 BA C3 — invalid UTF-8.
        let gbk = [0xC4u8, 0xE3, 0xBA, 0xC3];
        assert_eq!(decode_text(&gbk), "\u{4f60}\u{597d}");
    }

    // ---- v1.0.72 (audit P0-5): atomic write -------------------------------

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close-util-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_atomic_replaces_content() {
        let dir = scratch("replace");
        let f = dir.join("a.txt");
        std::fs::write(&f, b"old contents").unwrap();
        write_atomic(&f, b"new").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        // No temp file may survive a successful write.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("close-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file leaked: {leftovers:?}");
    }

    #[test]
    fn write_atomic_creates_missing_file() {
        let dir = scratch("create");
        let f = dir.join("brand-new.txt");
        write_atomic(&f, b"hello").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"hello");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let f = dir.join("hook.sh");
        std::fs::write(&f, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_atomic(&f, b"#!/bin/sh\necho hi\n").unwrap();
        let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "executable bit lost across rename");
    }

    #[test]
    fn is_symlink_detects_links() {
        let dir = scratch("symlink");
        let target = dir.join("real.txt");
        std::fs::write(&target, b"x").unwrap();
        assert!(!is_symlink(&target));

        #[cfg(unix)]
        {
            let link = dir.join("link.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(is_symlink(&link));
        }
    }

    // ── v1.0.94 markdown-image encoding ───────────────────────────────────
    #[test]
    fn markdown_dest_encodes_only_what_breaks_a_link() {
        // A normal path is untouched.
        assert_eq!(markdown_image_dest("/a/b/c.png"), "/a/b/c.png");
        // Directories with spaces are the common macOS shape and used to end
        // the markdown destination early, turning the picture into literal text.
        assert_eq!(
            markdown_image_dest("/Users/me/My Documents/x.png"),
            "/Users/me/My%20Documents/x.png"
        );
        // Characters that close the destination or start a fragment/query.
        assert_eq!(markdown_image_dest("/a/x(1).png"), "/a/x%281%29.png");
        assert_eq!(markdown_image_dest("/a/x#1.png"), "/a/x%231.png");
        assert_eq!(markdown_image_dest("/a/x?1.png"), "/a/x%3F1.png");
        assert_eq!(markdown_image_dest("/a/<x>.png"), "/a/%3Cx%3E.png");
        // Path separators stay readable.
        assert!(markdown_image_dest("/a/b.png").contains('/'));
    }

    #[test]
    fn markdown_alt_escapes_the_brackets_that_end_it() {
        assert_eq!(markdown_alt("plain"), "plain");
        assert_eq!(markdown_alt("a]b"), "a\\]b");
        assert_eq!(markdown_alt("a[b"), "a\\[b");
        assert_eq!(markdown_alt("a\\b"), "a\\\\b");
        // Parentheses inside alt are harmless (only `]` closes the span).
        assert_eq!(markdown_alt("q3 (rev)"), "q3 (rev)");
    }
}

/// Raise the soft RLIMIT_NOFILE towards the hard limit (capped).
///
/// v1.0.91: the default soft limit on macOS is **256**. Every tokio worker
/// holds a few descriptors (kqueue, pipes, eventfd), the HTTP server holds one
/// per connection, and each running tool/sub-agent opens its own. Once the soft
/// limit is reached, `runtime build` / socket accept / file open all fail with
/// `TooManyOpenFiles` — and the failure surfaces as an opaque
/// "failed to create runtime", not as "out of file descriptors".
///
/// Raising the soft limit is unprivileged (it only moves cur towards max), so
/// this is safe to call unconditionally. Best-effort: any error is ignored.
#[cfg(unix)]
pub fn raise_fd_limit() {
    // RLIMIT_NOFILE differs between Darwin and the Linux ABI.
    #[cfg(target_os = "macos")]
    const RLIMIT_NOFILE: i32 = 8;
    #[cfg(not(target_os = "macos"))]
    const RLIMIT_NOFILE: i32 = 7;

    #[repr(C)]
    struct RLimit {
        rlim_cur: u64,
        rlim_max: u64,
    }

    extern "C" {
        fn getrlimit(resource: i32, rlim: *mut RLimit) -> i32;
        fn setrlimit(resource: i32, rlim: *const RLimit) -> i32;
    }

    // 64 Ki descriptors is plenty for a desktop agent and keeps the value well
    // away from any "unlimited" sentinel the kernel may reject.
    const CAP: u64 = 65536;

    unsafe {
        let mut lim = RLimit { rlim_cur: 0, rlim_max: 0 };
        if getrlimit(RLIMIT_NOFILE, &mut lim) != 0 {
            return;
        }
        let target = lim.rlim_max.min(CAP);
        if target <= lim.rlim_cur {
            return;
        }
        let want = RLimit { rlim_cur: target, rlim_max: lim.rlim_max };
        let _ = setrlimit(RLIMIT_NOFILE, &want);
    }
}

/// No-op on Windows: the CRT descriptor limit is not the binding constraint.
#[cfg(windows)]
pub fn raise_fd_limit() {
}

/// v1.0.96 — run `f` on a thread that has NO Tokio runtime context.
///
/// Every tool that talks to the network uses `reqwest::blocking`, whose
/// `Client` builds (and later drops) a private Tokio runtime. Dropping a
/// runtime from inside an async context panics with
/// "Cannot drop a runtime in a context where blocking is not allowed",
/// which the tool layer's `catch_unwind` converted into a tool error — the
/// model then saw every `fetch_page` / `web_search` / `browser` call fail.
///
/// The agent loop is a *blocking* API, but the GUI drives it from a Tokio
/// worker thread, so the panic fired on every network tool. Running the
/// tool body on its own OS thread gives `reqwest::blocking` the plain
/// thread it expects.
///
/// Outside a runtime (CLI, unit tests) this is a straight call with no
/// extra thread.
/// One thread-local bridge, captured on the calling thread and re-installed on
/// the thread that actually runs a tool body.
pub type ThreadSnapshot = Box<dyn FnOnce() + Send>;

/// Modules that publish state through thread-local storage register here.
///
/// v3.0.6: `off_runtime` moves every tool body onto its own OS thread, and
/// thread-locals do NOT cross that boundary. The result was a whole class of
/// silent failures: `context_checkpoint` answered "no sink is installed" in the
/// GUI while every in-process test passed, because a test has no Tokio runtime
/// and therefore never takes the new thread. Each owner registers a snapshot
/// function once; `off_runtime` calls them on the CALLING thread and runs the
/// returned installers on the spawned one.
static BRIDGES: std::sync::Mutex<Vec<fn() -> Option<ThreadSnapshot>>> =
    std::sync::Mutex::new(Vec::new());

/// Register a bridge snapshot. Idempotent: the same function pointer is stored
/// once, however many turns install a sink.
pub fn register_thread_bridge(snapshot: fn() -> Option<ThreadSnapshot>) {
    let mut guard = match BRIDGES.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if !guard.iter().any(|f| *f as usize == snapshot as usize) {
        guard.push(snapshot);
    }
}

/// Snapshot every registered bridge on THIS thread.
fn snapshot_bridges() -> Vec<ThreadSnapshot> {
    let guard = match BRIDGES.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.iter().filter_map(|snapshot| snapshot()).collect()
}

pub fn off_runtime<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send,
    T: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        // Capture the bridges HERE — this is the thread that published them —
        // and re-install them on the thread that runs the body.
        let bridges = snapshot_bridges();
        match std::thread::scope(|s| {
            s.spawn(move || {
                for install in bridges {
                    install();
                }
                f()
            })
            .join()
        }) {
            Ok(v) => v,
            // Preserve panic semantics: the caller's `catch_unwind` still sees it.
            Err(p) => std::panic::resume_unwind(p),
        }
    } else {
        f()
    }
}

#[cfg(test)]
mod off_runtime_tests {
    use super::off_runtime;

    /// v1.0.96 regression: `reqwest::blocking::Client` builds and then drops a
    /// private Tokio runtime. Dropping it on a Tokio worker thread panics with
    /// "Cannot drop a runtime in a context where blocking is not allowed",
    /// which is exactly how every `fetch_page` / `web_search` / `browser` call
    /// used to fail. This test pins both halves: the unguarded drop really does
    /// panic, and `off_runtime` makes it safe.
    #[test]
    fn blocking_client_is_only_safe_off_the_runtime() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let unguarded = rt.block_on(async {
            tokio::spawn(async {
                let c = reqwest::blocking::Client::builder().build();
                drop(c);
            })
            .await
            .is_err()
        });
        assert!(unguarded, "precondition: an unguarded blocking client must panic on a runtime thread");

        let guarded = rt.block_on(async {
            tokio::spawn(async {
                off_runtime(|| {
                    let c = reqwest::blocking::Client::builder().build();
                    drop(c);
                });
            })
            .await
            .is_ok()
        });
        assert!(guarded, "off_runtime must make a blocking client safe on a runtime thread");
    }

    #[test]
    fn off_runtime_is_a_plain_call_without_a_runtime() {
        assert_eq!(off_runtime(|| 7 * 6), 42);
    }
}

/// v3.0 R8-H4: a child process must not inherit this app's credentials.
///
/// Hooks and MCP servers are user-configured commands. The MCP spec says a
/// server inherits the client environment, and hooks do the same — so a server
/// the user did not write could read the provider key straight out of its own
/// environment. Names are matched, not values: any variable that looks like a
/// credential is dropped before the child starts.
pub fn scrub_secret_env(cmd: &mut std::process::Command) {
    // v3.0.6 (P2): `env::vars()` PANICS when any variable is not valid Unicode,
    // so one odd variable in the user's environment took down every hook and
    // every MCP server start. The OsString form cannot fail; only the NAME is
    // needed, and it is compared lossily.
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy().to_ascii_uppercase();
        let looks_secret = k.contains("API_KEY")
            || k.contains("APIKEY")
            || k.contains("SECRET")
            || k.contains("PASSWORD")
            || k.contains("CREDENTIAL")
            || k.ends_with("_TOKEN")
            || k.contains("ACCESS_TOKEN")
            || k.contains("AUTHORIZATION");
        if looks_secret {
            cmd.env_remove(&key);
        }
    }
}
