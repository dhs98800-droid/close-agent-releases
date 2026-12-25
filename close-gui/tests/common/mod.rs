//! Shared, platform-neutral runner for the UI contract suites.
//!
//! The shipped `web/*.js` functions are executed **in-process** by
//! `boa_engine` (pure Rust: no C toolchain, no external binary, no platform
//! gate). The suites used to shell out to macOS' JavaScriptCore `jsc` helper,
//! so on any other platform every behavioural test was compiled out and the
//! suite was empty.
//!
//! The only host API the suites need is `print`: each call appends one line to
//! a thread-local buffer and `eval` returns the trimmed text of that buffer —
//! byte for byte what `jsc -e` wrote to stdout. Everything else (`document`,
//! `window`, timers, `requestAnimationFrame`, `getComputedStyle`,
//! `localStorage`) is defined by the JS preambles inside the test files.
//!
//! # Parity mode
//!
//! With `CLOSE_JS_PARITY=1` every script is additionally executed by the old
//! `jsc` binary (when it exists) and by a second boa realm, and the two outputs
//! are compared; one line per evaluation is appended to
//! `CLOSE_JS_PARITY_FILE`. It is evidence only: it never changes a test's
//! verdict.
//!
//! Both sides of a comparison run with the SAME seeded `Math.random`, so the
//! diff can never be blamed on entropy. Without that seed the single
//! RNG-sampling contract (`streamTickDelay`'s jitter window) reports a
//! different min/max on each run even between two `jsc` runs of the same
//! script, which says nothing about the engines.

use std::cell::RefCell;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use boa_engine::native_function::NativeFunction;
use boa_engine::{js_string, Context, JsResult, JsValue, Source};

/// The old reference engine, used **only** by parity mode (`CLOSE_JS_PARITY`).
/// Nothing in the suites needs it; the tests themselves are engine-local.
const JSC_REF: &str = "/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc";

/// Park–Miller LCG, exact in IEEE-754 doubles, so both engines see the same
/// sequence. Applied to both sides of a parity comparison only.
const ENTROPY: &str = "Math.random = (function () { var s = 1; return function () { s = (s * 16807) % 2147483647; return (s - 1) / 2147483646; }; })();";

thread_local! {
    static OUT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// `print(...)`: joins its arguments with a single space (like `jsc`'s
/// `print` / `console.log`) and pushes one line into the buffer.
fn js_print(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let mut line = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        line.push_str(&arg.to_string(ctx)?.to_std_string_escaped());
    }
    OUT.with(|o| o.borrow_mut().push(line));
    Ok(JsValue::undefined())
}

/// Run `script` in a fresh realm, returning its `print` output trimmed.
fn run_boa(script: &str) -> Result<String, String> {
    OUT.with(|o| o.borrow_mut().clear());

    let mut ctx = Context::default();
    let print = NativeFunction::from_fn_ptr(js_print);
    ctx.register_global_callable(js_string!("print"), 1, print)
        .map_err(|e| format!("register print: {e}"))?;

    ctx.eval(Source::from_bytes(script))
        .map_err(|e| e.to_string())?;

    Ok(OUT.with(|o| o.borrow().join("\n")).trim().to_string())
}

/// Evaluate `script` and return its `print` output, trimmed.
///
/// Panics with the engine error and the full script when the script fails to
/// compile or throws — the same contract the `jsc` runner had (which dumped
/// the failing script to /tmp; here it is in the panic message).
pub fn eval(script: &str) -> String {
    let text = run_boa(script).unwrap_or_else(|e| {
        panic!(
            "boa failed: {e}\n--- script ({len} bytes) ---\n{script}",
            len = script.len()
        )
    });
    if parity_enabled() {
        record_parity(script);
    }
    text
}


/// Run a JS program that pulls its modules through a global `load(name)`.
///
/// The two frontend harnesses were written for `jsc` / node, which expose
/// `load()`; this gives them the same surface inside the in-process engine, so
/// the behavioural layer runs on EVERY platform instead of being skipped when no
/// external engine is installed (v3.0.6, I-74).
pub fn eval_with_modules(modules: &[(&str, &str)], program: &str) -> String {
    let mut script = String::from("var module = { exports: {} };\nvar __SRC = {};\n");
    for (name, src) in modules {
        let json = serde_json::to_string(src).expect("module source must serialize");
        script.push_str(&format!("__SRC[{name:?}] = {json};\n"));
    }
    script.push_str(
        "function load(name) {\n  if (!Object.prototype.hasOwnProperty.call(__SRC, name)) throw new Error(\"load: \" + name + \" is not embedded\");\n  eval(__SRC[name]);\n}\n",
    );
    script.push_str(program);
    eval(&script)
}
fn parity_enabled() -> bool {
    std::env::var_os("CLOSE_JS_PARITY").is_some() && Path::new(JSC_REF).exists()
}

fn parity_path() -> String {
    std::env::var("CLOSE_JS_PARITY_FILE")
        .unwrap_or_else(|_| "/tmp/agent-b/parity_raw.txt".to_string())
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().take(400) {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    if s.chars().count() > 400 {
        out.push_str("…");
    }
    out
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// `v133_math-341971bda0a78af1` (cargo's build hash) → `v133_math`.
fn bin_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
        .map(|s| s.split('-').next().unwrap_or(&s).to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn record_parity(script: &str) {
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let probe = format!("{ENTROPY}\n{script}");

    let jsc = std::process::Command::new(JSC_REF)
        .arg("-e")
        .arg(&probe)
        .output();

    let (jsc_out, jsc_ok) = match jsc {
        Ok(o) if o.status.success() => {
            (String::from_utf8_lossy(&o.stdout).trim().to_string(), true)
        }
        Ok(o) => (
            format!(
                "<<jsc exit {}>> {}",
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            false,
        ),
        Err(e) => (format!("<<jsc spawn failed: {e}>>"), false),
    };

    let (boa_out, boa_ok) = match run_boa(&probe) {
        Ok(s) => (s, true),
        Err(e) => (format!("<<boa error: {e}>>"), false),
    };

    let same = jsc_ok && boa_ok && jsc_out == boa_out;

    let test = std::thread::current()
        .name()
        .map(std::string::ToString::to_string)
        .unwrap_or_else(|| "unnamed".to_string());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);

    let line = format!(
        "{}\t{}::{test}\t#{seq}\t{:016x}\t{}\t{}\n",
        if same { "PASS" } else { "FAIL" },
        bin_name(),
        fnv1a(script),
        escape(&jsc_out),
        escape(&boa_out),
    );

    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(parity_path())
    {
        let _ = f.write_all(line.as_bytes());
    }
}
