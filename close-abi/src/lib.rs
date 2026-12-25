//! Close Agent plugin ABI (v1).
//!
//! **Not Cap'n Proto** — for this project's scale we use a small, versioned
//! import/export table over the WebAssembly sandbox instead (see
//! `docs/adr/0003-plugin-abi.md`). This module is the single source of truth for
//! the ABI version, the guest exports the host relies on, the host functions a
//! guest may import, and the semver compatibility rule.
//!
//! ## Contract (WASM, `wasm32`)
//!
//! Guest **exports**:
//! - `memory` : the guest linear memory (`i32` addressing)
//! - `alloc(len: i32) -> i32` : allocate `len` bytes, return a pointer
//! - `run(name_ptr: i32, name_len: i32, args_ptr: i32, args_len: i32) -> i64`
//!   : `name`/`args` are UTF-8 JSON; the packed return is
//!   `(result_ptr << 32) | result_len`, or `0` on failure. `result` is a JSON
//!   object `{ "ok": bool, "output": string }`.
//!
//! Guest **imports** (module `env`):
//! - `host_log(ptr, len)`
//! - `host_read_file(path_ptr, path_len) -> i64` (packed result; capability-gated)
//! - `host_write_file(path_ptr, path_len, data_ptr, data_len) -> i32` (0 = ok)
//! - `host_call_llm(prompt_ptr, prompt_len) -> i64` (packed result)
//! - `host_register_tool(name_ptr, name_len, desc_ptr, desc_len, schema_ptr, schema_len) -> i32`

/// Semver ABI version. Bump the major on any breaking change to the contract.
pub const ABI_VERSION: &str = "1.0.0";

/// Guest export: linear memory.
pub const EXPORT_MEMORY: &str = "memory";
/// Guest export: `alloc(len)->ptr`.
pub const EXPORT_ALLOC: &str = "alloc";
/// Guest export: the tool entry point.
pub const EXPORT_RUN: &str = "run";

/// Import module name for host functions.
pub const IMPORT_MODULE: &str = "env";
/// The host functions a guest may import (v1).
pub const HOST_IMPORTS: &[&str] = &[
    "host_log",
    "host_read_file",
    "host_write_file",
    "host_call_llm",
    "host_register_tool",
];

/// Pack a `(ptr, len)` pair into the `i64` the ABI returns.
pub fn pack(ptr: i32, len: i32) -> i64 {
    ((ptr as i64) << 32) | (len as i64 & 0xffff_ffff)
}

/// Unpack an `i64` returned by a guest export into `(ptr, len)`.
pub fn unpack(v: i64) -> (i32, i32) {
    (((v >> 32) as i32), (v & 0xffff_ffff) as i32)
}

/// The JSON envelope a guest returns from `run` (and string-returning hosts).
pub const RESULT_KEYS: [&str; 2] = ["ok", "output"];

/// Semver compatibility: a guest built for the same major version is accepted.
pub fn is_compatible(guest_abi: &str) -> bool {
    let major = |s: &str| s.split('.').next().unwrap_or("").trim().to_string();
    !guest_abi.is_empty() && major(guest_abi) == major(ABI_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack_roundtrip() {
        let v = pack(0x1234_5678u32 as i32, 0x9abc);
        let (p, l) = unpack(v);
        assert_eq!(p, 0x1234_5678u32 as i32);
        assert_eq!(l, 0x9abc);
    }

    #[test]
    fn semver_major_compat() {
        assert!(is_compatible("1.0.0"));
        assert!(is_compatible("1.9.3"));
        assert!(!is_compatible("2.0.0"));
        assert!(!is_compatible("0.9.0"));
        assert!(!is_compatible(""));
    }

    #[test]
    fn host_import_table_is_stable() {
        assert_eq!(HOST_IMPORTS.len(), 5);
        assert!(HOST_IMPORTS.contains(&"host_register_tool"));
    }
}
