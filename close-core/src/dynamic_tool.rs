//! Dynamic tool loading - load a compiled cdylib as a live `Tool`
//!
//! ABI contract the generated Rust source must export:
//!
//! ```text
//! #[no_mangle] pub extern "C" fn describe() -> *const u8
//!     // optional: "name|description"
//! #[no_mangle] pub extern "C" fn tool_run(input: *const u8, len: usize) -> *mut u8
//!     // takes JSON args bytes, returns heap-allocated NUL-terminated UTF-8
//! #[no_mangle] pub extern "C" fn tool_free(ptr: *mut u8)
//!     // frees the buffer returned by tool_run
//! ```

use std::path::Path;
use std::sync::Mutex;
use libloading::Library;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// Loaded dynamic library kept alive for the lifetime of the tool.
/// `Library` is !Send/!Sync; we wrap it in a Mutex and assert safety because
/// the calls are internally synchronized and the library outlives all calls.
pub struct DynamicLibrary {
    lib: Mutex<std::sync::Arc<Library>>,
}

// SAFETY: all access goes through the Mutex; the Library is only used while
// the guard is held. Library itself is `!Send + !Sync`, but the Mutex makes
// the wrapper thread-safe for our usage pattern.
unsafe impl Send for DynamicLibrary {}
unsafe impl Sync for DynamicLibrary {}

impl DynamicLibrary {
    /// # Safety
    /// `path` must be a valid dynamic library exposing the ABI above.
    pub unsafe fn open(path: &Path) -> anyhow::Result<Self> {
        let lib = Library::new(path)
            .map_err(|e| anyhow::anyhow!("Failed to load {}: {}", path.display(), e))?;
        Ok(Self { lib: Mutex::new(std::sync::Arc::new(lib)) })
    }
}

/// A `Tool` backed by a compiled, loaded dynamic library.
pub struct DynamicTool {
    spec: ToolSpec,
    dylib: DynamicLibrary,
}

impl DynamicTool {
    /// Load a dynamic library at `path` and wrap it as a tool.
    pub fn load(path: &Path, spec: ToolSpec) -> anyhow::Result<Self> {
        // SAFETY: we treat any malformed library as a load error; the ABI is
        // checked lazily on first call and surfaces as a ToolResult error.
        let dylib = unsafe { DynamicLibrary::open(path)? };
        Ok(Self { spec, dylib })
    }

    /// P2-62: resolve the two ABI symbols WITHOUT calling the body.
    ///
    /// self_evolve used to "self-test" a new tool by executing it with the JSON
    /// SCHEMA as its arguments — meaningless input that could trigger side
    /// effects at creation time. Loading plus symbol verification proves the
    /// artefact is usable without running model-written code.
    pub fn verify_exports(&self) -> anyhow::Result<()> {
        let guard = crate::util::lock_recover(&self.dylib.lib);
        unsafe {
            guard
                .get::<unsafe extern "C" fn(*const u8, usize) -> *mut u8>(b"tool_run\0")
                .map_err(|e| anyhow::anyhow!("symbol tool_run: {e}"))?;
            guard
                .get::<unsafe extern "C" fn(*mut u8)>(b"tool_free\0")
                .map_err(|e| anyhow::anyhow!("symbol tool_free: {e}"))?;
        }
        Ok(())
    }

    /// Call `tool_run` with JSON args and retrieve the string result.
    /// H3: runs the FFI call on a worker thread with a 30s timeout so a body
    /// with an infinite loop (`loop {}`) cannot hang the whole agent.
    fn call_tool_run(&self, args: &ToolArgs) -> anyhow::Result<String> {
        let payload = serde_json::to_vec(args)?;

        // Keep an Arc to the library and move it INTO the worker thread, so the
        // cdylib stays mapped for the whole call — even if this tool is dropped
        // after the timeout below. (Previously the tool could be unloaded while
        // the worker was still executing `tool_run` → use-after-free.)
        let lib_arc: std::sync::Arc<Library> = {
            let guard = crate::util::lock_recover(&self.dylib.lib);
            guard.clone()
        };
        struct SendLib(std::sync::Arc<Library>);
        unsafe impl Send for SendLib {}

        let payload = std::sync::Arc::new(payload);
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            let keep = SendLib(lib_arc);
            let lib: &Library = &keep.0;
            let result = unsafe {
                let run = match lib.get::<unsafe extern "C" fn(*const u8, usize) -> *mut u8>(b"tool_run\0") {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(format!("symbol tool_run: {e}")));
                        return;
                    }
                };
                let free = match lib.get::<unsafe extern "C" fn(*mut u8)>(b"tool_free\0") {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(format!("symbol tool_free: {e}")));
                        return;
                    }
                };
                let ptr = run(payload.as_ptr(), payload.len());
                if ptr.is_null() {
                    Err("tool_run returned null".to_string())
                } else {
                    let cstr = std::ffi::CStr::from_ptr(ptr.cast());
                    let out = cstr.to_string_lossy().into_owned();
                    free(ptr);
                    Ok(out)
                }
            };
            let _ = tx.send(result);
        });

        const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
        match rx.recv_timeout(CALL_TIMEOUT) {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(anyhow::anyhow!("self_evolve: {e}")),
            Err(_) => {
                // v3.0.6 (P2): the FFI call cannot be cancelled, so the worker
                // thread and the cdylib mapping stay alive until the body
                // returns. That is deliberate -- unmapping a library under a
                // running `tool_run` is a use-after-free -- and `tool_free` is
                // still called by the worker when the call finally finishes (it
                // runs before the result is sent). What is left behind is the
                // thread, its mapping and the output string.
                //
                // Counted and logged so an infinite-loop body is visible instead
                // of quietly accumulating threads for the life of the process.
                static LEAKED: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                let leaked = LEAKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                tracing::warn!(
                    tool = %self.spec.name,
                    leaked_workers = leaked,
                    timeout_secs = CALL_TIMEOUT.as_secs(),
                    "self_evolve: the call timed out; its worker thread and its library stay alive until the body returns"
                );
                Err(anyhow::anyhow!(
                    "self_evolve: tool call timed out after {}s (possible infinite loop in the body). \
                     Make sure the body terminates. The call cannot be interrupted: its thread \
                     keeps running until the body returns.",
                    CALL_TIMEOUT.as_secs()
                ))
            }
        }
    }
}

impl Tool for DynamicTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        self.call_tool_run(&args)
    }
}

/// Source template for a cdylib that satisfies the ABI.
/// This mirrors the source a Planner model emits; we use it as the mock
/// generator so the whole generate→compile→load→run chain is real.
///
/// CONTRACT (P-self-evolve fix): the framework serializes the tool's JSON
/// arguments and passes them to `run_body(input)` as a JSON string, e.g.
/// `{"path":"a.txt","n":3}`. The template ships std-only `parse_args` / `arg`
/// helpers so a generated body can read its arguments as JSON — it must NEVER
/// expect raw text lines (that was the protocol-mismatch bug: the tool loaded
/// and registered, but could not be invoked because its body read lines while
/// the dispatcher sent JSON).
pub fn abi_template(name: &str, description: &str, body: &str) -> String {
    format!(
        r#"//! Auto-generated tool: {name}
//! {description}
//!
//! CONTRACT: `run_body(input)` receives the tool's arguments as a
//! JSON-serialized string (e.g. `{{"path":"a.txt","n":3}}`). Parse it with the
//! built-in `parse_args` / `arg` helpers below. Never read it as raw text lines.

use std::ffi::{{CString, CStr}};

#[no_mangle]
pub extern "C" fn describe() -> *const u8 {{
    b"{name}|{description}\0".as_ptr()
}}

#[no_mangle]
pub extern "C" fn tool_run(input: *const u8, len: usize) -> *mut u8 {{
    let slice = unsafe {{ std::slice::from_raw_parts(input, len) }};
    let input_str = String::from_utf8_lossy(slice).into_owned();
    // catch_unwind: a panicking body must NOT abort the host process across the
    // extern "C" boundary — it returns an error string the model can read.
    let output = std::panic::catch_unwind(|| run_body(&input_str))
        .unwrap_or_else(|_| {{
            "self_evolve: tool body panicked (e.g. unwrap() on empty input). \
             Return a message instead of panicking — check arg(&args, key) values before parsing."
                .to_string()
        }});
    match CString::new(output) {{
        Ok(c) => c.into_raw().cast::<u8>(),
        Err(_) => std::ptr::null_mut(),
    }}
}}

#[no_mangle]
pub extern "C" fn tool_free(ptr: *mut u8) {{
    if !ptr.is_null() {{
        unsafe {{ let _ = CString::from_raw(ptr.cast::<std::ffi::c_char>()); }}
    }}
}}

/// Parse a JSON-serialized args string into top-level (key, value) pairs.
/// String values are unescaped; nested objects/arrays are kept as raw JSON.
fn parse_args(input: &str) -> Vec<(String, String)> {{
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut chars = input.trim().chars().peekable();
    if chars.next() != Some('{{') {{ return pairs; }}
    loop {{
        while matches!(chars.peek(), Some(&c) if c.is_whitespace()) {{ chars.next(); }}
        let next = chars.peek().copied();
        match next {{
            Some('}}') => break,
            Some('"') => {{
                let key = read_json_string(&mut chars);
                while matches!(chars.peek(), Some(&c) if c.is_whitespace()) {{ chars.next(); }}
                if chars.next() == Some(':') {{
                    while matches!(chars.peek(), Some(&c) if c.is_whitespace()) {{ chars.next(); }}
                }}
                let value = read_value(&mut chars);
                pairs.push((key, value));
            }}
            Some(',') => {{ chars.next(); }}
            _ => {{
                // Never spin on a non-advancing char (or EOF): consume it, and
                // break out entirely when the input is exhausted.
                if chars.next().is_none() {{ break; }}
            }}
        }}
    }}
    pairs
}}

/// Read a JSON string starting at its opening quote and decode EVERY JSON
/// escape (\n \t \r \b \f \/ \\ \" \uXXXX including surrogate pairs).
/// P1-39: the old parser turned \n into the letter n and \u0041 into "u0041".
fn read_json_string(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {{
    let mut s = String::new();
    if chars.peek() == Some(&'"') {{ chars.next(); }}
    while let Some(c) = chars.next() {{
        match c {{
            '"' => break,
            '\\' => match chars.next() {{
                Some('"') => s.push('"'),
                Some('\\') => s.push('\\'),
                Some('/') => s.push('/'),
                Some('b') => s.push('\u{{0008}}'),
                Some('f') => s.push('\u{{000c}}'),
                Some('n') => s.push('\n'),
                Some('r') => s.push('\r'),
                Some('t') => s.push('\t'),
                Some('u') => {{
                    let mut code = 0u32;
                    let mut ok = true;
                    for _ in 0..4 {{
                        match chars.next().and_then(|h| h.to_digit(16)) {{
                            Some(d) => code = (code << 4) | d,
                            None => {{ ok = false; break; }}
                        }}
                    }}
                    if !ok {{ continue; }}
                    if (0xD800..=0xDBFF).contains(&code) {{
                        let mut probe = chars.clone();
                        if probe.next() == Some('\\') && probe.next() == Some('u') {{
                            let mut low = 0u32;
                            let mut ok2 = true;
                            for _ in 0..4 {{
                                match probe.next().and_then(|h| h.to_digit(16)) {{
                                    Some(d) => low = (low << 4) | d,
                                    None => {{ ok2 = false; break; }}
                                }}
                            }}
                            if ok2 && (0xDC00..=0xDFFF).contains(&low) {{
                                *chars = probe;
                                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            }}
                        }}
                    }}
                    if let Some(ch) = char::from_u32(code) {{ s.push(ch); }}
                }}
                Some(other) => s.push(other),
                None => break,
            }},
            other => s.push(other),
        }}
    }}
    s
}}

fn read_value(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {{
    let mut s = String::new();
    let next = chars.peek().copied();
    match next {{
        Some('"') => s = read_json_string(chars),
        Some('{{') | Some('[') => {{
            let open = if next == Some('{{') {{ '{{' }} else {{ '[' }};
            let close = if open == '{{' {{ '}}' }} else {{ ']' }};
            let mut depth = 0i32;
            // P1-39: nested values are copied RAW, but braces/brackets INSIDE a
            // JSON string must not end the value early.
            let mut in_string = false;
            let mut escaped = false;
            while let Some(c) = chars.next() {{
                s.push(c);
                if in_string {{
                    if escaped {{ escaped = false; }}
                    else if c == '\\' {{ escaped = true; }}
                    else if c == '"' {{ in_string = false; }}
                    continue;
                }}
                if c == '"' {{ in_string = true; continue; }}
                if c == open {{ depth += 1; }}
                else if c == close {{
                    depth -= 1;
                    if depth <= 0 {{ break; }}
                }}
            }}
        }}
        _ => {{
            // Bare value (number/bool/null): peek the terminator so it is NOT
            // consumed — the outer parse loop needs the closing '}}' / ','.
            loop {{
                match chars.peek().copied() {{
                    Some(c) if c == ',' || c == '}}' || c == ']' || c.is_whitespace() => break,
                    Some(c) => {{
                        chars.next();
                        s.push(c);
                    }}
                    None => break,
                }}
            }}
        }}
    }}
    s
}}

/// Fetch the value for `key` from parsed args (empty string when absent).
fn arg<'a>(args: &'a [(String, String)], key: &str) -> &'a str {{
    args.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
}}

fn run_body(input: &str) -> String {{
    let args = parse_args(input);
    {body}
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::CompilerSupervisor;
    use std::path::PathBuf;

    fn tmp_artifact() -> PathBuf {
        let unique = uuid::Uuid::new_v4();
        std::env::temp_dir().join(format!("close_dyntool_{}_{}.dll", std::process::id(), unique))
    }

    fn build_dynamic_tool() -> (DynamicTool, PathBuf) {
        // run_body receives the JSON-serialized args string (std-only cdylib),
        // so a minimal tool just echoes/extracts from it.
        let source = abi_template(
            "greet",
            "Greet the world",
            r#"format!("Hello from compiled tool!")"#,
        );
        let out = tmp_artifact();
        let result = CompilerSupervisor::default().compile_to_cdylib(&source, &out).unwrap();
        assert!(result.success, "compile failed: {:?}", result.errors);

        let spec = ToolSpec {
            name: "greet".into(),
            description: "Greet".into(),
            parameters: serde_json::json!({"type":"object","properties":{}}),
        };
        (DynamicTool::load(&out, spec).unwrap(), out)
    }

    #[test]
    fn dynamic_tool_runs_compiled_code() {
        let (tool, path) = build_dynamic_tool();
        let out = tool.run(serde_json::json!({})).unwrap();
        assert!(out.contains("Hello from compiled tool!"), "got: {out}");
        drop(tool);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn dynamic_tool_frees_memory_repeatedly() {
        let (tool, path) = build_dynamic_tool();
        // call many times to ensure tool_run/tool_free pair works repeatedly
        for _ in 0..20 {
            let out = tool.run(serde_json::json!({})).unwrap();
            assert!(out.contains("Hello from compiled tool!"), "got: {out}");
        }
        drop(tool);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn abi_template_mentions_tool() {
        let src = abi_template("add", "Add", "1 + 1");
        assert!(src.contains("tool_run"));
        assert!(src.contains("tool_free"));
        assert!(src.contains("add"));
    }

    #[test]
    fn dynamic_tool_reads_json_args_via_parse_args_helper() {
        // P-self-evolve fix: the framework passes JSON-serialized args, so a
        // generated body must be able to read them. This compiles a tool that
        // uses the built-in parse_args/arg helpers and verifies the values land.
        let source = abi_template(
            "jsonarg",
            "Read path and n from JSON args",
            r#"let p = arg(&args, "path");
               let n = arg(&args, "n");
               format!("path={},n={}", p, n)"#,
        );
        let out = tmp_artifact();
        let result = CompilerSupervisor::default().compile_to_cdylib(&source, &out).unwrap();
        assert!(result.success, "compile failed: {:?}", result.errors);

        let spec = ToolSpec {
            name: "jsonarg".into(),
            description: "Read a path".into(),
            parameters: serde_json::json!({"type":"object","properties":{}}),
        };
        let tool = DynamicTool::load(&out, spec).unwrap();
        let out = tool.run(serde_json::json!({"path": "a/b.txt", "n": 3})).unwrap();
        assert!(out.contains("path=a/b.txt"), "got: {out}");
        assert!(out.contains("n=3"), "got: {out}");
        drop(tool);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn dynamic_tool_panicking_body_does_not_abort_host() {
        // P-self-evolve fix: a body that panics (e.g. unwrap() on empty input)
        // must surface as an error string across the extern "C" boundary, NOT
        // abort the whole agent process.
        let source = abi_template(
            "panic_tool",
            "Panics on empty input",
            r#"let _ = "".parse::<i64>().unwrap(); format!("never reached")"#,
        );
        let out = tmp_artifact();
        let result = CompilerSupervisor::default().compile_to_cdylib(&source, &out).unwrap();
        assert!(result.success, "compile failed: {:?}", result.errors);
        let spec = ToolSpec {
            name: "panic_tool".into(),
            description: "x".into(),
            parameters: serde_json::json!({}),
        };
        let tool = DynamicTool::load(&out, spec).unwrap();
        let out = tool.run(serde_json::json!({})).unwrap();
        assert!(out.contains("panicked"), "expected graceful panic message, got: {out}");
        drop(tool);
        let _ = std::fs::remove_file(&out);
    }
}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;
    use crate::compiler::CompilerSupervisor;

    #[test]
    fn p1_39_generated_parser_decodes_json_escapes_and_nested_strings() {
        let source = abi_template(
            "p1_39",
            "echo args",
            r#"format!(
                "text={}|nested={}|arr={}|key={}",
                arg(&args, "text"),
                arg(&args, "nested"),
                arg(&args, "arr"),
                arg(&args, "k\tey")
            )"#,
        );
        let out_path = std::env::temp_dir().join(format!(
            "close_p1_39_{}_{}.dll",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let result = CompilerSupervisor::default()
            .compile_to_cdylib(&source, &out_path)
            .unwrap();
        assert!(result.success, "compile failed: {:?}", result.errors);
        let spec = ToolSpec {
            name: "p1_39".into(),
            description: "d".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        };
        let tool = DynamicTool::load(&out_path, spec).unwrap();
        let out = tool
            .run(serde_json::json!({
                "text": "line1\nline2\tA\u{0041} end",
                "nested": {"a": "}", "b": [1, 2]},
                "arr": [{"x": "]"}, "y"],
                "k\tey": "val"
            }))
            .unwrap();
        drop(tool);
        let _ = std::fs::remove_file(&out_path);
        assert!(out.contains("text=line1\nline2\tAA end"), "escapes decoded: {out}");
        assert!(
            out.contains(r#"nested={"a":"}","b":[1,2]}"#),
            "braces inside nested strings must not end the value: {out}"
        );
        assert!(
            out.contains(r#"arr=[{"x":"]"},"y"]"#),
            "brackets inside nested strings must not end the value: {out}"
        );
        assert!(out.contains("key=val"), "escaped key names must decode: {out}");
    }
}

