//! Unix backend (Linux, macOS, the BSDs, …).
//!
//! KRN-017: this file is the per-OS implementation behind `platform::mod`. The
//! `cfg` selection in the parent module picks it on `cfg(unix)`; anything that
//! is pure `std` is shared through `common`, and whatever actually differs per
//! OS is owned here.

use super::common::{
    current_pid, env_var, kill_tracked, spawn_tracked, wait_tracked, DefaultCrypto, DefaultFs,
    DefaultNetwork, DefaultRandom, DefaultTime,
};
use super::{
    Crypto, FileSystem, Network, Platform, Process, ProcessHandle, ProcessResult, Random, Time,
};

/// `Platform` implementation for unix targets.
pub struct UnixPlatform;

impl Platform for UnixPlatform {
    fn name(&self) -> &'static str {
        "unix"
    }

    fn fs(&self) -> &dyn FileSystem {
        &DefaultFs
    }

    fn process(&self) -> &dyn Process {
        &UnixProcess
    }

    fn network(&self) -> &dyn Network {
        &DefaultNetwork
    }

    fn time(&self) -> &dyn Time {
        &DefaultTime
    }

    fn crypto(&self) -> &dyn Crypto {
        &DefaultCrypto
    }

    fn random(&self) -> &dyn Random {
        &DefaultRandom
    }
}

/// Unix process control: children are plain (non-job) processes, terminated
/// with SIGKILL through `Child::kill`.
pub(crate) struct UnixProcess;

impl Process for UnixProcess {
    fn spawn(&self, cmd: &str, args: &[&str]) -> anyhow::Result<ProcessHandle> {
        spawn_tracked(cmd, args)
    }

    fn kill(&self, handle: ProcessHandle) -> anyhow::Result<()> {
        kill_tracked(handle)
    }

    fn wait(&self, handle: ProcessHandle) -> anyhow::Result<ProcessResult> {
        wait_tracked(handle)
    }

    fn env(&self, key: &str) -> Option<String> {
        env_var(key)
    }

    fn current_pid(&self) -> u32 {
        current_pid()
    }
}

/// How to run a shell one-liner on unix.
pub(crate) fn shell_command(script: &str) -> (String, Vec<String>) {
    ("sh".to_string(), vec!["-c".to_string(), script.to_string()])
}
