//! Windows backend.
//!
//! KRN-017: this file is the per-OS implementation behind `platform::mod`. The
//! `cfg` selection in the parent module picks it on `cfg(windows)`; anything
//! that is pure `std` is shared through `common`, and whatever actually
//! differs per OS is owned here.

use super::common::{
    current_pid, env_var, kill_tracked, spawn_tracked, wait_tracked, DefaultCrypto, DefaultFs,
    DefaultNetwork, DefaultRandom, DefaultTime,
};
use super::{
    Crypto, FileSystem, Network, Platform, Process, ProcessHandle, ProcessResult, Random, Time,
};

/// `Platform` implementation for windows targets.
pub struct WindowsPlatform;

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn fs(&self) -> &dyn FileSystem {
        &DefaultFs
    }

    fn process(&self) -> &dyn Process {
        &WindowsProcess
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

/// Windows process control: children are terminated with `TerminateProcess`
/// (which is what `Child::kill` maps to on this platform).
pub(crate) struct WindowsProcess;

impl Process for WindowsProcess {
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

/// How to run a shell one-liner on windows.
pub(crate) fn shell_command(script: &str) -> (String, Vec<String>) {
    (
        "cmd".to_string(),
        vec!["/C".to_string(), script.to_string()],
    )
}
