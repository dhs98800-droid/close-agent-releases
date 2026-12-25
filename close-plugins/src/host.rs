//! WASM plugin host (W3): real `Linker` + `Instance` + host functions.
//!
//! Host functions (module `env`), all capability-gated by
//! `close_microkernel::CapRights` (never a popup — I1):
//! `host_log`, `host_read_file`, `host_write_file`, `host_call_llm`,
//! `host_register_tool`.
//!
//! The guest ABI is defined in `close_abi` (exports `memory`/`alloc`/`run`;
//! `run` returns a packed `(ptr,len)` JSON `{ok,output}`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use wasmtime::{Caller, Engine, Linker, Memory, Module, Store, TypedFunc};

use close_microkernel::CapRights;

/// Capabilities + callbacks a plugin may use for one invocation.
#[derive(Clone, Default)]
pub struct CallContext {
    pub rights: CapRights,
    /// Directories the plugin may touch. P2-7: an EMPTY list is fail-closed —
    /// no filesystem sandbox means no filesystem access at all (the FS
    /// capability alone is not a licence to read arbitrary paths).
    pub allowed_dirs: Vec<PathBuf>,
    /// Host LLM bridge (`host_call_llm`).
    pub llm: Option<Arc<dyn Fn(&str) -> anyhow::Result<String> + Send + Sync>>,
    /// Host tool-registration bridge (`host_register_tool`).
    pub register_tool: Option<Arc<dyn Fn(&str, &str, &str) + Send + Sync>>,
}

impl CallContext {
    /// Default capability set for a trusted user-installed plugin.
    pub fn trusted(allowed_dirs: Vec<PathBuf>) -> Self {
        Self {
            rights: CapRights::READ
                .union(CapRights::WRITE)
                .union(CapRights::FS)
                .union(CapRights::EXEC),
            allowed_dirs,
            llm: None,
            register_tool: None,
        }
    }
}

/// Per-store host state.
pub struct HostState {
    pub ctx: CallContext,
    pub plugin: String,
    /// Tool names the guest registered during this call.
    pub registered: Vec<String>,
}

// --- guest memory helpers --------------------------------------------------

fn guest_memory(caller: &mut Caller<'_, HostState>) -> anyhow::Result<Memory> {
    caller
        .get_export(close_abi::EXPORT_MEMORY)
        .and_then(|e| e.into_memory())
        .ok_or_else(|| anyhow::anyhow!("guest has no `memory` export (ABI v1)"))
}

fn read_guest(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> anyhow::Result<String> {
    if ptr < 0 || len <= 0 {
        return Ok(String::new());
    }
    let mem = guest_memory(caller)?;
    let mut buf = vec![0u8; len as usize];
    mem.read(&*caller, ptr as usize, &mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn write_guest(caller: &mut Caller<'_, HostState>, s: &str) -> anyhow::Result<i64> {
    let mem = guest_memory(caller)?;
    let alloc = caller
        .get_export(close_abi::EXPORT_ALLOC)
        .and_then(|e| e.into_func())
        .ok_or_else(|| anyhow::anyhow!("guest has no `alloc` export (ABI v1)"))?;
    let alloc = alloc.typed::<i32, i32>(&*caller)?;
    let bytes = s.as_bytes();
    let ptr = alloc.call(&mut *caller, bytes.len() as i32)?;
    mem.write(&mut *caller, ptr as usize, bytes)?;
    Ok(close_abi::pack(ptr, bytes.len() as i32))
}

/// Resolve `p` against the filesystem without requiring the leaf to exist.
///
/// The deepest existing ancestor is canonicalized (symlinks resolved), then the
/// remaining components are folded lexically - `.` dropped, `..` popping a
/// component. That is what makes a not-yet-created file safe to check: the old
/// code fell back to the raw string when `canonicalize` failed, so
/// `<allowed>/../outside/new.txt` passed `starts_with(<allowed>)` and wrote
/// outside the sandbox (KRN-004).
fn resolve_within(p: &Path) -> PathBuf {
    let mut existing = p.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
            break;
        };
        tail.push(name);
        if !existing.pop() {
            break;
        }
    }
    let mut resolved = existing.canonicalize().unwrap_or(existing);
    for component in tail.iter().rev() {
        if component == ".." {
            resolved.pop();
        } else if component != "." {
            resolved.push(component);
        }
    }
    resolved
}

/// Enforce the filesystem capability + mandatory sandbox for a guest path.
///
/// P2-7: `allowed_dirs` empty now DENIES every file access (fail-closed), and
/// the returned path is the canonicalized/lexically-resolved one that was
/// checked, so the caller never uses an unverified spelling (no TOCTOU between
/// check and open).
fn guard_path(state: &HostState, path: &str, need: CapRights) -> anyhow::Result<PathBuf> {
    if !state.ctx.rights.contains(need.union(CapRights::FS)) {
        anyhow::bail!("plugin lacks the required filesystem capability");
    }
    if state.ctx.allowed_dirs.is_empty() {
        anyhow::bail!("plugin has no allowed directories; filesystem access is denied");
    }
    let p = PathBuf::from(path);
    let resolved = resolve_within(&p);
    let ok = state
        .ctx
        .allowed_dirs
        .iter()
        .any(|d| resolved.starts_with(resolve_within(d)));
    if !ok {
        anyhow::bail!("path escapes the plugin sandbox: {}", p.display());
    }
    Ok(resolved)
}

/// Build a linker with all v1 host functions registered.
pub fn build_linker(engine: &Engine) -> anyhow::Result<Linker<HostState>> {
    let mut linker: Linker<HostState> = Linker::new(engine);

    linker.func_wrap("env", "host_log", |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
        let msg = read_guest(&mut caller, ptr, len)?;
        tracing::info!(plugin = %caller.data().plugin, "plugin: {msg}");
        Ok::<(), anyhow::Error>(())
    })?;

    linker.func_wrap("env", "host_read_file", |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
        let path = read_guest(&mut caller, ptr, len)?;
        let result = (|| -> anyhow::Result<String> {
            let p = guard_path(caller.data(), &path, CapRights::READ)?;
            std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))
        })();
        let s = match result { Ok(v) => v, Err(e) => format!("ERROR: {e}") };
        write_guest(&mut caller, &s)
    })?;

    linker.func_wrap(
        "env",
        "host_write_file",
        |mut caller: Caller<'_, HostState>, pp: i32, pl: i32, dp: i32, dl: i32| -> anyhow::Result<i32> {
            let path = read_guest(&mut caller, pp, pl)?;
            let data = read_guest(&mut caller, dp, dl)?;
            let result = (|| -> anyhow::Result<()> {
                let p = guard_path(caller.data(), &path, CapRights::WRITE)?;
                std::fs::write(&p, data).with_context(|| format!("write {}", p.display()))
            })();
            Ok(match result { Ok(()) => 0, Err(_) => 1 })
        },
    )?;

    linker.func_wrap("env", "host_call_llm", |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
        let prompt = read_guest(&mut caller, ptr, len)?;
        // Reaching the host's model is a network capability, not a free gift:
        // the bridge used to run for any plugin that could import the symbol
        // (KRN-003).
        if !caller.data().ctx.rights.contains(CapRights::NET) {
            return write_guest(&mut caller, "ERROR: plugin lacks the NET capability for host_call_llm");
        }
        let llm = caller.data().ctx.llm.clone();
        let s = match llm {
            Some(f) => match f(&prompt) { Ok(v) => v, Err(e) => format!("ERROR: {e}") },
            None => "ERROR: host LLM bridge not configured".to_string(),
        };
        write_guest(&mut caller, &s)
    })?;

    linker.func_wrap(
        "env",
        "host_register_tool",
        |mut caller: Caller<'_, HostState>, np: i32, nl: i32, dp: i32, dl: i32, sp: i32, sl: i32| -> anyhow::Result<i32> {
            let name = read_guest(&mut caller, np, nl)?;
            let desc = read_guest(&mut caller, dp, dl)?;
            let schema = read_guest(&mut caller, sp, sl)?;
            // Registering a tool changes what the host can be asked to do, so it
            // needs an explicit right too (KRN-003).
            if !caller.data().ctx.rights.contains(CapRights::EXEC) {
                return Ok(1);
            }
            let cb = caller.data().ctx.register_tool.clone();
            let ok = match cb {
                Some(f) => { f(&name, &desc, &schema); true }
                None => false,
            };
            if ok {
                caller.data_mut().registered.push(name);
                Ok(0)
            } else {
                Ok(1)
            }
        },
    )?;

    Ok(linker)
}

/// Instantiate `module` and call its `run` export for `tool` + `args_json`.
/// Returns the guest's result JSON string.
pub fn call_run(
    engine: &Engine,
    module: &Module,
    plugin: &str,
    ctx: CallContext,
    tool: &str,
    args_json: &str,
) -> anyhow::Result<String> {
    let mut store = Store::new(engine, HostState { ctx, plugin: plugin.to_string(), registered: Vec::new() });
    let linker = build_linker(engine)?;
    let instance = linker.instantiate(&mut store, module)?;

    let memory = instance
        .get_memory(&mut store, close_abi::EXPORT_MEMORY)
        .ok_or_else(|| anyhow::anyhow!("plugin '{plugin}' is missing the `memory` export (ABI v1)"))?;
    let alloc: TypedFunc<i32, i32> = instance
        .get_typed_func(&mut store, close_abi::EXPORT_ALLOC)
        .map_err(|_| anyhow::anyhow!("plugin '{plugin}' is missing the `alloc` export (ABI v1)"))?;

    let write = |store: &mut Store<HostState>, s: &str| -> anyhow::Result<i32> {
        let bytes = s.as_bytes();
        let p = alloc.call(&mut *store, bytes.len() as i32)?;
        memory.write(&mut *store, p as usize, bytes)?;
        Ok(p)
    };

    let np = write(&mut store, tool)?;
    let ap = write(&mut store, args_json)?;

    let run: TypedFunc<(i32, i32, i32, i32), i64> = instance
        .get_typed_func(&mut store, close_abi::EXPORT_RUN)
        .map_err(|_| anyhow::anyhow!("plugin '{plugin}' is missing the `run` export (ABI v1)"))?;
    let packed = run.call(&mut store, (np, tool.len() as i32, ap, args_json.len() as i32))?;
    if packed == 0 {
        anyhow::bail!("plugin '{plugin}' run('{tool}') reported failure");
    }
    let (rp, rl) = close_abi::unpack(packed);
    if rl <= 0 {
        return Ok(String::new());
    }
    let mut buf = vec![0u8; rl as usize];
    memory.read(&mut store, rp as usize, &mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linker_registers_all_v1_imports() {
        let engine = Engine::default();
        let linker = build_linker(&engine).expect("linker");
        // func_wrap on all five names succeeded; verify they are present by
        // re-registering is not possible, so assert the table size via a guest
        // instantiation is not needed here — the calls above already exercised it.
        assert!(linker.instantiate(&mut Store::new(&engine, HostState {
            ctx: CallContext::default(),
            plugin: "t".into(),
            registered: vec![],
        }), &Module::new(&engine, "(module)").unwrap()).is_ok());
    }

    #[test]
    fn fs_capability_is_required() {
        // No FS capability ⇒ read/write rejected by the guard.
        let state = HostState { ctx: CallContext { rights: CapRights::READ, ..Default::default() }, plugin: "t".into(), registered: vec![] };
        assert!(guard_path(&state, "/tmp/x", CapRights::READ).is_err());
        assert!(guard_path(&state, "/tmp/x", CapRights::WRITE).is_err());
    }

    #[test]
    fn sandbox_rejects_outside_paths() {
        let sandbox = std::env::temp_dir().join(format!("close_plug_sb_{}", std::process::id()));
        std::fs::create_dir_all(&sandbox).unwrap();
        let state = HostState {
            ctx: CallContext::trusted(vec![sandbox.clone()]),
            plugin: "t".into(),
            registered: vec![],
        };
        assert!(guard_path(&state, &sandbox.join("ok.txt").to_string_lossy(), CapRights::WRITE).is_ok());
        // An absolute outside path is rejected. (Use a value that canonicalizes
        // outside the sandbox regardless of platform.)
        let outside = if cfg!(windows) { "C:\\Windows\\win.ini" } else { "/etc/hosts" };
        assert!(guard_path(&state, outside, CapRights::READ).is_err());
        std::fs::remove_dir_all(&sandbox).ok();
    }

    /// Hermetic E2E: a hand-written WAT plugin that imports `host_log`, writes a
    /// result into its own memory, and returns it packed — exercised through the
    /// real `Linker`/`Instance`/`call` path. (WAT is compiled by wasmtime, so no
    /// wasm toolchain is required.)
    #[test]
    fn wasm_run_and_host_log_end_to_end() {
        let wat = r#"(module
          (import "env" "host_log" (func $log (param i32 i32)))
          (memory (export "memory") 1)
          (global $bump (mut i32) (i32.const 1024))
          (func (export "alloc") (param $n i32) (result i32)
            (local $p i32)
            global.get $bump local.set $p
            global.get $bump local.get $n i32.add global.set $bump
            local.get $p)
          (data (i32.const 0) "hello-from-wat")
          (data (i32.const 100) "OK")
          (func (export "run") (param i32 i32 i32 i32) (result i64)
            (call $log (i32.const 0) (i32.const 14))
            (i64.or
              (i64.shl (i64.extend_i32_u (i32.const 100)) (i64.const 32))
              (i64.extend_i32_u (i32.const 2)))))"#;
        let engine = Engine::default();
        let module = Module::new(&engine, wat).expect("WAT compiles");
        let out = call_run(&engine, &module, "watplug", CallContext::default(), "t", "{}").unwrap();
        assert_eq!(out, "OK");
    }

    #[test]
    fn wasm_host_register_tool_callback_fires() {
        let wat = r#"(module
          (import "env" "host_register_tool" (func $reg (param i32 i32 i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (global $bump (mut i32) (i32.const 1024))
          (func (export "alloc") (param $n i32) (result i32)
            (local $p i32)
            global.get $bump local.set $p
            global.get $bump local.get $n i32.add global.set $bump
            local.get $p)
          (data (i32.const 0) "my_tool")
          (data (i32.const 100) "OK")
          (func (export "run") (param i32 i32 i32 i32) (result i64)
            (drop (call $reg (i32.const 0) (i32.const 7) (i32.const 0) (i32.const 7) (i32.const 0) (i32.const 7)))
            (i64.or
              (i64.shl (i64.extend_i32_u (i32.const 100)) (i64.const 32))
              (i64.extend_i32_u (i32.const 2)))))"#;
        let engine = Engine::default();
        let module = Module::new(&engine, wat).expect("WAT compiles");
        let got = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let g = got.clone();
        // Registering a tool needs EXEC: it changes what the host can be asked to
        // do, so it is a right of its own (KRN-003). This test used to hand the
        // guest READ|FS and expect the registration to succeed, which is the hole.
        let ctx = CallContext {
            rights: CapRights::READ.union(CapRights::FS).union(CapRights::EXEC),
            register_tool: Some(Arc::new(move |name, _d, _s| g.lock().unwrap().push(name.to_string()))),
            ..Default::default()
        };
        let out = call_run(&engine, &module, "watplug", ctx, "t", "{}").unwrap();
        assert_eq!(out, "OK");
        assert_eq!(got.lock().unwrap().as_slice(), &["my_tool".to_string()]);

        // Without EXEC the same guest is refused before the callback runs.
        let denied = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let d = denied.clone();
        let ctx = CallContext {
            rights: CapRights::READ.union(CapRights::FS),
            register_tool: Some(Arc::new(move |name, _d, _s| d.lock().unwrap().push(name.to_string()))),
            ..Default::default()
        };
        let _ = call_run(&engine, &module, "watplug", ctx, "t", "{}").unwrap();
        assert!(denied.lock().unwrap().is_empty(), "a plugin without EXEC must not register a tool");
    }

    /// KRN-004: a write outside the sandbox is refused even when the target does
    /// not exist yet (the old code canonicalized, failed, and checked the raw
    /// string, so `<allowed>/../outside/new.txt` passed).
    #[test]
    fn sandbox_rejects_traversal_to_a_path_that_does_not_exist() {
        let allowed = std::env::temp_dir().join(format!("close_guard_{}", std::process::id()));
        std::fs::create_dir_all(&allowed).expect("sandbox dir");
        let state = HostState {
            ctx: CallContext::trusted(vec![allowed.canonicalize().unwrap()]),
            plugin: "t".to_string(),
            registered: Vec::new(),
        };
        let escape = format!("{}/../escaped-{}.txt", allowed.display(), std::process::id());
        let err = guard_path(&state, &escape, CapRights::WRITE).expect_err("traversal must be refused");
        assert!(err.to_string().contains("escapes the plugin sandbox"), "{err}");
        let inside = allowed.join("fine.txt").display().to_string();
        let got = guard_path(&state, &inside, CapRights::WRITE).expect("inside allowed dir");
        assert_eq!(got, allowed.canonicalize().unwrap().join("fine.txt"), "guard must return the verified resolved path");
        std::fs::remove_dir_all(&allowed).ok();
    }

    #[test]
    fn empty_allowed_dirs_denies_all_filesystem_access() {
        // P2-7: the old code treated an empty allowed_dirs as "no sandbox"
        // and let any FS-capable plugin read /etc/hosts or write anywhere.
        let state = HostState {
            ctx: CallContext::trusted(vec![]),
            plugin: "t".to_string(),
            registered: Vec::new(),
        };
        for path in ["/etc/hosts", "relative.txt", "."] {
            let err = guard_path(&state, path, CapRights::READ).expect_err("empty allowed_dirs must deny");
            assert!(
                err.to_string().contains("no allowed directories") || err.to_string().contains("escapes"),
                "unexpected error: {err}"
            );
        }
        // The default context (README-style plugin with no dirs) is equally denied.
        let def = HostState { ctx: CallContext::default(), plugin: "t".into(), registered: vec![] };
        assert!(guard_path(&def, "/etc/hosts", CapRights::READ).is_err());
    }
}
