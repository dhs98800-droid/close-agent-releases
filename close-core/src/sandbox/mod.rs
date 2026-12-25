//! Pure-Rust capability layer for tool writes and child processes.
//!
//! History: until 1.1.4 the confinement came from the host OS — a macOS-only
//! helper was handed a generated profile and every child process went through
//! it, while every other platform silently ran unconfined. "The same product"
//! therefore meant two different things depending on the machine, and the
//! guarantee could not be tested anywhere but macOS.
//!
//! 1.1.4 removes that helper. What is left is policy that runs in THIS process,
//! so every platform behaves identically and every claim below is covered by a
//! test that runs everywhere:
//!
//!   * policy   — a tier (read-only | workspace | danger) plus the writable root.
//!   * writes   — every mutating tool goes through check_write, and every write
//!                lands in the undo journal (see crate::journal).
//!   * children — allowlisted programs only, a screened shell string, a scrubbed
//!                environment, and the workspace as the default working dir.
//!   * undo     — before the first child process of a task, the workspace is
//!                pre-imaged into the task journal, so what a child changed can
//!                be rolled back.
//!
//! What this is NOT: kernel isolation. A program on the allowlist runs with the
//! user's full rights, and a shell string is a screen, not a proof.
//! Capability::PolicyOnly says exactly that, and the UI shows it.
//!
//! Known boundaries, kept on purpose and pinned by a test: some allowlisted
//! programs execute commands by design — find -exec/-delete, xargs, awk's
//! system(), tar --to-command, make, sed -i, `sh <file>` and `. <file>`. The
//! screen judges the PROGRAM and its PATH arguments; it does not read the script
//! a program is asked to interpret. Treat an allowlisted launcher as the user's
//! own shell, not as a confined one.

use std::path::{Component, Path, PathBuf};

use std::process::Command;

use std::sync::{OnceLock, RwLock};

/// Which capability tier a tool or child process runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    ReadOnly,
    Workspace,
    Danger,
}

/// How strongly a child process is confined on this host.
///
/// v3.2: every child process started through [command] is wrapped by the
/// host's kernel backend (macOS Seatbelt, Linux bwrap→Landlock, Windows ACL
/// restricted token). Kernel means the kernel refuses out-of-policy file
/// effects for those children; PolicyOnly is the honest fallback reported only
/// when no backend probe succeeds on this host (in which case confined tool
/// calls fail closed instead of silently running unconfined).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    /// A kernel backend is available and confines child processes; see
    /// [provider_description] for the selected runner and enforcement
    /// completeness (full/partial).
    Kernel,
    /// No kernel backend is usable on this host; only the in-process policy
    /// exists (and [command] refuses confined child processes).
    PolicyOnly,
}

/// A refused operation, with a reason a human (or the model) can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denied {
    pub operation: String,
    pub target: String,
    pub reason: String,
}

/// One resolved policy: a tier plus the directory it treats as writable, plus
/// the per-call additions carried by v3.2 (reference SandboxPolicy parity): explicit
/// extra writable roots and the calling session identity.
#[derive(Debug, Clone)]
pub struct Policy {
    mode: SandboxMode,
    workspace: PathBuf,
    additional_writable_roots: Vec<PathBuf>,
    session_id: Option<String>,
}

// ---------------------------------------------------------------- globals ---

static WORKSPACE: OnceLock<RwLock<PathBuf>> = OnceLock::new();

static MODE: OnceLock<RwLock<SandboxMode>> = OnceLock::new();

static EXTRA_ROOTS: OnceLock<RwLock<Vec<PathBuf>>> = OnceLock::new();

// -------------------------------------------------------------- processes ---

/// Programs a non-danger policy will start.
///
/// Two groups: the toolchains the product drives, and the POSIX utilities a
/// shell needs to be usable at all. Everything else is refused. What keeps the
/// toolbox from being a blank cheque is the path screen below: an allowed
/// program may not point a mutating operation outside the workspace.
pub const ALLOWED_PROGRAMS: &[&str] = &[
    // shells
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    // language toolchains
    "python",
    "python3",
    "python.exe",
    "py",
    "git",
    "git.exe",
    "cargo",
    "cargo.exe",
    "rustc",
    "rustup",
    "coverage",
    "llvm-cov",
    "node",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "tsc",
    "deno",
    "bun",
    "go",
    "javac",
    "java",
    "dotnet",
    "mvn",
    "gradle",
    "ruby",
    "php",
    "swift",
    "clang",
    "clang++",
    "gcc",
    "g++",
    "cc",
    // build glue
    "patch",
    "make",
    "cmake",
    "ninja",
    "pkg-config",
    "ld",
    "ar",
    // POSIX toolbox (read-only or screened by target path)
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "file",
    "stat",
    "which",
    "whereis",
    "echo",
    "printf",
    "pwd",
    "true",
    "false",
    "test",
    "[",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "sed",
    "awk",
    "cut",
    "sort",
    "uniq",
    "tr",
    "diff",
    "cmp",
    "comm",
    "xargs",
    "find",
    "fd",
    "id",
    "uname",
    "whoami",
    "hostname",
    "nproc",
    "base64",
    "sha256sum",
    "shasum",
    "md5sum",
    "openssl",
    "cp",
    "mv",
    "rm",
    "mkdir",
    "rmdir",
    "touch",
    "ln",
    "chmod",
    "tee",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "env",
    "date",
    "sleep",
    "seq",
    "mktemp",
    "tar",
    "unzip",
    "zip",
    "gzip",
    "gunzip",
];

/// Programs refused even though a shell could reach them: privilege escalation
/// and system control are outside what an agent may do, everywhere.
pub const FORBIDDEN_PROGRAMS: &[&str] = &[
    "sudo",
    "su",
    "doas",
    "pkexec",
    "runas",
    "shutdown",
    "reboot",
    "halt",
    "systemctl",
    "launchctl",
    "mount",
    "umount",
    "diskutil",
    "mkfs",
    "dd",
];

/// Programs that exist to move bytes off this machine. Refused in every tier
/// but danger: the agent's own network goes through the Rust HTTP client, which
/// has the host allowlist. (python/git can still reach the network — that gap is
/// documented in the module docs and pinned by a test.)
pub const NETWORK_PROGRAMS: &[&str] = &[
    "curl", "wget", "nc", "netcat", "ncat", "socat", "telnet", "ssh", "scp", "sftp", "ftp", "ping",
    "dig", "nslookup", "host",
];

/// Programs whose arguments are DESTINATIONS. Their absolute arguments are
/// checked against the policy, so an allowlisted `rm` cannot still reach $HOME.
pub const MUTATING_PROGRAMS: &[&str] = &[
    "cp", "mv", "rm", "mkdir", "rmdir", "touch", "ln", "chmod", "tee", "tar", "unzip", "zip",
    "gzip", "gunzip", "patch",
];

/// Shell builtins: they never exist as a file, so the allowlist check must not
/// refuse them (a script ending in "exit" is not an escape attempt).
pub const SHELL_BUILTINS: &[&str] = &[
    "cd", "exit", "return", "export", "unset", "set", "shift", "read", "wait", "jobs", "true",
    "false", ":", "type", "hash", "umask", "alias", "unalias", "source", ".", "break", "continue",
    "local", "declare", "readonly", "let", "trap", "ulimit", "getopts",
];

/// Execution-level report for one confined command construction: which runner
/// confines the child, how completely (full/partial), and the policy boundary.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionReport {
    /// Selected runner identity (seatbelt / bwrap / landlock / windows-acl /
    /// configured), or None when no confinement applies (danger mode).
    pub runner: Option<String>,
    /// full | partial, or None when no confinement applies.
    pub enforcement: Option<String>,
    /// Canonical sandbox mode the command ran under.
    pub mode: String,
    /// Workspace root the policy enforced.
    pub workspace: String,
    /// True when the argv was wrapped / kernel-confined.
    pub confined: bool,
}

thread_local! {
    static LAST_REPORT: std::cell::RefCell<Option<ExecutionReport>> =
        const { std::cell::RefCell::new(None) };
    static LAST_CONFINED: std::cell::RefCell<Option<ConfinedInfo>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Debug, Clone)]
struct ConfinedInfo {
    denial_signatures: Vec<String>,
    runner_failure_rules: Vec<crate::sandbox_provider::RunnerFailureRule>,
}

// ------------------------------------------------------------ pre-imaging ---

/// Build/VCS trees neither the pre-image walk nor the v3.0.6 journal index
/// descends into: their contents are large, regenerable, and never what an undo
/// is meant to restore.
pub(crate) const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".idea",
    ".vscode",
    "Pods",
    "DerivedData",
    ".gradle",
    ".cargo",
    ".close",
];

/// What the pre-spawn snapshot managed to protect.
#[derive(Debug, Clone, Default)]
pub struct SpawnGuard {
    pub files_seen: usize,
    pub protected: usize,
    pub unprotected: Vec<PathBuf>,
    pub truncated: bool,
    pub skipped: bool,
}

static SPAWN_CACHE: OnceLock<RwLock<Option<(String, SpawnGuard)>>> = OnceLock::new();

mod exec;
mod policy;
mod shell_screen;

pub use exec::attribute_last;
use exec::collect_workspace_files;
pub use exec::command;
pub use exec::command_with_report;
pub use exec::confine_argv;
use exec::confine_process;
pub use exec::ensure_tool_dir;
pub use exec::guard_write;
pub use exec::hint;
pub use exec::last_execution_report;
pub use exec::pre_spawn_snapshot;
use exec::spawn_cache;
use exec::store_confined;
pub use exec::tool_path;
pub use policy::canonical_mode_name;
pub use policy::capability;
pub use policy::configured_writable_roots;
pub use policy::enforces;
use policy::extra_roots_cell;
pub use policy::implicit_extra_writable_roots;
use policy::is_dev_null;
pub use policy::kernel_backend_available;
pub use policy::mode;
use policy::mode_cell;
use policy::normalize_lexically;
pub use policy::policy_enforced;
use policy::profile_text;
pub use policy::provider_description;
use policy::provider_host_available;
use policy::resolve;
pub use policy::resolve_dir_in;
pub use policy::resolve_tool_dir;
pub use policy::set_mode;
pub use policy::set_workspace;
pub use policy::set_writable_roots;
use policy::under_attachments;
use policy::under_temp;
use policy::workspace_cell;
use shell_screen::absolute_word;
use shell_screen::expand_env;
use shell_screen::expand_substitutions;
pub use shell_screen::filtered_env;
use shell_screen::guard_data_dir;
use shell_screen::is_shell;
use shell_screen::looks_like_an_unstripped_quote;
use shell_screen::matching_paren;
use shell_screen::outside_policy;
use shell_screen::plain;
use shell_screen::policy_roots;
use shell_screen::program_basename;
use shell_screen::quotes_are_unbalanced;
use shell_screen::redirect_targets;
use shell_screen::resolve_arg;
use shell_screen::resolve_cd;
use shell_screen::screen_embedded_substitutions;
pub use shell_screen::screen_shell_script;
use shell_screen::scrub_env;
use shell_screen::shell_script_arg;
use shell_screen::shell_script_arg_index;
use shell_screen::shell_script_text;
use shell_screen::split_segments;
use shell_screen::strip_redirects;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2_sandbox_arg_tests;
