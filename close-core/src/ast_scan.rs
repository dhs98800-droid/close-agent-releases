//! P12 task 5: AST-based exfiltration scanning for `python_exec`.
//!
//! Instead of keyword-regex heuristics, we parse the submitted Python with the
//! interpreter's own `ast` module and report structured risk signals (network
//! imports, file reads, subprocess). This module also resolves the Python
//! interpreter: bundled embeddable Python first, then a user-configured path,
//! then the system `python`/`py`.

use std::path::PathBuf;

use crate::safety::RiskLevel;

/// Structured risk signals extracted from a Python snippet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PythonSignals {
    pub network: bool,
    pub file_read: bool,
    pub subprocess: bool,
}

/// Embedded AST analysis script: reads code from stdin, emits JSON signals.
const AST_SCRIPT: &str = r#"
import ast, json, sys
code = sys.stdin.read()
try:
    tree = ast.parse(code)
except Exception:
    print(json.dumps({"network": False, "file_read": False, "subprocess": False}))
    sys.exit(0)

NET = {"requests","socket","http","urllib","urllib3","smtplib","ftplib",
       "aiohttp","httpx","ssl","websocket","paramiko","paho"}
net = False
fread = False
sub = False
for node in ast.walk(tree):
    if isinstance(node, ast.Import):
        for a in node.names:
            if a.name.split(".")[0] in NET:
                net = True
    elif isinstance(node, ast.ImportFrom):
        if node.module and node.module.split(".")[0] in NET:
            net = True
    elif isinstance(node, ast.Call):
        name = None
        if isinstance(node.func, ast.Name):
            name = node.func.id
        elif isinstance(node.func, ast.Attribute):
            name = node.func.attr
        if name == "open":
            mode = "r"
            for kw in node.keywords:
                if kw.arg == "mode" and isinstance(kw.value, ast.Constant):
                    mode = str(kw.value.value)
            if "r" in mode:
                fread = True
        elif name in ("read_text", "read_bytes", "read"):
            fread = True
        elif name in ("Popen", "run", "call", "check_output", "system", "exec"):
            sub = True
print(json.dumps({"network": net, "file_read": fread, "subprocess": sub}))
"#;

/// Map AST signals to a risk level (pure logic, unit-testable).
///
/// * network (with or without file read) or subprocess → High.
/// * file read only → Low.
/// * pure computation → Low.
pub fn signals_to_risk(s: &PythonSignals) -> RiskLevel {
    // v1.0.101: the old `network && file_read` branch returned the same High
    // as the branch below it — dead logic that read like a missing Medium
    // tier. One condition now says exactly what the doc says.
    if s.network || s.subprocess {
        RiskLevel::High
    } else {
        RiskLevel::Low
    }
}

/// Locate the Python interpreter: bundled embeddable first, then a
/// user-configured path, then the system `python`/`py`.
pub fn find_python() -> Option<PathBuf> {
    // 1. User-configured explicit path (settings fallback).
    if let Some(cfg_py) = configured_python_path() {
        if cfg_py.is_file() {
            return Some(cfg_py);
        }
    }
    // 2. Bundled embeddable Python next to the executable.
    if let Some(bundled) = bundled_python() {
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    // 3. System python / py.
    for cand in ["python", "py", "python3"] {
        let mut c = std::process::Command::new(cand);
        c.arg("--version");
        crate::util::hide_console(&mut c);
        if let Ok(out) = c.output() {
            if out.status.success() {
                return Some(PathBuf::from(cand));
            }
        }
    }
    None
}

/// User-configured Python path from the model config (settings fallback).
fn configured_python_path() -> Option<PathBuf> {
    // v3.0.6 (P2): load_auto resolves api_key_ref against the OS keychain, so
    // probing for a Python interpreter could block on (and unlock) the keychain.
    // Only preferences are needed here.
    let cfg = crate::config::Config::load_auto_prefs();
    cfg.model
        .as_ref()
        .and_then(|m| m.python_path.as_ref())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The bundled embeddable Python location, relative to the executable dir.
/// Windows: `<exe_dir>/python/python.exe`; other: `<exe_dir>/python/bin/python3`.
fn bundled_python() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    #[cfg(windows)]
    {
        Some(dir.join("python").join("python.exe"))
    }
    #[cfg(not(windows))]
    {
        // CLI / unbundled layout: <exe_dir>/python/bin/python3
        let direct = dir.join("python").join("bin").join("python3");
        if direct.is_file() {
            return Some(direct);
        }
        // macOS .app bundle: <exe_dir>/../Resources/python/bin/python3
        // (exe_dir = Close Agent.app/Contents/MacOS).
        let bundled = dir
            .join("..")
            .join("Resources")
            .join("python")
            .join("bin")
            .join("python3");
        Some(bundled)
    }
}

/// The bundled Python's home directory (for `PYTHONHOME` / `PYTHONPATH`).
pub fn bundled_python_dir() -> Option<PathBuf> {
    bundled_python().and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// Run the embedded AST script against `code` using `python`, returning the
/// parsed signals.
fn run_ast(python: &std::path::Path, code: &str) -> Option<PythonSignals> {
    use std::io::Write;
    let mut cmd = std::process::Command::new(python);
    cmd.args(["-c", AST_SCRIPT])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    crate::util::hide_console(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    child.stdin.as_mut()?.write_all(code.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    Some(PythonSignals {
        network: v.get("network").and_then(|x| x.as_bool()).unwrap_or(false),
        file_read: v.get("file_read").and_then(|x| x.as_bool()).unwrap_or(false),
        subprocess: v.get("subprocess").and_then(|x| x.as_bool()).unwrap_or(false),
    })
}

/// Fallback keyword-based signal extraction (used when no interpreter exists).
pub fn keyword_signals(code: &str) -> PythonSignals {
    let t = code.to_lowercase();
    PythonSignals {
        network: [
            "import requests", "from requests", "import socket", "from socket",
            "import http", "from http", "import smtplib", "import urllib",
            "from urllib", "import ftplib", "import aiohttp", "import httpx",
            "requests.get", "requests.post", "requests.put", "socket.connect",
            "urllib.request",
        ]
        .iter()
        .any(|k| t.contains(k)),
        file_read: ["open(", "read_text", "read_bytes", "readlines", "read("]
            .iter()
            .any(|k| t.contains(k)),
        subprocess: ["subprocess", "os.system", "Popen", "check_output"]
            .iter()
            .any(|k| t.contains(k)),
    }
}

/// Analyze a Python snippet: AST first, keyword fallback.
pub fn analyze_python(code: &str) -> PythonSignals {
    if let Some(py) = find_python() {
        if let Some(sig) = run_ast(&py, code) {
            return sig;
        }
    }
    keyword_signals(code)
}

/// Analyze a Python snippet with an explicit interpreter (for tests).
pub fn analyze_python_with(python: &std::path::Path, code: &str) -> PythonSignals {
    run_ast(python, code).unwrap_or_else(|| keyword_signals(code))
}

/// P12 task 5: first-launch offline pip bootstrap. If the bundled embeddable
/// Python is present but lacks pip, run the bundled `get-pip.py` next to it.
/// Best-effort: returns Ok even when nothing to do.
pub fn bootstrap_bundled_python() -> anyhow::Result<()> {
    let Some(py) = bundled_python() else {
        return Ok(());
    };
    if !py.is_file() {
        return Ok(());
    }
    // pip already available?
    let mut pip_cmd = std::process::Command::new(&py);
    pip_cmd.args(["-m", "pip", "--version"]);
    crate::util::hide_console(&mut pip_cmd);
    let has_pip = pip_cmd
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if has_pip {
        return Ok(());
    }
    // Run the bundled get-pip.py — OFFLINE ONLY (W3.1). Never touch the network:
    // pip packages must be pre-supplied via a bundled `wheels/` dir. Offline, this
    // is best-effort and fails fast when no wheels are present.
    if let Some(dir) = py.parent() {
        let get_pip = dir.join("get-pip.py");
        if get_pip.is_file() {
            // The build populates `wheelhouse/` (see build/win/fetch-python-deps.ps1);
            // accept the legacy `wheels/` name too so an older bundle still works.
            let wheels = {
                let wh = dir.join("wheelhouse");
                if wh.is_dir() { wh } else { dir.join("wheels") }
            };
            let mut cmd = std::process::Command::new(&py);
            cmd.arg(&get_pip)
                .arg("--no-index")
                .arg("--no-warn-script-location")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if wheels.is_dir() {
                cmd.arg("--find-links").arg(&wheels);
            }
            crate::util::hide_console(&mut cmd);
            let _ = cmd.status();
        }
    }
    Ok(())
}

/// Embedded AST normalization script: emits a canonical structural signature
/// (imports + call targets + node skeleton) with literals stripped.
const NORMALIZE_SCRIPT: &str = r#"
import ast, json, sys
code = sys.stdin.read()
try:
    tree = ast.parse(code)
except Exception:
    print(json.dumps({"ok": False})); sys.exit(0)
imports = set()
calls = set()
skeleton = []
for node in ast.walk(tree):
    if isinstance(node, ast.Import):
        for a in node.names:
            imports.add("import:" + a.name.split(".")[0])
    elif isinstance(node, ast.ImportFrom):
        imports.add("from:" + (node.module or "").split(".")[0])
    elif isinstance(node, ast.Call):
        if isinstance(node.func, ast.Name):
            calls.add(node.func.id)
        elif isinstance(node.func, ast.Attribute):
            calls.add(node.func.attr)
    if isinstance(node, ast.Constant):
        skeleton.append("const")
    elif isinstance(node, ast.Name):
        skeleton.append("name")
    elif isinstance(node, ast.Attribute):
        skeleton.append("attr")
    else:
        skeleton.append(type(node).__name__)
sig = json.dumps({"imports": sorted(imports), "calls": sorted(calls), "skel": skeleton}, sort_keys=True)
print(json.dumps({"ok": True, "sig": sig}))
"#;

/// Run the normalization script against `code`.
fn run_normalize(python: &std::path::Path, code: &str) -> Option<String> {
    use std::io::Write;
    let mut cmd = std::process::Command::new(python);
    cmd.args(["-c", NORMALIZE_SCRIPT])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    crate::util::hide_console(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    child.stdin.as_mut()?.write_all(code.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(std::str::from_utf8(&out.stdout).ok()?.trim()).ok()?;
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return None;
    }
    v.get("sig").and_then(|x| x.as_str()).map(|s| s.to_string())
}

/// P13 task 3: pure-Rust fallback normalization (strip string/number literals,
/// collapse whitespace) — deterministic and testable without a Python runtime.
fn normalize_python_fallback(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\'' => {
                let quote = c;
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if chars[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push('_');
            }
            '0'..='9' => {
                out.push('#');
                while i < chars.len() && matches!(chars[i], '0'..='9' | '.' | 'e' | 'E' | 'x' | 'b' | 'o' | '+' | '-') {
                    i += 1;
                }
            }
            c if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// P13 task 3: normalized structural signature of a Python snippet (AST if an
/// interpreter is available, otherwise the pure-Rust fallback).
pub fn normalize_python(code: &str) -> String {
    if let Some(py) = find_python() {
        if let Some(sig) = run_normalize(&py, code) {
            return sig;
        }
    }
    normalize_python_fallback(code)
}

/// Stable FNV-1a 64-bit hash, hex-encoded (deterministic across runs).
fn fnv1a64(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// P13 task 3: signature string for a python_exec call (allowlist entry).
pub fn signature_for_python(code: &str) -> String {
    format!("sig:{}", fnv1a64(&normalize_python(code)))
}

/// P13 task 3: signature string for a file tool (allowlist entry = tool + path
/// prefix). The path is lowercased and slash-normalized so `C:\Foo\Bar` matches
/// `c:/foo/bar`.
pub fn signature_for_file(tool: &str, path: &str) -> String {
    let norm = path.replace('\\', "/").trim_end_matches('/').to_lowercase();
    format!("path:{tool}:{norm}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_network_read_is_high() {
        let s = PythonSignals { network: true, file_read: true, subprocess: false };
        assert_eq!(signals_to_risk(&s), RiskLevel::High);
    }

    #[test]
    fn signals_pure_computation_is_low() {
        let s = PythonSignals { network: false, file_read: false, subprocess: false };
        assert_eq!(signals_to_risk(&s), RiskLevel::Low);
    }

    #[test]
    fn signals_network_only_is_high() {
        let s = PythonSignals { network: true, file_read: false, subprocess: false };
        assert_eq!(signals_to_risk(&s), RiskLevel::High);
    }

    #[test]
    fn keyword_signals_detects_network_and_read() {
        let s = keyword_signals("import requests\nopen('/etc/passwd').read()");
        assert!(s.network);
        assert!(s.file_read);
    }

    #[test]
    fn keyword_signals_pure_computation() {
        let s = keyword_signals("x = 1 + 1\nprint(x)");
        assert!(!s.network);
        assert!(!s.file_read);
        assert!(!s.subprocess);
    }

    #[test]
    fn ast_analysis_matches_keyword_for_pure_code() {
        // Deterministic path: keyword fallback (no interpreter guarantee), but
        // analyze_python must not crash and must report low for pure code.
        let s = analyze_python("x = 2 + 3\nprint(x)");
        assert_eq!(signals_to_risk(&s), RiskLevel::Low);
    }

    #[test]
    fn normalize_fallback_strips_literals() {
        let a = normalize_python_fallback("import requests\nopen('/etc/passwd').read()");
        let b = normalize_python_fallback("import requests\nopen('/var/log/x').read()");
        assert_eq!(a, b, "differing literals must normalize to the same structure");
        assert!(!a.contains("/etc/passwd"), "literals must be stripped");
        assert!(a.contains("requests"), "imports must be preserved");
    }

    #[test]
    fn signature_for_python_stable_across_literals() {
        let s1 = signature_for_python("import requests\nopen('/a').read()");
        let s2 = signature_for_python("import requests\nopen('/b').read()");
        assert_eq!(s1, s2, "same structure, different literals → same signature");
        assert!(s1.starts_with("sig:"));
    }

    #[test]
    fn signature_for_file_uses_path_prefix() {
        let s = signature_for_file("write_file", "C:\\Users\\me\\docs\\a.txt");
        assert!(s.starts_with("path:write_file:c:/users/me/docs/a.txt"), "got {s}");
    }
}
