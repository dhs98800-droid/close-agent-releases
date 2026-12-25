//! Portable fallback backend for targets that are neither unix nor windows.
//!
//! KRN-017: the abstraction must stay total. This module gives every other
//! target a real `Platform` implementation built only on `std`, so the crate
//! still compiles (and behaves the same) where no dedicated backend exists.

use super::common::{
    current_pid, env_var, kill_tracked, spawn_tracked, wait_tracked, DefaultCrypto, DefaultFs,
    DefaultNetwork, DefaultRandom, DefaultTime,
};
use super::{
    Crypto, FileSystem, Network, Platform, Process, ProcessHandle, ProcessResult, Random, Time,
};

/// `Platform` implementation used when no dedicated backend applies.
pub struct PortablePlatform;

impl Platform for PortablePlatform {
    fn name(&self) -> &'static str {
        "portable"
    }

    fn fs(&self) -> &dyn FileSystem {
        &DefaultFs
    }

    fn process(&self) -> &dyn Process {
        &PortableProcess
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

/// Process control for targets without a native implementation: plain `std`.
pub(crate) struct PortableProcess;

impl Process for PortableProcess {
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

/// Best effort on an unknown target: use a POSIX shell if the system has one.
pub(crate) fn shell_command(script: &str) -> (String, Vec<String>) {
    ("sh".to_string(), vec!["-c".to_string(), script.to_string()])
}
