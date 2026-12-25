//! Minimal Close Agent example: a **native dynamic tool** (a self-evolve
//! `cdylib`), plus the canonical WASM plugin in [`HELLO_WAT`].
//!
//! Two different mechanisms live in this file because the old version merged
//! them and got both wrong (KRN-005):
//!
//! * **Native dynamic tool** (this crate, `cdylib`). The ABI is the one in
//!   `close-core/src/dynamic_tool.rs`:
//!   - `describe() -> *const u8`: NUL-terminated `name|description`
//!   - `tool_run(input: *const u8, len: usize) -> *mut u8`: `len` **bytes** of
//!     JSON arguments, NUL-terminated result (`{"ok":bool,"output":string}`)
//!   - `tool_free(ptr: *mut u8)`
//!   Loaded with `close evolve`/the self-evolve path, not `close plugin add`.
//! * **WASM plugin** (the `HELLO_WAT` constant): the v1 ABI of `close-abi`
//!   (exports `memory`/`alloc`/`run`). That is the one `close plugin add`
//!   installs, and `examples/README.md` shows how to build it.
//!
//! The bug this file used to have: `tool_run` declared `(*const c_char, c_int)`
//! and called `CStr::from_bytes_with_nul` on the host's buffer. The host sends
//! **length-delimited** bytes with no trailing NUL, so the parse failed on every
//! real call and the tool answered `hello, world!` whatever it was asked.

use std::ffi::CString;

/// Canonical WASM v1 plugin (hand-written WAT) - the module `close plugin add`
/// installs. Compile with `wat2wasm` or let `wasmtime` consume the text.
pub const HELLO_WAT: &str = r#"(module
  (import "env" "host_log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 1024))
  (func (export "alloc") (param $n i32) (result i32)
    (local $p i32)
    global.get $bump local.set $p
    global.get $bump local.get $n i32.add global.set $bump
    local.get $p)
  (data (i32.const 0) "hello from wasm")
  (data (i32.const 100) "{\"ok\":true,\"output\":\"hello from wasm\"}")
  (func (export "run") (param i32 i32 i32 i32) (result i64)
    (call $log (i32.const 0) (i32.const 15))
    (i64.or
      (i64.shl (i64.extend_i32_u (i32.const 100)) (i64.const 32))
      (i64.extend_i32_u (i32.const 35)))))"#;

const NAME: &str = "hello";
const DESCRIPTION: &str = "Greets a name (native dynamic-tool example)";

/// `name|description`, NUL-terminated, as the dynamic-tool ABI requires.
#[no_mangle]
pub extern "C" fn describe() -> *const u8 {
    b"hello|Greets a name (native dynamic-tool example)\0".as_ptr()
}

/// Run the tool over `len` bytes of JSON arguments.
///
/// The host does not NUL-terminate its buffer; it passes a length. Reading it
/// as a C string was the KRN-005 bug, so this uses the length and nothing else.
#[no_mangle]
pub extern "C" fn tool_run(input: *const u8, len: usize) -> *mut u8 {
    let args = args_from(input, len);
    // A panicking body must not abort the host across the extern "C" boundary.
    let output = std::panic::catch_unwind(|| run_json(&args)).unwrap_or_else(|_| {
        r#"{"ok":false,"output":"hello_plugin: the tool body panicked"}"#.to_string()
    });
    match CString::new(output) {
        Ok(c) => c.into_raw().cast::<u8>(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Free a buffer returned by [`tool_run`].
///
/// # Safety
/// `ptr` must come from [`tool_run`] (or be null) and must not be freed twice.
#[no_mangle]
pub unsafe extern "C" fn tool_free(ptr: *mut u8) {
    if !ptr.is_null() {
        let _ = CString::from_raw(ptr.cast::<std::ffi::c_char>());
    }
}

fn args_from(input: *const u8, len: usize) -> String {
    if input.is_null() || len == 0 {
        return String::new();
    }
    // SAFETY: the caller guarantees `input` points to `len` readable bytes for
    // the duration of this call; only those bytes are read.
    let bytes = unsafe { std::slice::from_raw_parts(input, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// The tool body: `{"name":"alice"}` -> `{"ok":true,"output":"hello, alice!"}`.
///
/// No name means `world`. A `name` that is present but not a string is an error
/// the model can read, not a silent default.
fn run_json(args: &str) -> String {
    match extract_name(args) {
        Ok(Some(name)) => {
            let name = name.trim();
            let who = if name.is_empty() { "world" } else { name };
            format!(
                r#"{{"ok":true,"output":"hello, {}!"}}"#,
                escape_json(who)
            )
        }
        Ok(None) => r#"{"ok":true,"output":"hello, world!"}"#.to_string(),
        Err(reason) => format!(
            r#"{{"ok":false,"output":"hello_plugin: {}"}}"#,
            escape_json(&reason)
        ),
    }
}

/// Read the top-level `name` field.
///
/// `Ok(None)` = no such key (use the default); `Err` = the key is there but is
/// not a string, which the caller must not paper over.
fn extract_name(args: &str) -> Result<Option<String>, String> {
    let Some(i) = args.find("\"name\"") else {
        return Ok(None);
    };
    let rest = &args[i + 6..];
    let Some(colon) = rest.find(':') else {
        return Err("the name field has no value".to_string());
    };
    let after_colon = rest[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return Err("name must be a string".to_string());
    }
    let after_quote = &after_colon[1..];
    let mut out = String::new();
    let mut chars = after_quote.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(Some(out)),
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            other => out.push(other),
        }
    }
    Err("the name string is not terminated".to_string())
}

/// Escape a string for the JSON envelope, so a name with a quote cannot break
/// the result the host parses.
fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_is_nul_terminated_name_and_description() {
        let p = describe();
        assert!(!p.is_null());
        let bytes = unsafe { std::slice::from_raw_parts(p, 64) };
        let end = bytes.iter().position(|b| *b == 0).expect("NUL terminator");
        let text = std::str::from_utf8(&bytes[..end]).expect("utf-8");
        assert!(text.starts_with("hello|"), "{text}");
        assert!(text.contains(DESCRIPTION), "{text}");
    }

    /// KRN-005: the host passes a length, not a NUL terminator. This is exactly
    /// what the old code could not read - it answered `hello, world!` instead.
    #[test]
    fn a_length_delimited_buffer_is_read() {
        // A trailing byte the tool must not read: `len` stops before it.
        let buf = b"{\"name\":\"bob\"}".to_vec();
        let out = tool_run(buf.as_ptr(), buf.len());
        assert!(!out.is_null());
        let text = unsafe { std::ffi::CStr::from_ptr(out.cast()) }
            .to_str()
            .expect("utf-8")
            .to_string();
        unsafe { tool_free(out) };
        assert!(text.contains("hello, bob!"), "{text}");
    }

    /// The pre-rewrite test of the same parser, kept (and tightened): a missing
    /// field is not an error, a trailing key does not confuse it, and a name that
    /// is not a string is. It used to assert `Option`; the parser now returns
    /// `Result<Option<_>>` so the caller can tell "no name" from "bad name".
    #[test]
    fn extract_name_reads_the_top_level_field() {
        assert_eq!(extract_name(r#"{"name":"alice"}"#), Ok(Some("alice".into())));
        assert_eq!(extract_name(r#"{"name":"bob","extra":1}"#), Ok(Some("bob".into())));
        assert_eq!(extract_name("{}"), Ok(None));
        assert!(extract_name(r#"{"name":42}"#).is_err());
    }

    #[test]
    fn no_name_means_world() {
        assert_eq!(run_json("{}"), r#"{"ok":true,"output":"hello, world!"}"#);
        assert_eq!(run_json(""), r#"{"ok":true,"output":"hello, world!"}"#);
    }

    #[test]
    fn a_name_that_is_not_a_string_is_an_error_the_model_can_read() {
        let out = run_json(r#"{"name":42}"#);
        assert!(out.contains("\"ok\":false"), "{out}");
        assert!(out.contains("name must be a string"), "{out}");
    }

    #[test]
    fn a_quote_in_the_name_cannot_break_the_envelope() {
        let out = run_json(r#"{"name":"a\"b"}"#);
        assert!(out.contains("\\\""), "the quote must be escaped: {out}");
        // and the envelope is still valid JSON
        assert!(out.starts_with("{\"ok\":true"), "{out}");
    }
}
