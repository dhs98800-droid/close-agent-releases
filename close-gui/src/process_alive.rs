//! Is the process that owns a row still running?
//!
//! v3.0.6 (I-05): the GUI and the CLI share one database. When the GUI opened
//! it, it marked EVERY unfinished background job as `lost` — including jobs a
//! sibling process was still running. The row said "lost", the other process
//! was still writing output, and `bg_mark_running` only moves rows out of
//! `queued`, so nothing healed it: a long compile simply vanished from the UI.
//!
//! The fix records the owning pid on every job row and only converges the rows
//! whose owner is gone. Liveness has to be asked of the OS, and the question
//! differs per platform, so each branch lives here — the rest of the crate calls
//! one function and stays platform-neutral. A non-target branch is never
//! compiled; there is no platform-specific dependency and no cfg on any type.

/// True when a process with this pid exists RIGHT NOW.
///
/// Conservative by design: when the platform cannot answer (a permission error,
/// a missing tool), this reports `true`, i.e. "assume it is alive". The
/// consequence of a wrong `true` is a stale row that the next pass re-examines;
/// the consequence of a wrong `false` is the bug this module exists to prevent —
/// declaring another process's running job dead.
pub fn is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    platform_lookup(pid)
}

#[cfg(target_os = "linux")]
fn platform_lookup(pid: u32) -> bool {
    // A live pid always has a /proc entry. Zombies keep theirs until reaped,
    // which errs on the side of "alive" — the safe direction.
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn platform_lookup(pid: u32) -> bool {
    // POSIX lets `kill -0 <pid>` ask "may I signal it?" without sending
    // anything. EPERM means the process exists but belongs to someone else, so
    // a non-zero exit is ambiguous: /bin/kill writes the distinction to stderr.
    // Treat only "no such process" as dead.
    match std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .output()
    {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
            !(err.contains("no such process") || err.contains("not found"))
        }
        Err(_) => true,
    }
}

#[cfg(windows)]
fn platform_lookup(pid: u32) -> bool {
    // `tasklist /FI "PID eq N"` prints the row only when the pid exists.
    match std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
    {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
        }
        Ok(_) => true,
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive() {
        assert!(is_alive(std::process::id()), "our own pid must read as alive");
    }

    #[test]
    fn pid_zero_is_never_alive() {
        assert!(!is_alive(0));
    }
}
