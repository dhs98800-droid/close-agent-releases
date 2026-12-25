//! The Windows ACL restricted-token runner (reference sandbox-windows-acl runner
//! parity). Built on every platform so the workspace stays neutral; only a
//! Windows host actually confines with it, other hosts print the documented
//! failure line and exit 127.
fn main() {
    std::process::exit(close_core::sandbox_windows::runner_main());
}
