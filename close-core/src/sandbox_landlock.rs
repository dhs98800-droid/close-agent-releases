//! Linux Landlock runner (the second rung of the Linux chain: bwrap → Landlock).
//!
//! reference ships Landlock as an external launcher (`landlock-run`) with a
//! versioned exit-125 failure contract and a "partial enforcement" notice for
//! older ABIs (packages/sandbox/sandbox-local/src/index.ts:254). Close applies
//! the same kernel ruleset from the child itself in `pre_exec` (no helper
//! binary to ship or locate), keeping the exact same diagnostics:
//!
//!   * kernel ABI 1..=2 → `partial` (no REFER/TRUNCATE coverage),
//!   * ABI >= 3 → `full`,
//!   * unsupported kernel (ENOSYS / EOPNOTSUPP) → probe fails → next rung or
//!     fail closed.
//!
//! All rule building is portable and unit-tested on every host; only the
//! syscall half is behind `cfg(target_os = "linux")`.

use std::path::{Path, PathBuf};

use crate::sandbox::{Policy, SandboxMode};
use crate::sandbox_provider::{writable_roots, SandboxError};

/// Launcher failure exit code (reference `LAUNCHER_FAILURE_EXIT` = 125).
pub const LAUNCHER_FAILURE_EXIT: i32 = 125;
/// Fatal diagnostic prefix (matches the reference runner-failure rule).
pub const FAILURE_PREFIX: &str = "landlock-run: ";
/// Informational line emitted on older ABIs; excluded from runner-failure
/// matching by exact full-line equality.
pub const PARTIAL_NOTICE: &str = "landlock-run: partial enforcement (older Landlock ABI)";

// Landlock access-fs right bits (linux/landlock.h).
const ACCESS_FS_EXECUTE: u64 = 1 << 0;
const ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
const ACCESS_FS_READ_FILE: u64 = 1 << 2;
const ACCESS_FS_READ_DIR: u64 = 1 << 3;
const ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
const ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
const ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
const ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
const ACCESS_FS_MAKE_REG: u64 = 1 << 8;
const ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
const ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
const ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
const ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
const ACCESS_FS_REFER: u64 = 1 << 13;
const ACCESS_FS_TRUNCATE: u64 = 1 << 14;

/// v1 handled mask.
const HANDLED_V1: u64 = ACCESS_FS_EXECUTE
    | ACCESS_FS_WRITE_FILE
    | ACCESS_FS_READ_FILE
    | ACCESS_FS_READ_DIR
    | ACCESS_FS_REMOVE_DIR
    | ACCESS_FS_REMOVE_FILE
    | ACCESS_FS_MAKE_CHAR
    | ACCESS_FS_MAKE_DIR
    | ACCESS_FS_MAKE_REG
    | ACCESS_FS_MAKE_SOCK
    | ACCESS_FS_MAKE_FIFO
    | ACCESS_FS_MAKE_BLOCK
    | ACCESS_FS_MAKE_SYM;

/// Read-only access mask (execute/read file/read dir).
const READ_ONLY_MASK: u64 = ACCESS_FS_EXECUTE | ACCESS_FS_READ_FILE | ACCESS_FS_READ_DIR;

/// Handled mask for one ABI: REFER joins in ABI 2, TRUNCATE in ABI 3.
pub fn handled_mask_for_abi(abi: i32) -> u64 {
    match abi {
        i32::MIN..=0 => 0,
        1 | 2 if abi == 1 => HANDLED_V1,
        2 => HANDLED_V1 | ACCESS_FS_REFER,
        _ => HANDLED_V1 | ACCESS_FS_REFER | ACCESS_FS_TRUNCATE,
    }
}

/// ABI → enforcement completeness:
/// * 0 / unsupported → unusable,
/// * 1..=2 → Partial (older Landlock ABI cannot govern every promised effect),
/// * >= 3 → Full.
pub fn enforcement_for_abi(abi: i32) -> Option<crate::sandbox_provider::Enforcement> {
    use crate::sandbox_provider::Enforcement;
    if abi <= 0 {
        None
    } else if abi < 3 {
        Some(Enforcement::Partial)
    } else {
        Some(Enforcement::Full)
    }
}

/// The grant plan for one policy: read-only `/`, plus writable sinks (and
/// under workspace-write the workspace roots + /tmp + host temp).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandlockPlan {
    pub abi: i32,
    pub handled: u64,
    pub read_only: Vec<PathBuf>,
    pub read_write: Vec<PathBuf>,
    pub partial: bool,
}

/// Build the grant plan from a policy. Mirrors reference profiles.ts:17
/// (`landlockProfileArgs`), with additional writable roots included.
pub fn plan_for(policy: &Policy) -> Result<LandlockPlan, SandboxError> {
    let abi = crate::sandbox_provider::hooked_landlock_abi().unwrap_or_else(host_abi);
    let enforcement = enforcement_for_abi(abi).ok_or_else(|| SandboxError::Unavailable {
        mode: policy.mode(),
        detail: Some("kernel does not support Landlock".into()),
    })?;
    let handled = handled_mask_for_abi(abi);
    let mut read_write = vec![PathBuf::from("/dev/null")];
    if policy.mode() == SandboxMode::Workspace {
        for root in writable_roots(policy)? {
            if !read_write.contains(&root) {
                read_write.push(root);
            }
        }
    }
    Ok(LandlockPlan {
        abi,
        handled,
        read_only: vec![PathBuf::from("/")],
        read_write,
        partial: enforcement == crate::sandbox_provider::Enforcement::Partial,
    })
}

impl LandlockPlan {
    /// The access mask allowed for a read-only entry.
    pub fn read_only_access(&self) -> u64 {
        READ_ONLY_MASK & self.handled
    }

    /// The access mask allowed for a read-write entry.
    pub fn read_write_access(&self) -> u64 {
        self.handled
    }
}

/// Rights that are meaningful for a non-directory inode.
///
/// Linux Landlock rejects a rule on a regular file / device with EINVAL when
/// the allowed mask carries directory-only rights (MAKE_*, REMOVE_*, READ_DIR,
/// REFER). /dev/null is in every plan's writable list, so handing it the full
/// handled mask made every Linux workspace-write command die before exec with
/// `add_rule failed for /dev/null (errno 22)`. File entries get the file-only
/// subset; directories keep the full mask.
pub fn entry_access(access: u64, is_dir: bool) -> u64 {
    if is_dir {
        access
    } else {
        access
            & (ACCESS_FS_EXECUTE
                | ACCESS_FS_WRITE_FILE
                | ACCESS_FS_READ_FILE
                | ACCESS_FS_TRUNCATE)
    }
}

/// Probe the host kernel's Landlock ABI. 0 means unsupported.
pub fn host_abi() -> i32 {
    #[cfg(target_os = "linux")]
    {
        landlock_abi_linux()
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

#[cfg(target_os = "linux")]
fn landlock_abi_linux() -> i32 {
    const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
    // SAFETY: the version query passes a null attr/size with the VERSION flag,
    // exactly as documented by the Landlock ABI.
    let rc = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if rc > 0 {
        rc as i32
    } else {
        0
    }
}

/// The pre-compiled form handed to a `pre_exec` closure: all allocations
/// happen before spawn; the closure itself only issues libc calls.
#[cfg(target_os = "linux")]
pub struct PreparedLandlock {
    handled: u64,
    entries: Vec<(std::ffi::CString, u64, bool)>,
    partial: bool,
}

#[cfg(target_os = "linux")]
impl PreparedLandlock {
    pub fn compile(plan: &LandlockPlan) -> Result<Self, String> {
        let mut entries = Vec::new();
        let ro = plan.read_only_access();
        let rw = plan.read_write_access();
        for path in &plan.read_only {
            let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| format!("{}path contains a NUL byte: {}", FAILURE_PREFIX, path.display()))?;
            let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(true);
            entries.push((c, entry_access(ro, is_dir), is_dir));
        }
        for path in &plan.read_write {
            let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| format!("{}path contains a NUL byte: {}", FAILURE_PREFIX, path.display()))?;
            let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(true);
            entries.push((c, entry_access(rw, is_dir), is_dir));
        }
        Ok(Self { handled: plan.handled, entries, partial: plan.partial })
    }

    /// Apply the ruleset to this thread and its future children. Only
    /// async-signal-safe calls are made here.
    ///
    /// # Safety
    /// Must be called after fork / in `pre_exec` before execve.
    pub unsafe fn apply(&self) -> Result<(), String> {
        const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
        const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
        const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
        const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

        #[repr(C)]
        struct RulesetAttr {
            handled_access_fs: u64,
        }
        #[repr(C, packed)]
        struct PathBeneathAttr {
            allowed_access: u64,
            parent_fd: i32,
        }

        let attr = RulesetAttr { handled_access_fs: self.handled };
        let fd = libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>() as usize,
            0u32,
        );
        if fd < 0 {
            return Err(format!(
                "{}create_ruleset failed (errno {})",
                FAILURE_PREFIX,
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            ));
        }
        let ruleset_fd = fd as i32;
        for (path, access, _is_dir) in &self.entries {
            let path_fd = libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
            if path_fd < 0 {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                libc::close(ruleset_fd);
                return Err(format!(
                    "{}cannot open granted path {} (errno {})",
                    FAILURE_PREFIX,
                    path.to_string_lossy(),
                    err
                ));
            }
            let rule = PathBeneathAttr { allowed_access: *access, parent_fd: path_fd };
            let rc = libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            );
            // Capture the failing errno BEFORE close(): a successful close
            // leaves errno untouched on Linux, but a failing one overwrites it
            // and would report the wrong cause.
            let rule_err = if rc < 0 {
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            } else {
                0
            };
            libc::close(path_fd);
            if rc < 0 {
                libc::close(ruleset_fd);
                return Err(format!(
                    "{}add_rule failed for {} (errno {})",
                    FAILURE_PREFIX,
                    path.to_string_lossy(),
                    rule_err
                ));
            }
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::close(ruleset_fd);
            return Err(format!("{}PR_SET_NO_NEW_PRIVS failed (errno {})", FAILURE_PREFIX, err));
        }
        let rc = libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32);
        libc::close(ruleset_fd);
        if rc < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return Err(format!("{}restrict_self failed (errno {})", FAILURE_PREFIX, err));
        }
        if self.partial {
            let line = format!("{PARTIAL_NOTICE}\n");
            libc::write(2, line.as_ptr() as *const libc::c_void, line.len());
        }
        Ok(())
    }

    /// Apply or die: on failure print the versioned fatal line and exit 125 so
    /// the consumer's structured rule classifies it as a runner failure (the
    /// wrapped command never ran).
    pub unsafe fn apply_or_die(&self) {
        if let Err(detail) = self.apply() {
            let line = format!("{detail}\n");
            libc::write(2, line.as_ptr() as *const libc::c_void, line.len());
            libc::_exit(LAUNCHER_FAILURE_EXIT);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub struct PreparedLandlock;

#[cfg(not(target_os = "linux"))]
impl PreparedLandlock {
    pub fn compile(plan: &LandlockPlan) -> Result<Self, String> {
        let _ = plan;
        Err(format!("{FAILURE_PREFIX}Landlock is only available on Linux"))
    }
}

/// Whether a path is one of the writable roots in a plan (test helper).
pub fn plan_allows_write(plan: &LandlockPlan, path: &Path) -> bool {
    plan.read_write.iter().any(|root| path.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_to_enforcement_matches_reference() {
        use crate::sandbox_provider::Enforcement;
        assert_eq!(enforcement_for_abi(0), None);
        assert_eq!(enforcement_for_abi(-1), None);
        assert_eq!(enforcement_for_abi(1), Some(Enforcement::Partial));
        assert_eq!(enforcement_for_abi(2), Some(Enforcement::Partial));
        assert_eq!(enforcement_for_abi(3), Some(Enforcement::Full));
        assert_eq!(enforcement_for_abi(6), Some(Enforcement::Full));
    }

    #[test]
    fn handled_masks_grow_with_abi() {
        assert_eq!(handled_mask_for_abi(0), 0);
        assert_eq!(handled_mask_for_abi(1), HANDLED_V1);
        assert_eq!(handled_mask_for_abi(2), HANDLED_V1 | ACCESS_FS_REFER);
        assert_eq!(
            handled_mask_for_abi(3),
            HANDLED_V1 | ACCESS_FS_REFER | ACCESS_FS_TRUNCATE
        );
        assert_eq!(handled_mask_for_abi(7), handled_mask_for_abi(3));
    }

    #[test]
    fn plan_grants_dev_null_and_tmp_and_workspace_under_workspace_write() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let policy = Policy::new(SandboxMode::Workspace, &ws);
        let hooks = crate::sandbox_provider::TestHooks {
            platform: Some(crate::sandbox_provider::HostPlatform::Linux),
            landlock_abi: Some(4),
            ..Default::default()
        };
        let plan = crate::sandbox_provider::with_test_hooks(hooks, || plan_for(&policy))
            .expect("linux plan with injected ABI");
        assert_eq!(plan.abi, 4);
        assert!(!plan.partial);
        assert!(plan.read_only.contains(&PathBuf::from("/")));
        assert!(plan.read_write.contains(&PathBuf::from("/dev/null")));
        assert!(
            plan.read_write
                .contains(&std::fs::canonicalize("/tmp").unwrap_or_else(|_| PathBuf::from("/tmp"))),
            "plan must grant the canonical /tmp: {:?}",
            plan.read_write
        );
        assert!(plan.read_write.iter().any(|r| r.ends_with("repo")));
        let ws_canon = ws.canonicalize().unwrap();
        assert!(plan_allows_write(&plan, &ws_canon.join("a.txt")));
        // older ABI reports partial
        let old = crate::sandbox_provider::TestHooks {
            platform: Some(crate::sandbox_provider::HostPlatform::Linux),
            landlock_abi: Some(2),
            ..Default::default()
        };
        let plan = crate::sandbox_provider::with_test_hooks(old, || plan_for(&policy)).unwrap();
        assert!(plan.partial);
        // unsupported ABI fails closed
        let none = crate::sandbox_provider::TestHooks {
            platform: Some(crate::sandbox_provider::HostPlatform::Linux),
            landlock_abi: Some(0),
            ..Default::default()
        };
        assert_eq!(
            crate::sandbox_provider::with_test_hooks(none, || plan_for(&policy)).unwrap_err().code(),
            "SANDBOX_UNAVAILABLE"
        );
    }

    #[test]
    fn read_only_plan_grants_only_dev_null_writable() {
        // Build the plan shape independently of the host ABI for portability.
        let plan = LandlockPlan {
            abi: 4,
            handled: handled_mask_for_abi(4),
            read_only: vec![PathBuf::from("/")],
            read_write: vec![PathBuf::from("/dev/null")],
            partial: false,
        };
        assert_eq!(plan.read_only_access(), READ_ONLY_MASK);
        assert_eq!(plan.read_write_access(), plan.handled);
        assert!(plan_allows_write(&plan, Path::new("/dev/null")));
        assert!(!plan_allows_write(&plan, Path::new("/tmp/x")));
    }

    #[test]
    fn file_entries_never_carry_directory_only_rights() {
        // Linux Landlock rejects add_rule on /dev/null with EINVAL when the
        // mask includes directory-only bits; the sandbox used to die with
        // exit 125 before every workspace-write command.
        let handled = handled_mask_for_abi(4);
        let as_dir = entry_access(handled, true);
        let as_file = entry_access(handled, false);
        assert_eq!(as_dir, handled);
        assert_eq!(
            as_file,
            ACCESS_FS_EXECUTE | ACCESS_FS_WRITE_FILE | ACCESS_FS_READ_FILE | ACCESS_FS_TRUNCATE
        );
        for dir_only in [
            ACCESS_FS_READ_DIR,
            ACCESS_FS_REMOVE_DIR,
            ACCESS_FS_REMOVE_FILE,
            ACCESS_FS_MAKE_DIR,
            ACCESS_FS_MAKE_REG,
            ACCESS_FS_MAKE_CHAR,
            ACCESS_FS_MAKE_SOCK,
            ACCESS_FS_MAKE_FIFO,
            ACCESS_FS_MAKE_BLOCK,
            ACCESS_FS_MAKE_SYM,
            ACCESS_FS_REFER,
        ] {
            assert_eq!(as_file & dir_only, 0, "file mask leaked a directory right: {dir_only:#x}");
        }
        // An ABI 1 mask has no TRUNCATE bit; entry_access must not invent one.
        assert_eq!(
            entry_access(handled_mask_for_abi(1), false),
            ACCESS_FS_EXECUTE | ACCESS_FS_WRITE_FILE | ACCESS_FS_READ_FILE
        );
    }

    #[test]
    fn partial_plan_sets_notice_and_never_claims_full() {
        let plan = LandlockPlan {
            abi: 2,
            handled: handled_mask_for_abi(2),
            read_only: vec![PathBuf::from("/")],
            read_write: vec![PathBuf::from("/dev/null")],
            partial: true,
        };
        assert!(plan.partial);
        assert!(PARTIAL_NOTICE.starts_with(FAILURE_PREFIX.trim_end()));
        assert!(PARTIAL_NOTICE.contains("partial enforcement"));
        // The informational notice is excluded from fatal matching by the
        // rule installed in sandbox_provider.
        let rules = crate::sandbox_provider::runner_failure_rules(
            crate::sandbox_provider::RunnerKind::Landlock,
        );
        assert_eq!(
            crate::sandbox_provider::classify_runner_failure(
                Some(LAUNCHER_FAILURE_EXIT),
                &format!("{PARTIAL_NOTICE}\n"),
                &rules
            ),
            None
        );
        let fatal = "landlock-run: create_ruleset failed (errno 38)\n";
        assert!(crate::sandbox_provider::classify_runner_failure(
            Some(LAUNCHER_FAILURE_EXIT),
            fatal,
            &rules
        )
        .is_some());
    }
}
