//! Platform abstraction layer (L0)
//!
//! Provides unified interfaces for:
//! - File system operations
//! - Process management
//! - Network operations
//! - Time
//! - Crypto
//! - Random
//!
//! KRN-017: the traits below are implemented by one backend module per OS —
//! `unix`, `windows`, and a `portable` fallback for every other target. Each
//! target compiles a concrete `Platform` implementation, so this layer is an
//! actual abstraction instead of a single `std` shim with a `cfg!` in a test.
//! Shared, OS-independent pieces live in `common`; a backend owns whatever
//! really differs per OS (for unix and windows that is the shell).

use std::path::Path;
use std::time::Duration;

/// Platform trait - implemented per OS
pub trait Platform: Send + Sync {
    /// Stable name of the backend selected for this target. Each backend
    /// reports its own identity (rather than reading `env::consts::OS`), which
    /// is what makes the `cfg` selection testable.
    fn name(&self) -> &'static str {
        std::env::consts::OS
    }

    fn fs(&self) -> &dyn FileSystem;
    fn process(&self) -> &dyn Process;
    fn network(&self) -> &dyn Network;
    fn time(&self) -> &dyn Time;
    fn crypto(&self) -> &dyn Crypto;
    fn random(&self) -> &dyn Random;
}

/// File system interface
pub trait FileSystem: Send + Sync {
    fn read(&self, path: &Path) -> anyhow::Result<Vec<u8>>;
    fn write(&self, path: &Path, data: &[u8]) -> anyhow::Result<()>;
    fn delete(&self, path: &Path) -> anyhow::Result<()>;
    fn exists(&self, path: &Path) -> bool;
    fn list_dir(&self, path: &Path) -> anyhow::Result<Vec<String>>;
    fn metadata(&self, path: &Path) -> anyhow::Result<FileMetadata>;
}

/// File metadata
#[derive(Clone, Debug)]
pub struct FileMetadata {
    pub size: u64,
    pub is_dir: bool,
    pub modified: Option<std::time::SystemTime>,
}

/// Process interface
pub trait Process: Send + Sync {
    fn spawn(&self, cmd: &str, args: &[&str]) -> anyhow::Result<ProcessHandle>;
    fn kill(&self, handle: ProcessHandle) -> anyhow::Result<()>;
    fn wait(&self, handle: ProcessHandle) -> anyhow::Result<ProcessResult>;
    fn env(&self, key: &str) -> Option<String>;
    fn current_pid(&self) -> u32;

    /// Run a shell one-liner through this platform's own shell (`sh -c` on
    /// unix, `cmd /C` on windows), with stdout/stderr captured.
    ///
    /// KRN-017: callers must never hard-code the shell syntax; the per-OS
    /// backend decides it.
    fn run_shell(&self, script: &str) -> anyhow::Result<ProcessHandle> {
        let (cmd, args) = shell_command(script);
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.spawn(&cmd, &arg_refs)
    }
}

#[derive(Copy, Clone, Debug)]
pub struct ProcessHandle(pub u32);

#[derive(Clone, Debug)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Network interface
pub trait Network: Send + Sync {
    fn tcp_connect(&self, addr: &str) -> anyhow::Result<()>;
    fn tcp_listen(&self, addr: &str) -> anyhow::Result<()>;
    fn udp_bind(&self, addr: &str) -> anyhow::Result<()>;
    fn resolve(&self, host: &str) -> anyhow::Result<Vec<std::net::IpAddr>>;
}

/// Time interface
pub trait Time: Send + Sync {
    fn now(&self) -> std::time::SystemTime;
    fn monotonic(&self) -> std::time::Instant;
    fn sleep(&self, duration: Duration);
}

/// Crypto interface
pub trait Crypto: Send + Sync {
    fn random_bytes(&self, buf: &mut [u8]);
    fn sha256(&self, data: &[u8]) -> [u8; 32];
    fn blake3(&self, data: &[u8]) -> [u8; 32];
}

/// Random interface
pub trait Random: Send + Sync {
    fn next_u64(&self) -> u64;
    fn next_bytes(&self, buf: &mut [u8]);
    fn gen_uuid(&self) -> uuid::Uuid;
}

// === Backend selection: exactly one implementation is compiled per target ===

mod common;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(not(any(unix, windows)))]
mod portable;

/// The `Platform` implementation for the target being compiled.
#[cfg(unix)]
pub use unix::UnixPlatform as DefaultPlatform;
#[cfg(windows)]
pub use windows::WindowsPlatform as DefaultPlatform;
#[cfg(not(any(unix, windows)))]
pub use portable::PortablePlatform as DefaultPlatform;

/// The shell invocation for this target, used by `Process::run_shell`.
#[cfg(unix)]
use unix::shell_command;
#[cfg(windows)]
use windows::shell_command;
#[cfg(not(any(unix, windows)))]
use portable::shell_command;

#[cfg(test)]
mod tests {
    use super::common::{
        DefaultCrypto, DefaultFs, DefaultNetwork, DefaultRandom, DefaultTime,
    };
    use super::*;

    #[test]
    fn default_platform_available() {
        let p = DefaultPlatform;
        let _ = p.fs();
        let _ = p.process();
        let _ = p.network();
        let _ = p.time();
        let _ = p.crypto();
        let _ = p.random();
    }

    /// KRN-017: the selected backend must be the per-OS implementation, not a
    /// single generic shim.
    #[test]
    fn platform_backend_is_selected_per_os() {
        let expected = if cfg!(windows) {
            "windows"
        } else if cfg!(unix) {
            "unix"
        } else {
            "portable"
        };
        assert_eq!(DefaultPlatform.name(), expected);
    }

    #[test]
    fn fs_read_write_roundtrip() {
        let fs = DefaultFs;
        let dir = std::env::temp_dir();
        let path = dir.join(format!("close_test_{}.tmp", std::process::id()));
        let data = b"hello platform";
        fs.write(&path, data).unwrap();
        assert!(fs.exists(&path));
        let read = fs.read(&path).unwrap();
        assert_eq!(read, data);
        let meta = fs.metadata(&path).unwrap();
        assert!(!meta.is_dir);
        assert_eq!(meta.size as usize, data.len());
        fs.delete(&path).unwrap();
        assert!(!fs.exists(&path));
    }

    #[test]
    fn fs_list_dir() {
        let fs = DefaultFs;
        let dir = std::env::temp_dir();
        let entries = fs.list_dir(&dir).unwrap();
        assert!(!entries.is_empty());
    }

    #[test]
    fn time_provides_now() {
        let t = DefaultTime;
        let before = std::time::SystemTime::now();
        let now = t.now();
        assert!(now >= before);
        let _mono = t.monotonic();
    }

    #[test]
    fn crypto_hashes_are_deterministic() {
        let c = DefaultCrypto;
        let data = b"close-agent";
        let h1 = c.sha256(data);
        let h2 = c.sha256(data);
        assert_eq!(h1, h2);
        let b1 = c.blake3(data);
        assert_eq!(b1, c.blake3(data));
        // Different input → different hash
        assert_ne!(c.sha256(b"a"), c.sha256(b"b"));
    }

    #[test]
    fn random_produces_unique_uuids() {
        let r = DefaultRandom;
        let a = r.gen_uuid();
        let b = r.gen_uuid();
        assert_ne!(a, b);
    }

    #[test]
    fn crypto_random_fills_buffer() {
        let c = DefaultCrypto;
        let mut buf = [0u8; 32];
        c.random_bytes(&mut buf);
        assert!(buf.iter().any(|&b| b != 0));
    }

    /// P-FIX regression: `Process::wait` used to be a no-op returning empty
    /// stdout/stderr + exit_code 0. It must actually reap the child and return
    /// its real output.
    #[test]
    fn process_wait_returns_real_output() {
        let p = DefaultPlatform.process();
        let handle = p.run_shell("echo hello-platform").unwrap();
        let result = p.wait(handle).unwrap();
        assert_eq!(result.exit_code, 0, "exit code should be 0");
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("hello-platform"),
            "stdout should carry the child's output, got: {:?}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    /// KRN-016 regression: `wait` called `child.wait()` before draining the
    /// pipes. A child that writes more than the OS pipe buffer (~64 KiB) blocks
    /// on write forever while the parent blocks on wait: a deadlock.
    #[cfg(unix)]
    #[test]
    fn process_wait_reads_large_output_without_deadlocking() {
        let p = DefaultPlatform.process();
        // 5000 lines x 41 bytes = 205000 bytes on stdout, well over 64 KiB.
        let script =
            "i=0; while [ $i -lt 5000 ]; do echo 0123456789abcdef0123456789abcdef0123456789ab; i=$((i+1)); done";
        let handle = p.run_shell(script).unwrap();
        let result = p.wait(handle).unwrap();
        assert_eq!(result.exit_code, 0, "child should exit cleanly");
        assert!(
            result.stdout.len() > 64 * 1024,
            "stdout was truncated to {} bytes; the child blocked on a full pipe",
            result.stdout.len()
        );
    }

    /// P-FIX regression: `DefaultNetwork::resolve` used to parse "{host}:0",
    /// which only worked for literal IP:port strings. A real hostname must
    /// resolve via the system DNS (ToSocketAddrs).
    #[test]
    fn network_resolve_resolves_hostname() {
        let n = DefaultNetwork;
        let addrs = n.resolve("localhost").unwrap();
        assert!(
            !addrs.is_empty(),
            "localhost must resolve to at least one address"
        );
        // localhost is either 127.0.0.1 or ::1 — accept both.
        assert!(
            addrs.iter().any(|a| a.is_loopback()),
            "localhost should be a loopback address, got {:?}",
            addrs
        );
    }
}
