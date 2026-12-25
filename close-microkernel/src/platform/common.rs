//! OS-independent building blocks shared by every platform backend.
//!
//! Everything in here is plain `std`: the file system, network, time, crypto
//! and random subsystems, plus the child-process bookkeeping. A backend module
//! (`unix`, `windows`, `portable`) implements the `Platform` traits on top of
//! these and owns whatever actually differs per OS.

use super::{Crypto, FileMetadata, FileSystem, Network, ProcessHandle, ProcessResult, Random, Time};
use std::path::Path;
use std::time::Duration;

/// `std::fs`-backed file system.
pub(crate) struct DefaultFs;

impl FileSystem for DefaultFs {
    fn read(&self, path: &Path) -> anyhow::Result<Vec<u8>> {
        Ok(std::fs::read(path)?)
    }

    fn write(&self, path: &Path, data: &[u8]) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(std::fs::write(path, data)?)
    }

    fn delete(&self, path: &Path) -> anyhow::Result<()> {
        Ok(std::fs::remove_file(path)?)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn list_dir(&self, path: &Path) -> anyhow::Result<Vec<String>> {
        let mut result = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                result.push(name.to_string());
            }
        }
        Ok(result)
    }

    fn metadata(&self, path: &Path) -> anyhow::Result<FileMetadata> {
        let meta = std::fs::metadata(path)?;
        Ok(FileMetadata {
            size: meta.len(),
            is_dir: meta.is_dir(),
            modified: meta.modified().ok(),
        })
    }
}

/// `std::net`-backed network stack.
pub(crate) struct DefaultNetwork;

impl Network for DefaultNetwork {
    fn tcp_connect(&self, addr: &str) -> anyhow::Result<()> {
        std::net::TcpStream::connect(addr)?;
        Ok(())
    }

    fn tcp_listen(&self, addr: &str) -> anyhow::Result<()> {
        std::net::TcpListener::bind(addr)?;
        Ok(())
    }

    fn udp_bind(&self, addr: &str) -> anyhow::Result<()> {
        std::net::UdpSocket::bind(addr)?;
        Ok(())
    }

    fn resolve(&self, host: &str) -> anyhow::Result<Vec<std::net::IpAddr>> {
        use std::net::ToSocketAddrs;
        // Real DNS resolution via the std `ToSocketAddrs` trait, which walks
        // the system resolver and returns every A/AAAA record.
        let addrs: Vec<_> = (host, 0u16)
            .to_socket_addrs()
            .map_err(|e| anyhow::anyhow!("DefaultNetwork::resolve({host}): {e}"))?
            .map(|sa| sa.ip())
            .collect();
        if addrs.is_empty() {
            anyhow::bail!("DefaultNetwork::resolve({host}): no addresses returned");
        }
        Ok(addrs)
    }
}

/// `std::time`-backed clock.
pub(crate) struct DefaultTime;

impl Time for DefaultTime {
    fn now(&self) -> std::time::SystemTime {
        std::time::SystemTime::now()
    }

    fn monotonic(&self) -> std::time::Instant {
        std::time::Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration)
    }
}

/// Crypto backed by the `sha2` / `blake3` / `rand` crates.
pub(crate) struct DefaultCrypto;

impl Crypto for DefaultCrypto {
    fn random_bytes(&self, buf: &mut [u8]) {
        use rand::Rng;
        rand::thread_rng().fill(buf);
    }

    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.finalize().into()
    }

    fn blake3(&self, data: &[u8]) -> [u8; 32] {
        *blake3::hash(data).as_bytes()
    }
}

/// Random source backed by the `rand` / `uuid` crates.
pub(crate) struct DefaultRandom;

impl Random for DefaultRandom {
    fn next_u64(&self) -> u64 {
        use rand::Rng;
        rand::thread_rng().gen()
    }

    fn next_bytes(&self, buf: &mut [u8]) {
        use rand::Rng;
        rand::thread_rng().fill(buf);
    }

    fn gen_uuid(&self) -> uuid::Uuid {
        uuid::Uuid::new_v4()
    }
}

/// Process-wide table of live children, keyed by pid.
///
/// The map is process-local (no cross-process sharing needed) so a plain
/// `Mutex<HashMap>` behind a `OnceLock` is enough.
mod process_table {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    type Child = std::process::Child;

    fn table() -> &'static Mutex<HashMap<u32, Child>> {
        static TABLE: OnceLock<Mutex<HashMap<u32, Child>>> = OnceLock::new();
        TABLE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// v1.0.81: recover from poisoning. This table is process-wide; one panic
    /// while it was held would otherwise make every later spawn/wait/kill
    /// panic too, i.e. the microkernel could never start or stop a process
    /// again. A poisoned map of live children is still a valid map.
    pub fn insert(pid: u32, child: Child) {
        table()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid, child);
    }

    pub fn take(pid: u32) -> Option<Child> {
        table().lock().unwrap_or_else(|e| e.into_inner()).remove(&pid)
    }
}

/// Spawn `cmd` with piped stdout/stderr and remember the child.
pub(crate) fn spawn_tracked(cmd: &str, args: &[&str]) -> anyhow::Result<ProcessHandle> {
    let child = std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let pid = child.id();
    process_table::insert(pid, child);
    Ok(ProcessHandle(pid))
}

/// Best-effort kill of a tracked child.
pub(crate) fn kill_tracked(handle: ProcessHandle) -> anyhow::Result<()> {
    if let Some(mut child) = process_table::take(handle.0) {
        // Best-effort: ignore "not found" since the child may already have
        // exited. Don't double-wait on error paths; a caller that wants the
        // status calls wait() next.
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// Reap a tracked child and collect everything it wrote.
///
/// KRN-016: the pipes are drained **while** `wait()` runs, on their own
/// threads. Reading them after `wait()` deadlocks as soon as the child writes
/// more than the OS pipe buffer (~64 KiB): the child blocks in write, the
/// parent blocks in wait, and neither side moves again.
pub(crate) fn wait_tracked(handle: ProcessHandle) -> anyhow::Result<ProcessResult> {
    let mut child = process_table::take(handle.0).ok_or_else(|| {
        anyhow::anyhow!("Process::wait: unknown handle {:?}", handle.0)
    })?;

    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        })
    };
    let stdout_reader = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>));
    let stderr_reader = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>));

    let status = child.wait()?;

    let stdout = stdout_reader
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let stderr = stderr_reader
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();

    Ok(ProcessResult {
        exit_code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

/// Read an environment variable.
pub(crate) fn env_var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// This process's id.
pub(crate) fn current_pid() -> u32 {
    std::process::id()
}
