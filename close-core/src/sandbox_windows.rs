//! Windows ACL / restricted-token sandbox runner (reference sandbox-windows-acl parity).
//!
//! The provider's Windows chain is a sole candidate: windows-acl, which
//! reports **partial** enforcement because NTFS hard links alias one file
//! object across paths, reads stay unconfined, and an AppContainer-ACL'd tree
//! is unreadable to the Low-integrity child.
//!
//! Architecture (same contract as reference's runner):
//!
//!   * a random-capability SID is derived deterministically from the canonical
//!     workspace path (S-1-4-x-y) and a distinct one for the per-run private
//!     temp directory (S-1-4-x-y-1);
//!   * the workspace and temp trees carry an ACE granting that SID write
//!     access (applied with SetNamedSecurityInfoW: icacls resolves every SID
//!     to an account name first and fails with Win32 1332 for our S-1-4-x-y
//!     capability SID, which belongs to no account by construction);
//!   * the runner creates a WRITE_RESTRICTED restricted token whose
//!     restricting-SID list is [logon SID, Everyone, workspace SID, temp SID]
//!     under workspace-write and [logon SID, Everyone] under read-only,
//!     lowers its integrity to Low, merges a default-DACL grant for the
//!     capability SID (so anonymous pipes created by grandchildren succeed),
//!     and spawns the wrapped command under that token;
//!   * every runner-side failure prints "windows-acl-run: <detail>" and exits
//!     127 — matched by the structured runner-failure rule (the command never
//!     ran, so it is an infrastructure failure, never a task failure).
//!
//! Tree neutrality: the SID derivation, boundary checks, runner resolution and
//! restricting-list spec are portable and unit-tested on every host; only the
//! Win32 calls and the runner binary's Windows spawn path sit behind
//! cfg(target_os = "windows"). No Windows-only crate is linked: the few Win32
//! entry points are declared directly.

use std::path::{Path, PathBuf};

/// The runner's documented failure exit (reference RUNNER_FAILURE_EXIT).
pub const RUNNER_FAILURE_EXIT: i32 = 127;
/// Fatal diagnostic prefix matched by the structured rule.
pub const RUNNER_SIGNATURE: &str = "windows-acl-run: ";

/// Derive the workspace write SID (S-1-4-x-y; sub-authorities 30-bit).
/// Mirrors reference workspaceWriteSid (workspace-sid.ts:35).
pub fn workspace_write_sid(workspace_root: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(workspace_root.as_bytes());
    let first = (u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        % ((1u32 << 30) - 1))
        + 1;
    let second = (u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]])
        % ((1u32 << 30) - 1))
        + 1;
    format!("S-1-4-{first}-{second}")
}

/// Derive one private temp directory's write SID (three sub-authorities; the
/// fixed trailing 1 domain-separates it from every workspace SID). Mirrors reference
/// tempWriteSid (workspace-sid.ts:49).
pub fn temp_write_sid(temp_dir: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"temp\0");
    hasher.update(temp_dir.as_bytes());
    let digest = hasher.finalize();
    let first = (u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        % ((1u32 << 30) - 1))
        + 1;
    let second = (u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]])
        % ((1u32 << 30) - 1))
        + 1;
    format!("S-1-4-{first}-{second}-1")
}

fn canonical_for_compare(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))
}

/// Whether root is the same directory as candidate or contains it.
pub fn contains_directory(root: &Path, candidate: &Path) -> Result<bool, String> {
    let root = canonical_for_compare(root)?;
    let candidate = canonical_for_compare(candidate)?;
    Ok(candidate.starts_with(&root))
}

/// Whether a temp parent is inside the workspace, where a private child
/// directory would inherit the standing workspace capability.
pub fn is_temp_root_inside_workspace(
    workspace_root: &Path,
    temp_root: &Path,
) -> Result<bool, String> {
    contains_directory(workspace_root, temp_root)
}

/// Fail-closed guard: a temp root inside the workspace would let the private
/// temp capability inherit the workspace grant, so it is rejected before any
/// ACL change.
pub fn assert_temp_root_outside_workspace(workspace_root: &Path, temp_root: &Path) -> Result<(), String> {
    if is_temp_root_inside_workspace(workspace_root, temp_root)? {
        return Err(format!(
            "windows-acl temp root must be outside the workspace: workspace={}; temp={}. A private temp directory there would inherit the workspace grant, so the command did not run. Set TEMP and TMP to a directory outside the workspace, or open a workspace that does not contain the temp directory.",
            workspace_root.display(),
            temp_root.display()
        ));
    }
    Ok(())
}

/// Reject overlap between an actual private temp directory and any writable
/// directory: either inheritance direction would merge the two capabilities.
pub fn assert_private_temp_disjoint(writable_dirs: &[PathBuf], temp_dir: &Path) -> Result<(), String> {
    for dir in writable_dirs {
        if contains_directory(dir, temp_dir)? || contains_directory(temp_dir, dir)? {
            return Err(format!(
                "private temp directory must be disjoint from writable directories: writable={}; temp={}",
                dir.display(),
                temp_dir.display()
            ));
        }
    }
    Ok(())
}

/// The restricting-SID list a restricted token carries for one mode, in the
/// exact order reference builds it (token.ts:224). Capability SIDs join ONLY
/// workspace-write: under read-only a standing workspace ACE stays inert.
pub fn restricting_components(mode: &str, has_temp: bool) -> Result<Vec<&'static str>, String> {
    match mode {
        "read-only" => Ok(vec!["logon", "everyone"]),
        "workspace-write" => {
            if !has_temp {
                return Err(
                    "workspace-write restricting list requires at least one write SID".into(),
                );
            }
            Ok(vec!["logon", "everyone", "workspace", "temp"])
        }
        other => Err(format!("unknown windows-acl mode: {other}")),
    }
}

/// Parse the runner argv contract (reference runner.ts:76) into structured fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerArgs {
    pub workspace: PathBuf,
    pub temp: PathBuf,
    pub mode: String,
    pub write_sid: Option<String>,
    pub temp_write_sid: Option<String>,
    pub command: String,
    pub args: Vec<String>,
}

pub fn parse_runner_args(raw: &[String]) -> Result<RunnerArgs, String> {
    let mut workspace: Option<PathBuf> = None;
    let mut temp: Option<PathBuf> = None;
    let mut mode: Option<String> = None;
    let mut write_sid: Option<String> = None;
    let mut temp_write_sid: Option<String> = None;
    let mut i = 0usize;
    while i < raw.len() {
        let token = raw[i].as_str();
        if token == "--" {
            i += 1;
            break;
        }
        i += 1;
        let value = raw
            .get(i)
            .ok_or_else(|| format!("missing value after {token}"))?;
        match token {
            "--workspace" => workspace = Some(PathBuf::from(value)),
            "--temp" => temp = Some(PathBuf::from(value)),
            "--mode" => mode = Some(value.clone()),
            "--write-sid" => write_sid = Some(value.clone()),
            "--temp-write-sid" => temp_write_sid = Some(value.clone()),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let workspace = workspace.ok_or_else(|| "missing --workspace".to_string())?;
    let temp = temp.ok_or_else(|| "missing --temp".to_string())?;
    let mode = mode.ok_or_else(|| "missing --mode".to_string())?;
    if mode != "read-only" && mode != "workspace-write" {
        return Err(format!("unknown mode: {mode}"));
    }
    let rest = raw.get(i..).unwrap_or(&[]);
    let command = rest
        .first()
        .cloned()
        .ok_or_else(|| "missing command after --".to_string())?;
    let args = rest[1..].to_vec();
    let seam_managed = write_sid.is_some() || temp_write_sid.is_some();
    if mode == "read-only" && seam_managed {
        return Err("read-only does not accept --write-sid or --temp-write-sid".into());
    }
    if mode == "workspace-write" && write_sid.is_some() != temp_write_sid.is_some() {
        return Err("workspace-write requires --write-sid and --temp-write-sid together".into());
    }
    Ok(RunnerArgs {
        workspace,
        temp,
        mode,
        write_sid,
        temp_write_sid,
        command,
        args,
    })
}

/// Validate the seam-managed SID flags against the owning paths.
pub fn validate_seam_sids(parsed: &RunnerArgs) -> Result<(), String> {
    if parsed.mode != "workspace-write" {
        return Ok(());
    }
    if let Some(sid) = &parsed.write_sid {
        let expect = workspace_write_sid(&parsed.workspace.to_string_lossy());
        if sid != &expect {
            return Err("--write-sid does not match --workspace".into());
        }
    }
    if let Some(sid) = &parsed.temp_write_sid {
        let expect = temp_write_sid(&parsed.temp.to_string_lossy());
        if sid != &expect {
            return Err("--temp-write-sid does not match --temp".into());
        }
    }
    Ok(())
}

/// Resolve the Windows ACL runner invocation. Runtime probes, in order:
///   1. CLOSE_SANDBOX_WINDOWS_RUNNER (explicit override; argv separated by
///      the unit separator U+001F),
///   2. close-sandbox-runner next to the current executable,
///   3. close-sandbox-runner next to the resolved close CLI,
///   4. close-sandbox-runner on PATH.
pub fn resolve_runner_invocation() -> Option<Vec<String>> {
    if let Ok(override_value) = std::env::var("CLOSE_SANDBOX_WINDOWS_RUNNER") {
        if !override_value.trim().is_empty() {
            return Some(
                override_value
                    .split('\u{1f}')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect(),
            );
        }
    }
    let suffix = std::env::consts::EXE_SUFFIX;
    let file = format!("close-sandbox-runner{suffix}");
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    let cli = crate::runtime_locator::close_cli();
    if let Some(path) = cli.path.as_ref() {
        if let Some(parent) = path.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    for dir in dirs {
        let candidate = dir.join(&file);
        if candidate.is_file() {
            return Some(vec![candidate.to_string_lossy().to_string()]);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&file);
            if candidate.is_file() {
                return Some(vec![candidate.to_string_lossy().to_string()]);
            }
        }
    }
    None
}

/// Quote one Windows command-line argument per the MSVC runtime rules.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            if backslashes > 0 {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
            }
            out.push(ch);
        }
    }
    if backslashes > 0 {
        out.push_str(&"\\".repeat(backslashes * 2));
    }
    out.push('"');
    out
}

/// Build one command line from argv (program + args).
pub fn build_command_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The runner entry point invoked by the hidden binary (and tests).
pub fn runner_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        println!("close-sandbox-runner (windows-acl)");
        return 0;
    }
    #[cfg(target_os = "windows")]
    {
        windows_impl::run(&args)
    }
    #[cfg(not(target_os = "windows"))]
    {
        eprintln!(
            "{RUNNER_SIGNATURE}the Windows ACL runner is only available on Windows hosts"
        );
        RUNNER_FAILURE_EXIT
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    //! Win32 restricted-token + ACL runner (no platform-specific crate: the
    //! handful of Win32 entry points are declared directly).

    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    type Bool = i32;
    type Dword = u32;
    type Handle = *mut c_void;
    type Lpcwstr = *const u16;
    type Psid = *mut c_void;

    const TOKEN_QUERY: Dword = 0x0008;
    const TOKEN_DUPLICATE: Dword = 0x0002;
    const TOKEN_ADJUST_DEFAULT: Dword = 0x0080;
    const TOKEN_ASSIGN_PRIMARY: Dword = 0x0001;
    const TOKEN_GROUPS: Dword = 2;
    const TOKEN_DEFAULT_DACL: Dword = 6;
    const TOKEN_INTEGRITY_LEVEL: Dword = 25;
    const SE_GROUP_LOGON_ID: Dword = 0xC000_0000;
    const SE_GROUP_INTEGRITY: Dword = 0x0000_0020;
    const DISABLE_MAX_PRIVILEGE: Dword = 0x1;
    const WRITE_RESTRICTED: Dword = 0x8;
    const GRANT_ACCESS: Dword = 1;
    const FILE_ALL_ACCESS: Dword = 0x001F_01FF;
    const STARTF_USESTDHANDLES: Dword = 0x0000_0100;
    const STD_INPUT_HANDLE: Dword = -10i32 as Dword;
    const STD_OUTPUT_HANDLE: Dword = -11i32 as Dword;
    const STD_ERROR_HANDLE: Dword = -12i32 as Dword;
    const INFINITE: Dword = 0xFFFF_FFFF;
    const SE_FILE_OBJECT: Dword = 1;
    const DACL_SECURITY_INFORMATION: Dword = 0x0000_0004;
    const ACL_SIZE_INFORMATION_CLASS: Dword = 2;
    const ACL_REVISION: Dword = 2;
    const SUB_CONTAINERS_AND_OBJECTS_INHERIT: Dword = 0x3;

    #[repr(C)]
    struct SidAndAttributes {
        sid: Psid,
        attributes: Dword,
    }
    #[repr(C)]
    struct TokenDefaultDacl {
        default_dacl: *mut c_void,
    }
    #[repr(C)]
    struct TokenMandatoryLabel {
        label: SidAndAttributes,
    }
    #[repr(C)]
    struct AclSizeInformation {
        ace_count: Dword,
        acl_bytes_in_use: Dword,
        acl_bytes_free: Dword,
    }
    #[repr(C)]
    struct AceHeader {
        ace_type: u8,
        ace_flags: u8,
        ace_size: u16,
    }
    #[repr(C)]
    struct TrustW {
        p_multiple_trustee: *mut c_void,
        multiple_trustee_operation: Dword,
        trustee_form: Dword,
        trustee_type: Dword,
        ptstr_name: *mut u16,
    }
    #[repr(C)]
    struct ExplicitAccessW {
        access_permissions: Dword,
        access_mode: Dword,
        inheritance: Dword,
        trustee: TrustW,
    }
    #[repr(C)]
    struct StartupInfoW {
        cb: Dword,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: Dword,
        dw_y: Dword,
        dw_x_size: Dword,
        dw_y_size: Dword,
        dw_x_count_chars: Dword,
        dw_y_count_chars: Dword,
        dw_fill_attribute: Dword,
        dw_flags: Dword,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }
    #[repr(C)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: Dword,
        dw_thread_id: Dword,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: Handle, desired_access: Dword, token: *mut Handle) -> Bool;
        fn GetTokenInformation(
            token: Handle,
            class: Dword,
            info: *mut c_void,
            length: Dword,
            return_length: *mut Dword,
        ) -> Bool;
        fn SetTokenInformation(
            token: Handle,
            class: Dword,
            info: *mut c_void,
            length: Dword,
        ) -> Bool;
        fn CreateRestrictedToken(
            existing: Handle,
            flags: Dword,
            disable_sid_count: Dword,
            sids_to_disable: *const SidAndAttributes,
            delete_privilege_count: Dword,
            privileges_to_delete: *const c_void,
            restricted_sid_count: Dword,
            sids_to_restrict: *const SidAndAttributes,
            new_token: *mut Handle,
        ) -> Bool;
        fn ConvertStringSidToSidW(string_sid: Lpcwstr, sid: *mut Psid) -> Bool;
        fn GetLengthSid(sid: Psid) -> Dword;
        fn CopySid(length: Dword, destination: Psid, source: Psid) -> Bool;
        fn SetEntriesInAclW(
            count: u32,
            entries: *const ExplicitAccessW,
            old_acl: *mut c_void,
            new_acl: *mut *mut c_void,
        ) -> Dword;
        fn GetNamedSecurityInfoW(
            object_name: Lpcwstr,
            object_type: Dword,
            security_info: Dword,
            sid_owner: *mut Psid,
            sid_group: *mut Psid,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            security_descriptor: *mut *mut c_void,
        ) -> Dword;
        fn SetNamedSecurityInfoW(
            object_name: *mut u16,
            object_type: Dword,
            security_info: Dword,
            sid_owner: Psid,
            sid_group: Psid,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> Dword;
        fn GetAclInformation(
            acl: *mut c_void,
            info: *mut c_void,
            info_length: Dword,
            info_class: Dword,
        ) -> Bool;
        fn GetAce(acl: *mut c_void, index: Dword, ace: *mut *mut c_void) -> Bool;
        fn InitializeAcl(acl: *mut c_void, length: Dword, revision: Dword) -> Bool;
        fn AddAce(
            acl: *mut c_void,
            revision: Dword,
            index: Dword,
            ace_list: *mut c_void,
            ace_list_length: Dword,
        ) -> Bool;
        fn CreateProcessAsUserW(
            token: Handle,
            application_name: Lpcwstr,
            command_line: *mut u16,
            process_attributes: *const c_void,
            thread_attributes: *const c_void,
            inherit_handles: Bool,
            creation_flags: Dword,
            environment: *mut c_void,
            current_directory: Lpcwstr,
            startup_info: *mut StartupInfoW,
            process_information: *mut ProcessInformation,
        ) -> Bool;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> Bool;
        fn GetLastError() -> Dword;
        fn GetStdHandle(which: Dword) -> Handle;
        fn WaitForSingleObject(handle: Handle, millis: Dword) -> Dword;
        fn GetExitCodeProcess(handle: Handle, code: *mut Dword) -> Bool;
        fn LocalFree(ptr: *mut c_void) -> *mut c_void;
        fn SetEnvironmentVariableW(name: Lpcwstr, value: Lpcwstr) -> Bool;
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn fail(detail: &str) -> String {
        format!("{RUNNER_SIGNATURE}{detail}")
    }

    fn require_directory(label: &str, path: &Path) -> Result<(), String> {
        if !path.is_dir() {
            return Err(fail(&format!(
                "{label} is not an existing directory: {}",
                path.display()
            )));
        }
        Ok(())
    }

    struct OwnedSid(Vec<u8>);
    impl OwnedSid {
        fn from_string(sid: &str) -> Result<Self, String> {
            let w = wide(sid);
            let mut ptr: Psid = std::ptr::null_mut();
            // SAFETY: ConvertStringSidToSidW allocates via LocalAlloc; we copy
            // into an owned buffer and free the allocation immediately.
            unsafe {
                if ConvertStringSidToSidW(w.as_ptr(), &mut ptr) == 0 || ptr.is_null() {
                    return Err(fail(&format!(
                        "ConvertStringSidToSidW({sid}) failed (Win32 {})",
                        GetLastError()
                    )));
                }
                let len = GetLengthSid(ptr) as usize;
                let mut buf = vec![0u8; len];
                let ok = CopySid(len as Dword, buf.as_mut_ptr() as Psid, ptr);
                LocalFree(ptr);
                if ok == 0 {
                    return Err(fail(&format!("CopySid({sid}) failed (Win32 {})", GetLastError())));
                }
                Ok(Self(buf))
            }
        }

        fn as_sid(&mut self) -> Psid {
            self.0.as_mut_ptr() as Psid
        }
    }

    fn token_info(token: Handle, class: Dword) -> Result<Vec<u8>, String> {
        let mut needed: Dword = 0;
        // SAFETY: first call queries the required buffer size.
        unsafe {
            GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(fail(&format!(
                "GetTokenInformation(class {class}) size query failed (Win32 {})",
                unsafe { GetLastError() }
            )));
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: buffer is needed bytes long.
        let ok = unsafe {
            GetTokenInformation(
                token,
                class,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(fail(&format!(
                "GetTokenInformation(class {class}) failed (Win32 {})",
                unsafe { GetLastError() }
            )));
        }
        Ok(buf)
    }

    fn find_logon_sid(token: Handle) -> Result<OwnedSid, String> {
        let buf = token_info(token, TOKEN_GROUPS)?;
        let ptr_size = std::mem::size_of::<usize>();
        if buf.len() < ptr_size {
            return Err(fail("implausible TokenGroups size"));
        }
        let count = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let stride = std::mem::size_of::<SidAndAttributes>();
        for i in 0..count {
            let offset = ptr_size + i * stride;
            if offset + stride > buf.len() {
                break;
            }
            let sid_ptr = usize::from_le_bytes(
                buf[offset..offset + ptr_size]
                    .try_into()
                    .map_err(|_| fail("TokenGroups SID pointer truncated"))?,
            ) as Psid;
            let attrs = u32::from_le_bytes([
                buf[offset + ptr_size],
                buf[offset + ptr_size + 1],
                buf[offset + ptr_size + 2],
                buf[offset + ptr_size + 3],
            ]);
            if sid_ptr.is_null() || (attrs & SE_GROUP_LOGON_ID) != SE_GROUP_LOGON_ID {
                continue;
            }
            // SAFETY: sid_ptr points into the TokenGroups buffer we own.
            unsafe {
                let len = GetLengthSid(sid_ptr) as usize;
                if len == 0 {
                    return Err(fail(&format!(
                        "GetLengthSid(logon) failed (Win32 {})",
                        GetLastError()
                    )));
                }
                let mut out = vec![0u8; len];
                if CopySid(len as Dword, out.as_mut_ptr() as Psid, sid_ptr) == 0 {
                    return Err(fail(&format!("CopySid(logon) failed (Win32 {})", GetLastError())));
                }
                return Ok(OwnedSid(out));
            }
        }
        Err(fail(&format!(
            "no logon SID found among {count} token groups"
        )))
    }

    /// Every path under `root` (itself included), depth first. A symlink is
    /// visited but never followed, so the walk cannot escape the tree.
    fn tree_paths(root: &Path) -> Result<Vec<PathBuf>, String> {
        let mut out = vec![root.to_path_buf()];
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) => {
                    return Err(fail(&format!(
                        "cannot list {} while granting the capability SID: {e}",
                        dir.display()
                    )))
                }
            };
            for entry in entries {
                let entry = entry.map_err(|e| fail(&format!("cannot read entry: {e}")))?;
                let p = entry.path();
                out.push(p.clone());
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    stack.push(p);
                }
            }
        }
        Ok(out)
    }

    /// The ACL APIs take a plain path: `std::fs::canonicalize` hands back the
    /// verbatim form (`\\?\C:\...`), which is only understood by the file APIs.
    fn plain_path(path: &Path) -> String {
        let p = path.to_string_lossy().to_string();
        p.strip_prefix(r"\\?\").unwrap_or(&p).to_string()
    }

    /// Read the DACL of one path into (old_dacl, security_descriptor). The
    /// caller frees the descriptor with LocalFree.
    fn read_dacl(path: &Path) -> Result<(*mut c_void, *mut c_void), String> {
        let name = wide(&plain_path(path));
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: all out-parameters are valid; the descriptor is owned by us.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if rc != 0 {
            return Err(fail(&format!(
                "GetNamedSecurityInfoW({}) failed (Win32 {rc})",
                path.display()
            )));
        }
        Ok((dacl, sd))
    }

    fn write_dacl(path: &Path, dacl: *mut c_void) -> Result<(), String> {
        let mut name = wide(&plain_path(path));
        // SAFETY: name is a NUL-terminated wide string we own; dacl stays alive
        // for the call.
        let rc = unsafe {
            SetNamedSecurityInfoW(
                name.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            return Err(fail(&format!(
                "SetNamedSecurityInfoW({}) failed (Win32 {rc})",
                path.display()
            )));
        }
        Ok(())
    }

    fn sid_equal(a: Psid, b: Psid) -> bool {
        // SAFETY: both are valid SIDs (length read from their own header).
        unsafe {
            let la = GetLengthSid(a) as usize;
            let lb = GetLengthSid(b) as usize;
            if la == 0 || la != lb {
                return false;
            }
            let pa = std::slice::from_raw_parts(a as *const u8, la);
            let pb = std::slice::from_raw_parts(b as *const u8, lb);
            pa == pb
        }
    }

    /// One path: merge an allow ACE for the capability SID into its DACL.
    ///
    /// icacls cannot do this: it resolves every SID to an account name first
    /// and fails with Win32 1332 ("No mapping between account names and
    /// security IDs") for the derived S-1-4-x-y capability SID, which by
    /// construction belongs to no account. Setting the DACL directly keeps the
    /// SID opaque, which is the whole point of a capability SID.
    fn grant_one(path: &Path, sid: &mut OwnedSid, inherit: bool) -> Result<(), String> {
        let (old_dacl, sd) = read_dacl(path)?;
        let entry = ExplicitAccessW {
            access_permissions: FILE_ALL_ACCESS,
            access_mode: GRANT_ACCESS,
            inheritance: if inherit { SUB_CONTAINERS_AND_OBJECTS_INHERIT } else { 0 },
            trustee: TrustW {
                p_multiple_trustee: std::ptr::null_mut(),
                multiple_trustee_operation: 0,
                trustee_form: 0, // TRUSTEE_IS_SID
                trustee_type: 0, // TRUSTEE_IS_UNKNOWN
                ptstr_name: sid.as_sid() as *mut u16,
            },
        };
        let mut new_dacl: *mut c_void = std::ptr::null_mut();
        // SAFETY: entry is valid, old_dacl comes from the descriptor above and
        // SetEntriesInAclW allocates new_dacl for us.
        let rc = unsafe { SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl) };
        if rc != 0 || new_dacl.is_null() {
            unsafe {
                LocalFree(sd);
            }
            return Err(fail(&format!(
                "SetEntriesInAclW({}) failed (Win32 {rc})",
                path.display()
            )));
        }
        let result = write_dacl(path, new_dacl);
        // SAFETY: both allocations belong to us.
        unsafe {
            LocalFree(new_dacl);
            LocalFree(sd);
        }
        result
    }

    /// One path: drop every ACE whose trustee is the capability SID, keeping
    /// the rest of the DACL byte for byte.
    fn revoke_one(path: &Path, sid: &mut OwnedSid) -> Result<(), String> {
        let (old_dacl, sd) = read_dacl(path)?;
        if old_dacl.is_null() {
            // SAFETY: the descriptor is ours.
            unsafe {
                LocalFree(sd);
            }
            return Ok(());
        }
        let mut info = AclSizeInformation { ace_count: 0, acl_bytes_in_use: 0, acl_bytes_free: 0 };
        // SAFETY: info is a valid ACL_SIZE_INFORMATION buffer.
        let ok = unsafe {
            GetAclInformation(
                old_dacl,
                &mut info as *mut AclSizeInformation as *mut c_void,
                std::mem::size_of::<AclSizeInformation>() as Dword,
                ACL_SIZE_INFORMATION_CLASS,
            )
        };
        if ok == 0 {
            unsafe {
                LocalFree(sd);
            }
            return Err(fail(&format!(
                "GetAclInformation({}) failed (Win32 {})",
                path.display(),
                unsafe { GetLastError() }
            )));
        }
        let mut acl = vec![0u8; info.acl_bytes_in_use as usize + 8];
        // SAFETY: `acl` is a writable buffer large enough for the same ACEs.
        let ok = unsafe {
            InitializeAcl(acl.as_mut_ptr() as *mut c_void, acl.len() as Dword, ACL_REVISION)
        };
        if ok == 0 {
            unsafe {
                LocalFree(sd);
            }
            return Err(fail(&format!(
                "InitializeAcl({}) failed (Win32 {})",
                path.display(),
                unsafe { GetLastError() }
            )));
        }
        for i in 0..info.ace_count {
            let mut ace: *mut c_void = std::ptr::null_mut();
            // SAFETY: index is inside the ACL and `ace` points into it.
            if unsafe { GetAce(old_dacl, i, &mut ace) } == 0 || ace.is_null() {
                continue;
            }
            let header: AceHeader = unsafe { std::ptr::read_unaligned(ace as *const AceHeader) };
            let size = header.ace_size as usize;
            let mine = match header.ace_type {
                // ACCESS_ALLOWED_ACE / ACCESS_DENIED_ACE / SYSTEM_AUDIT_ACE:
                // the trustee SID starts right after the 4-byte mask.
                0 | 1 | 2 if size >= 8 => {
                    let ace_sid = unsafe { (ace as *const u8).add(8) };
                    sid_equal(ace_sid as Psid, sid.as_sid())
                }
                _ => false,
            };
            if mine {
                continue;
            }
            // SAFETY: ace points at a valid ACE of `size` bytes; MAXDWORD
            // appends it to the ACL being built.
            let ok = unsafe {
                AddAce(
                    acl.as_mut_ptr() as *mut c_void,
                    ACL_REVISION,
                    u32::MAX,
                    ace,
                    header.ace_size as Dword,
                )
            };
            if ok == 0 {
                unsafe {
                    LocalFree(sd);
                }
                return Err(fail(&format!(
                    "AddAce({}) failed (Win32 {})",
                    path.display(),
                    unsafe { GetLastError() }
                )));
            }
        }
        let result = write_dacl(path, acl.as_mut_ptr() as *mut c_void);
        // SAFETY: the descriptor is ours.
        unsafe {
            LocalFree(sd);
        }
        result
    }

    fn grant_tree(path: &Path, sid: &str) -> Result<(), String> {
        let mut sid = OwnedSid::from_string(sid)?;
        for p in tree_paths(path)? {
            grant_one(&p, &mut sid, p.is_dir())?;
        }
        Ok(())
    }

    fn revoke_tree(path: &Path, sid: &str) -> Result<(), String> {
        let mut sid = OwnedSid::from_string(sid)?;
        for p in tree_paths(path)? {
            revoke_one(&p, &mut sid)?;
        }
        Ok(())
    }

    fn private_temp_dir(root: &Path) -> Result<PathBuf, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = root.join(format!("close-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| fail(&format!("cannot create private temp dir {}: {e}", dir.display())))?;
        Ok(dir)
    }

    fn set_low_integrity(token: Handle) -> Result<(), String> {
        let mut low = OwnedSid::from_string("S-1-16-4096")?;
        let sid = low.as_sid();
        let mut label = TokenMandatoryLabel {
            label: SidAndAttributes {
                sid,
                attributes: SE_GROUP_INTEGRITY,
            },
        };
        // SAFETY: SetTokenInformation copies the buffer before returning.
        let ok = unsafe {
            SetTokenInformation(
                token,
                TOKEN_INTEGRITY_LEVEL,
                &mut label as *mut TokenMandatoryLabel as *mut c_void,
                std::mem::size_of::<TokenMandatoryLabel>() as Dword,
            )
        };
        if ok == 0 {
            return Err(fail(&format!(
                "SetTokenInformation(TokenIntegrityLevel) failed (Win32 {})",
                unsafe { GetLastError() }
            )));
        }
        Ok(())
    }

    fn set_default_dacl_grant(token: Handle, mut sid: OwnedSid) -> Result<(), String> {
        let buf = token_info(token, TOKEN_DEFAULT_DACL)?;
        if buf.len() < std::mem::size_of::<TokenDefaultDacl>() {
            return Err(fail("TokenDefaultDacl buffer too small"));
        }
        let info: TokenDefaultDacl = unsafe {
            std::ptr::read_unaligned(buf.as_ptr() as *const TokenDefaultDacl)
        };
        if info.default_dacl.is_null() {
            return Err(fail("the token carries no default DACL to extend"));
        }
        let entry = ExplicitAccessW {
            access_permissions: FILE_ALL_ACCESS,
            access_mode: GRANT_ACCESS,
            inheritance: 0,
            trustee: TrustW {
                p_multiple_trustee: std::ptr::null_mut(),
                multiple_trustee_operation: 0,
                trustee_form: 0, // TRUSTEE_IS_SID
                trustee_type: 0, // TRUSTEE_IS_UNKNOWN
                ptstr_name: sid.as_sid() as *mut u16,
            },
        };
        let mut new_dacl: *mut c_void = std::ptr::null_mut();
        // SAFETY: entry/old ACL valid; SetEntriesInAclW allocates new_dacl.
        let rc = unsafe { SetEntriesInAclW(1, &entry, info.default_dacl, &mut new_dacl) };
        if rc != 0 || new_dacl.is_null() {
            return Err(fail(&format!("SetEntriesInAclW failed (Win32 {rc})")));
        }
        let mut merged = TokenDefaultDacl { default_dacl: new_dacl };
        // SAFETY: SetTokenInformation copies; LocalFree frees our allocation.
        let ok = unsafe {
            SetTokenInformation(
                token,
                TOKEN_DEFAULT_DACL,
                &mut merged as *mut TokenDefaultDacl as *mut c_void,
                std::mem::size_of::<TokenDefaultDacl>() as Dword,
            )
        };
        let code = unsafe { GetLastError() };
        unsafe {
            LocalFree(new_dacl);
        }
        if ok == 0 {
            return Err(fail(&format!(
                "SetTokenInformation(TokenDefaultDacl) failed (Win32 {code})"
            )));
        }
        Ok(())
    }

    fn spawn_under_token(
        token: Handle,
        command: &str,
        args: &[String],
        workdir: &Path,
    ) -> Result<i32, String> {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(command.to_string());
        argv.extend(args.iter().cloned());
        let mut cmdline = wide(&build_command_line(&argv));
        // A verbatim path (\\?\C:\...) is not a directory cmd.exe will accept as
        // its working directory: it silently falls back to %SystemRoot%.
        let cwd = wide(&plain_path(workdir));
        // SAFETY: Win32 startup structs initialized per docs; handles are the
        // runner's own inherited std handles.
        unsafe {
            let mut si: StartupInfoW = std::mem::zeroed();
            si.cb = std::mem::size_of::<StartupInfoW>() as Dword;
            si.dw_flags = STARTF_USESTDHANDLES;
            si.h_std_input = GetStdHandle(STD_INPUT_HANDLE);
            si.h_std_output = GetStdHandle(STD_OUTPUT_HANDLE);
            si.h_std_error = GetStdHandle(STD_ERROR_HANDLE);
            let mut pi: ProcessInformation = std::mem::zeroed();
            let ok = CreateProcessAsUserW(
                token,
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                0,
                std::ptr::null_mut(),
                cwd.as_ptr(),
                &mut si,
                &mut pi,
            );
            if ok == 0 {
                return Err(fail(&format!(
                    "CreateProcessAsUserW failed (Win32 {}) for '{command}'",
                    GetLastError()
                )));
            }
            WaitForSingleObject(pi.h_process, INFINITE);
            let mut code: Dword = 1;
            if GetExitCodeProcess(pi.h_process, &mut code) == 0 {
                CloseHandle(pi.h_process);
                CloseHandle(pi.h_thread);
                return Err(fail(&format!(
                    "GetExitCodeProcess failed (Win32 {})",
                    GetLastError()
                )));
            }
            CloseHandle(pi.h_process);
            CloseHandle(pi.h_thread);
            Ok(code as i32)
        }
    }

    pub fn run(raw: &[String]) -> i32 {
        match run_inner(raw) {
            Ok(code) => code,
            Err(detail) => {
                eprintln!("{detail}");
                RUNNER_FAILURE_EXIT
            }
        }
    }

    fn run_inner(raw: &[String]) -> Result<i32, String> {
        let parsed = parse_runner_args(raw)?;
        require_directory("--workspace", &parsed.workspace)?;
        require_directory("--temp", &parsed.temp)?;
        if parsed.mode == "workspace-write" {
            assert_temp_root_outside_workspace(&parsed.workspace, &parsed.temp)?;
        }
        validate_seam_sids(&parsed)?;

        // SAFETY: token APIs are called with owned/valid buffers and checked.
        unsafe {
            let mut token: Handle = std::ptr::null_mut();
            let opened = OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY,
                &mut token,
            );
            if opened == 0 {
                return Err(fail(&format!(
                    "OpenProcessToken failed (Win32 {})",
                    GetLastError()
                )));
            }
            let result = run_with_token(&parsed, token);
            CloseHandle(token);
            result
        }
    }

    unsafe fn run_with_token(parsed: &RunnerArgs, token: Handle) -> Result<i32, String> {
        let mut logon = find_logon_sid(token)?;
        let mut world = OwnedSid::from_string("S-1-1-0")?;
        let seam_managed = parsed.write_sid.is_some();

        let mut owned_temp: Option<PathBuf> = None;
        let temp_dir: PathBuf;
        let mut write_sid: Option<String> = None;
        let mut workspace_sid_owned: Option<OwnedSid> = None;
        let mut temp_sid_owned: Option<OwnedSid> = None;
        let mut granted_workspace = false;
        let mut granted_temp = false;

        if parsed.mode == "workspace-write" {
            let ws_text = std::fs::canonicalize(&parsed.workspace)
                .unwrap_or_else(|_| parsed.workspace.clone())
                .to_string_lossy()
                .to_string();
            let ws_sid = workspace_write_sid(&ws_text);
            if seam_managed {
                temp_dir = parsed.temp.clone();
            } else {
                let dir = private_temp_dir(&parsed.temp)?;
                owned_temp = Some(dir.clone());
                temp_dir = dir;
            }
            let temp_text = std::fs::canonicalize(&temp_dir)
                .unwrap_or_else(|_| temp_dir.clone())
                .to_string_lossy()
                .to_string();
            let t_sid = temp_write_sid(&temp_text);
            if let Some(given) = &parsed.write_sid {
                if given != &ws_sid {
                    return Err(fail("--write-sid does not match --workspace"));
                }
            }
            if let Some(given) = &parsed.temp_write_sid {
                if given != &t_sid {
                    return Err(fail("--temp-write-sid does not match --temp"));
                }
            }
            write_sid = Some(ws_sid.clone());
            if let Err(e) = grant_tree(&parsed.workspace, &ws_sid) {
                if owned_temp.is_some() {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                }
                return Err(e);
            }
            granted_workspace = true;
            if let Err(e) = grant_tree(&temp_dir, &t_sid) {
                if owned_temp.is_some() {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                }
                return Err(e);
            }
            granted_temp = true;
            workspace_sid_owned = Some(OwnedSid::from_string(&ws_sid)?);
            temp_sid_owned = Some(OwnedSid::from_string(&t_sid)?);
            // Point TMP/TEMP at the private temp directory.
            let w = wide(&temp_dir.to_string_lossy());
            SetEnvironmentVariableW(wide("TMP").as_ptr(), w.as_ptr());
            SetEnvironmentVariableW(wide("TEMP").as_ptr(), w.as_ptr());
        } else {
            temp_dir = parsed.temp.clone();
        }

        let outcome = (|| -> Result<i32, String> {
            let mut sids: Vec<SidAndAttributes> = Vec::new();
            sids.push(SidAndAttributes { sid: logon.as_sid(), attributes: 0 });
            sids.push(SidAndAttributes { sid: world.as_sid(), attributes: 0 });
            if parsed.mode == "workspace-write" {
                let expected = restricting_components(&parsed.mode, temp_sid_owned.is_some())?;
                if expected.len() != 4 {
                    return Err(fail("internal restricting-list mismatch"));
                }
                if let Some(ws) = workspace_sid_owned.as_mut() {
                    sids.push(SidAndAttributes { sid: ws.as_sid(), attributes: 0 });
                }
                if let Some(t) = temp_sid_owned.as_mut() {
                    sids.push(SidAndAttributes { sid: t.as_sid(), attributes: 0 });
                }
            }
            let mut restricted: Handle = std::ptr::null_mut();
            let created = CreateRestrictedToken(
                token,
                DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                sids.len() as Dword,
                sids.as_ptr(),
                &mut restricted,
            );
            if created == 0 || restricted.is_null() {
                return Err(fail(&format!(
                    "CreateRestrictedToken failed (Win32 {})",
                    GetLastError()
                )));
            }
            let inner = (|| -> Result<i32, String> {
                set_low_integrity(restricted)?;
                // Default DACL grant for the capability SID (or Everyone under
                // read-only) so anonymous pipes created by grandchildren pass
                // the write-restricted pass-2 check.
                let dacl_sid = if parsed.mode == "workspace-write" {
                    OwnedSid::from_string(write_sid.as_deref().unwrap_or("S-1-16-4096"))?
                } else {
                    OwnedSid::from_string("S-1-1-0")?
                };
                set_default_dacl_grant(restricted, dacl_sid)?;
                spawn_under_token(restricted, &parsed.command, &parsed.args, &parsed.workspace)
            })();
            CloseHandle(restricted);
            inner
        })();

        // Revoke the per-run temp ACE and remove the owned temp directory; the
        // standing workspace ACE stays as the cross-session reuse cache.
        if granted_temp {
            let t_sid = temp_write_sid(
                &std::fs::canonicalize(&temp_dir)
                    .unwrap_or_else(|_| temp_dir.clone())
                    .to_string_lossy(),
            );
            if let Err(e) = revoke_tree(&temp_dir, &t_sid) {
                eprintln!("{e}");
            }
        }
        if owned_temp.is_some() {
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
        let _ = granted_workspace;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_sid_is_deterministic_and_two_subauthority() {
        let a = workspace_write_sid("C:\\Work\\repo");
        let b = workspace_write_sid("C:\\Work\\repo");
        assert_eq!(a, b);
        assert!(a.starts_with("S-1-4-"));
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5, "S-1-4-x-y: {a}");
        assert!(parts[3].parse::<u32>().unwrap() >= 1);
        assert!(parts[3].parse::<u32>().unwrap() < (1 << 30));
        assert_ne!(workspace_write_sid("C:\\Work\\other"), a);
    }

    #[test]
    fn temp_sid_is_domain_separated_from_workspace_sid() {
        let ws = workspace_write_sid("C:\\Work\\repo");
        let temp = temp_write_sid("C:\\Temp\\close-1");
        assert!(temp.starts_with("S-1-4-"));
        assert_eq!(temp.split('-').count(), 6, "{temp}");
        assert!(temp.ends_with("-1"));
        assert_ne!(ws, temp);
        assert_ne!(temp, temp_write_sid("C:\\Temp\\close-2"));
    }

    #[test]
    fn temp_root_inside_workspace_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        let temp = ws.join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let err = assert_temp_root_outside_workspace(&ws, &temp).unwrap_err();
        assert!(err.contains("must be outside the workspace"), "{err}");
        let outside = dir.path().join("outside-temp");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(assert_temp_root_outside_workspace(&ws, &outside).is_ok());
        assert!(is_temp_root_inside_workspace(&ws, &ws).unwrap());
    }

    #[test]
    fn private_temp_must_be_disjoint_from_writable_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = a.join("b");
        let c = dir.path().join("c");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        assert!(assert_private_temp_disjoint(&[a.clone()], &b).is_err());
        assert!(assert_private_temp_disjoint(&[a.clone()], &a).is_err());
        assert!(assert_private_temp_disjoint(&[a], &c).is_ok());
    }

    #[test]
    fn restricting_list_matches_reference_and_requires_a_write_sid() {
        assert_eq!(restricting_components("read-only", false).unwrap(), vec!["logon", "everyone"]);
        assert_eq!(
            restricting_components("workspace-write", true).unwrap(),
            vec!["logon", "everyone", "workspace", "temp"]
        );
        assert!(restricting_components("workspace-write", false).is_err());
        assert!(restricting_components("danger", true).is_err());
    }

    #[test]
    fn runner_arg_parser_enforces_the_documented_contract() {
        let raw: Vec<String> = [
            "--workspace", "/ws", "--temp", "/tmp", "--mode", "workspace-write", "--",
            "cmd.exe", "/c", "echo hi",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_runner_args(&raw).unwrap();
        assert_eq!(parsed.workspace, PathBuf::from("/ws"));
        assert_eq!(parsed.temp, PathBuf::from("/tmp"));
        assert_eq!(parsed.mode, "workspace-write");
        assert_eq!(parsed.command, "cmd.exe");
        assert_eq!(parsed.args, vec!["/c", "echo hi"]);
        assert!(parsed.write_sid.is_none());

        let missing = parse_runner_args(&["--workspace".to_string()]).unwrap_err();
        assert!(missing.contains("missing value"), "{missing}");
        let no_cmd: Vec<String> =
            ["--workspace", "/ws", "--temp", "/t", "--mode", "read-only", "--"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        assert!(parse_runner_args(&no_cmd).unwrap_err().contains("missing command"));
        let ro_sid: Vec<String> = [
            "--workspace", "/ws", "--temp", "/t", "--mode", "read-only", "--write-sid",
            "S-1-4-1-1", "--", "x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert!(parse_runner_args(&ro_sid).unwrap_err().contains("read-only does not accept"));
        let half: Vec<String> = [
            "--workspace", "/ws", "--temp", "/t", "--mode", "workspace-write", "--write-sid",
            "S-1-4-1-1", "--", "x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert!(parse_runner_args(&half).unwrap_err().contains("together"));
    }

    #[test]
    fn seam_sids_are_validated_against_their_paths() {
        let ws = "C:\\Work\\repo";
        let temp = "C:\\Temp\\private";
        let raw: Vec<String> = vec![
            "--workspace".into(),
            ws.into(),
            "--temp".into(),
            temp.into(),
            "--mode".into(),
            "workspace-write".into(),
            "--write-sid".into(),
            workspace_write_sid(ws),
            "--temp-write-sid".into(),
            temp_write_sid(temp),
            "--".into(),
            "cmd.exe".into(),
        ];
        let parsed = parse_runner_args(&raw).unwrap();
        assert!(validate_seam_sids(&parsed).is_ok());
        let mut wrong = parsed.clone();
        wrong.write_sid = Some("S-1-4-1-1".into());
        assert!(validate_seam_sids(&wrong).unwrap_err().contains("does not match --workspace"));
        let mut wrong_t = parsed;
        wrong_t.temp_write_sid = Some("S-1-4-1-1-1".into());
        assert!(validate_seam_sids(&wrong_t).unwrap_err().contains("does not match --temp"));
    }

    #[test]
    fn windows_quoting_handles_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("simple"), "simple");
        assert_eq!(quote_windows_arg("a b"), "\"a b\"");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(quote_windows_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(
            build_command_line(&["cmd".into(), "/c".into(), "echo a b".into()]),
            "cmd /c \"echo a b\""
        );
    }

    #[test]
    fn runner_failure_contract_is_exit_gated_127() {
        let rules = crate::sandbox_provider::runner_failure_rules(
            crate::sandbox_provider::RunnerKind::WindowsAcl,
        );
        assert_eq!(rules[0].allowed_exit_codes, Some(vec![127]));
        assert_eq!(rules[0].fatal_signatures, vec![RUNNER_SIGNATURE.to_string()]);
        let matched = crate::sandbox_provider::classify_runner_failure(
            Some(127),
            "windows-acl-run: CreateRestrictedToken failed (Win32 5)\n",
            &rules,
        )
        .expect("runner failure");
        assert!(matched.detail.contains("CreateRestrictedToken"));
        assert!(crate::sandbox_provider::classify_runner_failure(
            Some(1),
            "windows-acl-run: printed by the child\n",
            &rules
        )
        .is_none());
    }
}
