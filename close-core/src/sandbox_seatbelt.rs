//! v2.2 -- macOS seatbelt sandbox profile generation.
//!
//! The in-process policy in [crate::sandbox] decides what THIS process may
//! write; it cannot stop a child process. This module is the missing half: it
//! renders an SBPL profile that sandbox-exec(1) hands to the macOS kernel, so
//! "rm -rf ~/x" fails on a system call instead of being caught by a string
//! screen.
//!
//! Everything here is PURE. No file is written, no process is started, no
//! environment variable is read: the caller supplies the paths, asks for the
//! profile text, writes it to a temp file, and builds the argv with
//! [command_argv]. That split is what makes the layer testable on Linux and
//! Windows CI, and it is why this module compiles everywhere.
//!
//! Tiers mirror the reference TUI's names, because a reader who knows the reference implementation should not have
//! to relearn the vocabulary:
//!
//! * [Tier::ReadOnly] -- everything readable except the protected data
//!   directory, nothing writable, no network.
//! * [Tier::WorkspaceWrite] -- the workspace subtree plus the scratch roots are
//!   writable, everything else is read-only, no network.
//! * [Tier::DangerFullAccess] -- no profile at all; the caller runs unconfined.
//!
//! Known limits, stated rather than papered over:
//!
//! * No domain allowlist. SBPL matches sockets, not host names, so a profile can
//!   only say "outbound allowed" or "outbound denied". There is no per-domain
//!   filter here, and there cannot be one.
//! * Path matching is lexical. Roots are compared component-wise after
//!   collapsing "." and ".."; symlinks are NOT resolved. The kernel resolves the
//!   real vnode before the check, so the profile still holds under a symlink --
//!   but a profile built from an unresolved root can deny a path the caller
//!   meant to allow (and vice versa) when the workspace itself is a symlink.
//! * No size, count or rate limit. SBPL governs access, not how much.
//! * (allow process-exec) stays unrestricted. Confining which binaries may run
//!   would break every toolchain that spawns helpers, so the program allowlist
//!   in [crate::sandbox] keeps that job.
//! * ReadOnly leaves no writable path at all, so a program that insists on
//!   writing /dev/null fails; use WorkspaceWrite for those.
//! * [validate_profile] understands the SBPL subset this generator emits. An
//!   unknown filter form is treated as matching everything, which makes the
//!   validator stricter, never laxer.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};

/// Where macOS ships sandbox-exec(1).
///
/// Pinned rather than looked up on PATH: a profile sandbox must never be
/// defeated by a sandbox-exec earlier in the user's PATH.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Which capability tier a generated profile describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Everything readable except the protected data directory; nothing
    /// writable; no network.
    ReadOnly,
    /// The workspace subtree plus the scratch roots are writable; everything
    /// else is read-only; no network.
    WorkspaceWrite,
    /// No profile is generated. The caller runs the program unconfined, and
    /// that is a decision the user made explicitly.
    DangerFullAccess,
}

impl Default for Tier {
    fn default() -> Self {
        Self::WorkspaceWrite
    }
}

impl Tier {
    /// The config spelling, matching the strings the rest of the product uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// Parse a config value.
    ///
    /// An unknown value falls back to [Tier::WorkspaceWrite] -- the same rule
    /// [crate::sandbox::SandboxMode::parse] follows. A typo keeps a profile in
    /// force; it never silently means "danger".
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "read-only" | "readonly" | "ro" => Self::ReadOnly,
            "danger-full-access" | "danger" | "full" | "off" | "none" | "unsafe" => {
                Self::DangerFullAccess
            }
            _ => Self::WorkspaceWrite,
        }
    }

    /// True when this tier produces a profile. The one place that decides
    /// whether a child gets kernel confinement at all.
    pub fn is_confined(self) -> bool {
        !matches!(self, Self::DangerFullAccess)
    }
}

/// The result of asking for a profile.
///
/// Two states instead of Option<String> so the danger case cannot be mistaken
/// for "generation failed": it is a successful answer that says "no profile".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxProfile {
    /// Run the program as-is; the tier opted out of kernel confinement.
    Unconfined,
    /// SBPL text to write to a file and pass as the argument of -f.
    Seatbelt(String),
}

impl SandboxProfile {
    /// The profile text, or None in the unconfined case.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Unconfined => None,
            Self::Seatbelt(t) => Some(t),
        }
    }

    /// True when a kernel policy is in force.
    pub fn is_confined(&self) -> bool {
        matches!(self, Self::Seatbelt(_))
    }
}

/// Everything a profile is rendered from. All paths come from the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSpec {
    pub tier: Tier,
    /// Root of the directory tree WorkspaceWrite may write. Unused by ReadOnly,
    /// still required: an empty value is a configuration bug, and silently
    /// ignoring it is how a profile ends up with no writable root at all while
    /// the caller believes otherwise.
    pub workspace: PathBuf,
    /// Close's own data directory. Denied for read and write in both confined
    /// tiers -- a profile that lets a child rewrite the SQLite database or the
    /// undo journal undermines both audit and undo.
    pub data_dir: PathBuf,
    /// Directories that stay writable outside the workspace: the temp roots a
    /// toolchain needs. Defaults to [default_scratch_roots].
    pub scratch: Vec<PathBuf>,
    /// Open outbound sockets for a confined tier. There is deliberately no
    /// domain list: SBPL cannot express one.
    pub allow_network_outbound: bool,
    /// v3.2: leave network out of the policy entirely (reference's sandbox vocabulary
    /// is filesystem-only). Keeps the previous Close behaviour where an
    /// allowlisted toolchain could reach the network.
    pub network_unrestricted: bool,
    /// v3.2: explicit extra writable roots granted alongside the workspace
    /// (per-call additional writable directories).
    pub extra_writable: Vec<PathBuf>,
}

impl ProfileSpec {
    /// A spec with the default scratch roots and no network.
    pub fn new(tier: Tier, workspace: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            tier,
            workspace: workspace.into(),
            data_dir: data_dir.into(),
            scratch: default_scratch_roots(),
            allow_network_outbound: false,
            network_unrestricted: false,
            extra_writable: Vec::new(),
        }
    }

    /// Replace the writable-outside-the-workspace roots.
    pub fn with_scratch(mut self, scratch: Vec<PathBuf>) -> Self {
        self.scratch = scratch;
        self
    }

    /// Allow outbound network (still no inbound, and still no domain filter).
    pub fn with_network_outbound(mut self, allow: bool) -> Self {
        self.allow_network_outbound = allow;
        self
    }

    /// v3.2: remove the network rule altogether (filesystem-only sandbox).
    pub fn with_network_unrestricted(mut self, allow: bool) -> Self {
        self.network_unrestricted = allow;
        self
    }

    /// v3.2: grant explicit extra writable directories under workspace-write.
    pub fn with_extra_writable(mut self, roots: Vec<PathBuf>) -> Self {
        self.extra_writable = roots;
        self
    }
}

/// The temp roots a confined child needs, hard-coded on purpose.
///
/// A pure module may not read TMPDIR, and the macOS temp dir lives under
/// /private/var/folders/<xx>/<yy>/T -- the parent must be opened, so the shared
/// /private/var/folders root is listed. /tmp is a symlink to /private/tmp and
/// seatbelt matches the resolved path, so both spellings are present. TMPDIR is
/// widely treated as semi-private; listing the whole tree is broader than ideal,
/// and it is still far narrower than a writable home directory.
///
/// Consequence worth knowing: a workspace that lives INSIDE one of these roots
/// (a repo checked out under /tmp, say) gains nothing from the workspace rule
/// there, because the scratch root already allows it.
pub fn default_scratch_roots() -> Vec<PathBuf> {
    ["/tmp", "/private/tmp", "/private/var/folders", "/var/folders"]
        .iter()
        .map(PathBuf::from)
        .collect()
}

/// Render the profile for a spec.
///
/// [Tier::DangerFullAccess] returns [SandboxProfile::Unconfined] and renders
/// nothing. Both confined tiers are fully validated before returning -- a
/// profile that is syntactically broken or does not actually deny the protected
/// data directory is an error here, never a file the caller might trust.
///
/// Errors: empty, relative or filesystem-root workspace/data_dir, a control
/// character in any path, a scratch root of "/", or a workspace that lives
/// inside the data directory (the generated deny would then swallow the
/// workspace's own writes).
pub fn generate_profile(spec: &ProfileSpec) -> Result<SandboxProfile> {
    if !spec.tier.is_confined() {
        return Ok(SandboxProfile::Unconfined);
    }
    let workspace = confine_root(&spec.workspace, "workspace")?;
    let data_dir = confine_root(&spec.data_dir, "data dir")?;
    if workspace.starts_with(&data_dir) {
        bail!(
            "the workspace {} is inside the data dir {}: every write in the workspace \
             would be denied by the data-dir rule, so the profile would be wrong twice",
            workspace.display(),
            data_dir.display()
        );
    }
    let mut scratch = Vec::with_capacity(spec.scratch.len());
    for root in &spec.scratch {
        scratch.push(confine_root(root, "scratch root")?);
    }

    let text = render(spec, &workspace, &data_dir, &scratch);
    validate_profile(&text)?;

    let protected = [
        data_dir.clone(),
        data_dir.join("journal"),
        data_dir.join("trash"),
        data_dir.join("close.db"),
    ];
    let refs: Vec<&Path> = protected.iter().map(|p| p.as_path()).collect();
    validate_denials(&text, &refs)?;

    if spec.tier == Tier::ReadOnly && has_write_allow(&text)? {
        bail!("a read-only profile must not contain a single file-write allow");
    }
    Ok(SandboxProfile::Seatbelt(text))
}

/// Build the argv that runs a program under the profile at a path:
/// sandbox-exec -f <profile> -- <program> <args...>.
///
/// Arguments are passed as separate argv entries, so spaces, quotes and shell
/// metacharacters need no quoting and are never re-interpreted. An empty
/// program is not rejected here -- this is a formatting function; the program
/// allowlist in [crate::sandbox] is what decides whether it may run.
pub fn command_argv(profile_path: &Path, program: &str, args: &[String]) -> Vec<String> {
    let mut argv = Vec::with_capacity(args.len() + 5);
    argv.push(SANDBOX_EXEC.to_string());
    argv.push("-f".to_string());
    argv.push(profile_path.to_string_lossy().into_owned());
    argv.push("--".to_string());
    argv.push(program.to_string());
    argv.extend(args.iter().cloned());
    argv
}

/// The unconfined counterpart of [command_argv], so a caller has one shape for
/// both branches instead of two ad-hoc vec literals.
pub fn direct_argv(program: &str, args: &[String]) -> Vec<String> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string());
    argv.extend(args.iter().cloned());
    argv
}

/// Expand a leading tilde against a caller-supplied home directory.
///
/// Purity is the point: the home directory is a parameter, so this module never
/// reads HOME and the expansion is testable with an arbitrary fake home.
/// "~user" is refused rather than guessed at -- resolving another account's home
/// needs the password database, which is a job for the caller.
pub fn expand_tilde(raw: &str, home: &Path) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("empty path");
    }
    if raw == "~" {
        return Ok(home.to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if home.as_os_str().is_empty() {
            bail!("cannot expand the tilde: the supplied home directory is empty");
        }
        return Ok(home.join(rest));
    }
    if raw.starts_with('~') {
        bail!("{raw}: '~user' is not expanded; pass an absolute path");
    }
    Ok(PathBuf::from(raw))
}

/// Structural validation of profile text, for a profile from anywhere.
///
/// Checks: the text parses (so parentheses and string literals are balanced),
/// contains (deny default) as its only default rule, and contains no form that
/// makes the policy meaningless -- (allow default), a write allow with no path
/// filter, or a write allow covering the filesystem root.
///
/// It does NOT know the tier, so it cannot check that the network is closed or
/// that a particular directory is denied; [validate_denials] does that, and
/// [generate_profile] runs both.
pub fn validate_profile(text: &str) -> Result<()> {
    let rules = parse_rules(text)?;
    if rules.is_empty() {
        bail!("profile contains no rules");
    }
    let mut default_denied = false;
    for rule in &rules {
        match rule.decision {
            Decision::Deny => {
                if rule.op == "default" {
                    default_denied = true;
                }
            }
            Decision::Allow => {
                if rule.op == "default" {
                    bail!("(allow default) makes every rule below it meaningless");
                }
                if is_write_op(&rule.op) {
                    if rule.filters.is_empty() {
                        bail!(
                            "(allow {}) with no path filter makes the whole disk writable",
                            rule.op
                        );
                    }
                    if rule.filters.iter().any(Filter::matches_everything) {
                        bail!(
                            "(allow {}) covers the filesystem root, which makes the workspace \
                             limit meaningless",
                            rule.op
                        );
                    }
                }
            }
        }
    }
    if !default_denied {
        bail!("profile must contain (deny default); without it the policy is opt-in");
    }
    Ok(())
}

/// Check that every path in the protected list is denied for BOTH read and
/// write by an explicit rule, and that no later rule re-allows it.
///
/// "Denied by omission" is not enough: an unlisted path is denied by
/// (deny default) today and silently becomes readable the day someone adds
/// (allow file-read*) above it. Requiring a matching deny rule is what keeps
/// the promise visible in the text a reviewer reads.
pub fn validate_denials(text: &str, protected: &[&Path]) -> Result<()> {
    let rules = parse_rules(text)?;
    for path in protected {
        for family in [Family::Read, Family::Write] {
            if decide(&rules, path, family) {
                bail!(
                    "profile allows {} access to {}, which must stay protected",
                    family.as_str(),
                    path.display()
                );
            }
            if !explicit_deny(&rules, path, family) {
                bail!(
                    "profile has no {} deny rule for {}: it would only be blocked by \
                     (deny default), which the next allow rule would undo",
                    family.as_str(),
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// Whether the profile lets a child read a path.
///
/// The answer follows seatbelt's own rule: rules are evaluated top to bottom and
/// the LAST matching one wins, with (deny default) underneath everything. An
/// error means the text could not be parsed.
pub fn allows_read(text: &str, path: &Path) -> Result<bool> {
    Ok(decide(&parse_rules(text)?, path, Family::Read))
}

/// Whether the profile lets a child write a path. See [allows_read].
pub fn allows_write(text: &str, path: &Path) -> Result<bool> {
    Ok(decide(&parse_rules(text)?, path, Family::Write))
}

// ------------------------------------------------------------- generation ---

fn render(spec: &ProfileSpec, workspace: &Path, data_dir: &Path, scratch: &[PathBuf]) -> String {
    let mut out = String::new();
    // (version 1) is the SBPL header every real profile opens with; the policy
    // itself starts at (deny default), which is the rule that matters.
    out.push_str("(version 1)\n");
    out.push_str("(deny default)\n");

    out.push_str("; process: the program allowlist in sandbox.rs still decides WHAT may run.\n");
    out.push_str("(allow process-exec)\n");
    out.push_str("(allow process-fork)\n");
    out.push_str("(allow signal (target same-sandbox))\n");
    // v3.2: toolchains probe Mach services (e.g. confstr DARWIN_USER_TEMP_DIR);
    // denying mach-lookup made python/git print spurious warnings under the
    // default kernel sandbox. Mach lookup grants no file-write authority.
    out.push_str("(allow mach-lookup)\n");
    // Rust's runtime queries sysctl during stack-guard initialization; without
    // it a confined cargo/rustc aborts with "failed to allocate a guard page"
    // under (deny default).
    out.push_str("(allow sysctl-read)\n");

    out.push_str("; reads: everything except Close's own data dir, denied below.\n");
    out.push_str("(allow file-read*)\n");

    out.push_str("; writes:\n");
    match spec.tier {
        Tier::ReadOnly => {
            // (deny default) already covers this; saying it out loud keeps a
            // reader from wondering whether a write slipped through.
            out.push_str("(deny file-write*)\n");
        }
        // Danger never reaches render(): generate_profile returns before it.
        _ => {
            let mut roots: Vec<&Path> = Vec::with_capacity(scratch.len() + spec.extra_writable.len() + 1);
            roots.push(workspace);
            roots.extend(spec.extra_writable.iter().map(|p| p.as_path()));
            roots.extend(scratch.iter().map(|p| p.as_path()));
            out.push_str("(allow file-write*");
            for root in roots {
                out.push_str(&format!(" (subpath {})", quote(root)));
            }
            // /dev/null is the one device every toolchain writes to. The two
            // closing parens end the literal filter and the allow rule.
            out.push_str(&format!(" (literal {}))\n", quote(Path::new("/dev/null"))));
        }
    }

    out.push_str("; Close's own data directory. The last matching rule wins, so these\n");
    out.push_str("; denies MUST stay below the allows above.\n");
    let protected = [
        ("subpath", data_dir.to_path_buf()),
        ("subpath", data_dir.join("journal")),
        ("subpath", data_dir.join("trash")),
        ("literal", data_dir.join("close.db")),
    ];
    for family in ["file-read*", "file-write*"] {
        for (kind, path) in &protected {
            out.push_str(&format!("(deny {family} ({kind} {}))\n", quote(path)));
        }
    }

    out.push_str("; network: SBPL matches sockets, not host names, so there is no domain\n");
    out.push_str("; allowlist -- this is a global switch, not a filter.\n");
    if spec.network_unrestricted {
        out.push_str("; v3.2: filesystem-only sandbox (network is outside the vocabulary).\n");
        out.push_str("(allow network*)\n");
    } else {
        out.push_str("(deny network*)\n");
        if spec.allow_network_outbound {
            // Below the blanket deny, so it wins for outbound only; bind and
            // inbound stay denied.
            out.push_str("(allow network-outbound)\n");
        }
    }
    out
}

/// SBPL string literal: backslash and double quote escaped, nothing else
/// interpreted.
fn quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Validate one caller-supplied root and collapse its "." and ".." segments.
fn confine_root(raw: &Path, what: &str) -> Result<PathBuf> {
    if raw.as_os_str().is_empty() {
        bail!("{what} is empty; refusing to generate a profile for an unset path");
    }
    if raw.to_string_lossy().chars().any(|c| c.is_control()) {
        bail!(
            "{what} {} contains a control character, which cannot be written into an \
             SBPL string literal",
            raw.display()
        );
    }
    if !raw.is_absolute() {
        bail!("{what} must be absolute, got {}", raw.display());
    }
    let normalized = normalize(raw);
    if normalized.parent().is_none() {
        bail!("{what} may not be the filesystem root: that would allow or deny everything");
    }
    Ok(normalized)
}

/// Collapse "." and ".." without touching the filesystem.
///
/// Lexical on purpose: canonicalizing would resolve symlinks midway through, so
/// the profile would name paths the caller never passed in. See the module docs
/// for what that costs.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ---------------------------------------------------------------- SBPL AST ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Read,
    Write,
}

impl Family {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// A path filter inside a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Filter {
    /// (subpath "p"): p itself and everything below it.
    Subpath(PathBuf),
    /// (literal "p"): exactly p.
    Literal(PathBuf),
    /// (prefix "s"): string prefix, kept because SBPL has it.
    Prefix(String),
    /// Any form this module does not model (regex, extension, a bare atom, a
    /// nested require-all). Treated as matching everything, which can only make
    /// the validator stricter.
    Opaque,
}

impl Filter {
    fn matches(&self, target: &Path) -> bool {
        match self {
            Self::Subpath(root) => target.starts_with(root),
            Self::Literal(exact) => target == exact,
            Self::Prefix(prefix) => target.to_string_lossy().starts_with(prefix.as_str()),
            Self::Opaque => true,
        }
    }

    /// True when the filter covers every path on the volume.
    fn matches_everything(&self) -> bool {
        match self {
            Self::Subpath(p) | Self::Literal(p) => p.parent().is_none(),
            Self::Prefix(s) => s.is_empty() || s == "/",
            Self::Opaque => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    decision: Decision,
    op: String,
    filters: Vec<Filter>,
}

impl Rule {
    fn applies_to(&self, family: Family) -> bool {
        match family {
            Family::Write => is_write_op(&self.op),
            Family::Read => self.op.starts_with("file-read"),
        }
    }

    fn matches(&self, target: &Path) -> bool {
        self.filters.is_empty() || self.filters.iter().any(|f| f.matches(target))
    }
}

fn is_write_op(op: &str) -> bool {
    op.starts_with("file-write")
}

/// Last matching rule wins, default deny -- the same evaluation seatbelt uses.
fn decide(rules: &[Rule], path: &Path, family: Family) -> bool {
    let target = normalize(path);
    let mut allowed = false;
    for rule in rules {
        if !rule.applies_to(family) || !rule.matches(&target) {
            continue;
        }
        allowed = rule.decision == Decision::Allow;
    }
    allowed
}

fn explicit_deny(rules: &[Rule], path: &Path, family: Family) -> bool {
    let target = normalize(path);
    rules.iter().any(|rule| {
        rule.decision == Decision::Deny
            && rule.applies_to(family)
            && !rule.filters.is_empty()
            && rule.matches(&target)
    })
}

fn has_write_allow(text: &str) -> Result<bool> {
    Ok(parse_rules(text)?
        .iter()
        .any(|rule| rule.decision == Decision::Allow && is_write_op(&rule.op)))
}

// --------------------------------------------------------------- SBPL parse ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum Sexp {
    Atom(String),
    Str(String),
    List(Vec<Sexp>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    Atom(String),
    Str(String),
}

fn tokenize(text: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' => tokens.push(Token::Open),
            ')' => tokens.push(Token::Close),
            // A semicolon starts a comment that runs to the end of the line.
            ';' => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            '"' => {
                let mut literal = String::new();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => literal.push('\n'),
                            Some('t') => literal.push('\t'),
                            Some(other) => literal.push(other),
                            None => bail!("profile ends inside an unterminated string literal"),
                        },
                        Some(ch) => literal.push(ch),
                        None => bail!("profile ends inside an unterminated string literal"),
                    }
                }
                tokens.push(Token::Str(literal));
            }
            c => {
                let mut atom = String::new();
                atom.push(c);
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace()
                        || next == '('
                        || next == ')'
                        || next == '"'
                        || next == ';'
                    {
                        break;
                    }
                    atom.push(next);
                    chars.next();
                }
                tokens.push(Token::Atom(atom));
            }
        }
    }
    Ok(tokens)
}

fn parse_node(tokens: &[Token], index: &mut usize) -> Result<Sexp> {
    match tokens.get(*index) {
        Some(Token::Open) => {
            *index += 1;
            let mut items = Vec::new();
            loop {
                match tokens.get(*index) {
                    Some(Token::Close) => {
                        *index += 1;
                        return Ok(Sexp::List(items));
                    }
                    Some(_) => items.push(parse_node(tokens, index)?),
                    None => bail!("unbalanced parentheses: the profile ends inside a list"),
                }
            }
        }
        Some(Token::Close) => bail!("unbalanced parentheses: unexpected ')'"),
        Some(Token::Atom(atom)) => {
            *index += 1;
            Ok(Sexp::Atom(atom.clone()))
        }
        Some(Token::Str(literal)) => {
            *index += 1;
            Ok(Sexp::Str(literal.clone()))
        }
        None => bail!("unbalanced parentheses: the profile ends mid-expression"),
    }
}

fn parse_rules(text: &str) -> Result<Vec<Rule>> {
    let tokens = tokenize(text)?;
    let mut forms = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        forms.push(parse_node(&tokens, &mut index)?);
    }
    let mut rules = Vec::new();
    for form in &forms {
        let Sexp::List(items) = form else {
            bail!("every top-level form must be a parenthesised rule");
        };
        let Some(Sexp::Atom(head)) = items.first() else {
            bail!("a rule must start with its operation");
        };
        let head = head.as_str();
        match head {
            "version" => {
                if let Some(Sexp::Atom(version)) = items.get(1) {
                    if version.as_str() != "1" {
                        bail!("unsupported SBPL version {version}");
                    }
                }
                continue;
            }
            "allow" | "deny" => {}
            other => bail!("unsupported top-level form ({other} ...)"),
        }
        let Some(Sexp::Atom(op)) = items.get(1) else {
            bail!("the {head} rule needs an operation such as file-read*");
        };
        let mut filters = Vec::new();
        for item in &items[2..] {
            filters.push(match item {
                Sexp::List(sub) => parse_filter(sub),
                // A bare string or atom is not how this generator writes a
                // filter; treat it as unmodelled rather than guess.
                _ => Filter::Opaque,
            });
        }
        rules.push(Rule {
            decision: if head == "allow" {
                Decision::Allow
            } else {
                Decision::Deny
            },
            op: op.clone(),
            filters,
        });
    }
    Ok(rules)
}

fn parse_filter(items: &[Sexp]) -> Filter {
    let Some(Sexp::Atom(kind)) = items.first() else {
        return Filter::Opaque;
    };
    let Some(Sexp::Str(value)) = items.get(1) else {
        return Filter::Opaque;
    };
    match kind.as_str() {
        "subpath" => Filter::Subpath(normalize(Path::new(value))),
        "literal" => Filter::Literal(normalize(Path::new(value))),
        "prefix" => Filter::Prefix(value.clone()),
        _ => Filter::Opaque,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(tier: Tier) -> ProfileSpec {
        ProfileSpec::new(tier, "/tmp/close-seatbelt/repo", "/tmp/close-seatbelt/data")
    }

    fn text_of(spec: &ProfileSpec) -> String {
        match generate_profile(spec).expect("profile") {
            SandboxProfile::Seatbelt(text) => text,
            other => panic!("expected a profile, got {other:?}"),
        }
    }

    fn ws_text() -> String {
        text_of(&spec(Tier::WorkspaceWrite))
    }

    // ------------------------------------------------------------ the tiers ---

    #[test]
    fn danger_full_access_generates_no_profile_at_all() {
        let profile = generate_profile(&spec(Tier::DangerFullAccess)).expect("no error");
        assert_eq!(profile, SandboxProfile::Unconfined);
        assert!(profile.text().is_none());
        assert!(!profile.is_confined());
    }

    #[test]
    fn every_confined_profile_opens_with_a_default_deny() {
        for tier in [Tier::ReadOnly, Tier::WorkspaceWrite] {
            let text = text_of(&spec(tier));
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines[0], "(version 1)", "{tier:?}");
            assert_eq!(lines[1], "(deny default)", "{tier:?}");
        }
    }

    #[test]
    fn read_only_allows_reads_but_not_a_single_write() {
        let text = text_of(&spec(Tier::ReadOnly));
        assert!(!has_write_allow(&text).unwrap(), "{text}");
        assert!(allows_read(&text, Path::new("/tmp/close-seatbelt/repo/src/main.rs")).unwrap());
        assert!(!allows_write(&text, Path::new("/tmp/close-seatbelt/repo/src/main.rs")).unwrap());
        assert!(!allows_write(&text, Path::new("/tmp")).unwrap());
    }

    #[test]
    fn workspace_write_allows_the_workspace_and_its_subtree() {
        let text = ws_text();
        assert!(allows_write(&text, Path::new("/tmp/close-seatbelt/repo")).unwrap());
        assert!(allows_write(&text, Path::new("/tmp/close-seatbelt/repo/a/b/c.txt")).unwrap());
        assert!(allows_read(&text, Path::new("/tmp/close-seatbelt/repo/a/b/c.txt")).unwrap());
    }

    #[test]
    fn workspace_write_refuses_writes_outside_the_workspace() {
        let text = ws_text();
        // Not under /tmp: the scratch roots are writable on purpose, so a path
        // there would prove nothing about the workspace rule.
        for outside in [
            "/etc/passwd",
            "/opt/close-seatbelt/other/x",
            "/home/user/.ssh/authorized_keys",
        ] {
            assert!(!allows_write(&text, Path::new(outside)).unwrap(), "{outside}");
            assert!(allows_read(&text, Path::new(outside)).unwrap(), "{outside}");
        }
    }

    #[test]
    fn workspace_write_keeps_the_scratch_roots_writable() {
        let text = ws_text();
        for scratch in ["/tmp/scratch.txt", "/private/var/folders/a/b/T/x", "/dev/null"] {
            assert!(allows_write(&text, Path::new(scratch)).unwrap(), "{scratch}");
        }
    }

    #[test]
    fn a_shared_prefix_is_not_the_workspace() {
        // Component-wise matching: /opt/close/repo2 is NOT inside /opt/close/repo.
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/opt/close/repo", "/opt/close/data");
        let text = text_of(&spec);
        assert!(allows_write(&text, Path::new("/opt/close/repo/a")).unwrap());
        assert!(!allows_write(&text, Path::new("/opt/close/repo2/file")).unwrap());
    }

    // -------------------------------------------------- the protected data dir ---

    #[test]
    fn the_data_dir_is_denied_for_read_and_write() {
        let text = ws_text();
        for path in [
            "/tmp/close-seatbelt/data",
            "/tmp/close-seatbelt/data/journal/t1/x",
            "/tmp/close-seatbelt/data/trash/t1/y",
            "/tmp/close-seatbelt/data/close.db",
        ] {
            assert!(!allows_write(&text, Path::new(path)).unwrap(), "write {path}");
            assert!(!allows_read(&text, Path::new(path)).unwrap(), "read {path}");
        }
        // A sibling whose name merely starts the same still reads fine.
        assert!(allows_read(&text, Path::new("/tmp/close-seatbelt/database/x")).unwrap());
    }

    #[test]
    fn the_data_dir_denies_come_after_the_allows_they_override() {
        let text = ws_text();
        let read_allow = text.find("(allow file-read*)").expect("read allow");
        let deny = text
            .find("(deny file-read* (subpath \"/tmp/close-seatbelt/data\"))")
            .expect("data deny");
        assert!(
            read_allow < deny,
            "seatbelt takes the LAST matching rule, so order matters"
        );
    }

    // ------------------------------------------------------------------ net ---

    #[test]
    fn network_is_denied_in_both_confined_tiers() {
        for tier in [Tier::ReadOnly, Tier::WorkspaceWrite] {
            let text = text_of(&spec(tier));
            assert!(text.contains("(deny network*)"), "{tier:?}");
            assert!(!text.contains("(allow network"), "{tier:?}");
        }
    }

    #[test]
    fn network_outbound_can_be_opened_but_only_outbound() {
        let text = text_of(&spec(Tier::WorkspaceWrite).with_network_outbound(true));
        let deny = text.find("(deny network*)").expect("blanket deny");
        let allow = text.find("(allow network-outbound)").expect("outbound allow");
        assert!(deny < allow, "the allow must be the last matching rule");
        assert!(!text.contains("(allow network-inbound)"), "{text}");
        assert!(!text.contains("(allow network-bind)"), "{text}");
        assert!(
            text.contains("no domain"),
            "the profile must not pretend to filter by host"
        );
    }

    // ------------------------------------------------------- paths and names ---

    #[test]
    fn a_path_with_spaces_and_unicode_survives_generation() {
        let spec = ProfileSpec::new(
            Tier::WorkspaceWrite,
            "/tmp/close seatbelt/\u{4ed3}\u{5e93} with space",
            "/tmp/close seatbelt/\u{6570}\u{636e}",
        );
        let text = text_of(&spec);
        assert!(
            text.contains("(subpath \"/tmp/close seatbelt/\u{4ed3}\u{5e93} with space\")"),
            "{text}"
        );
        assert!(allows_write(&text, Path::new("/tmp/close seatbelt/\u{4ed3}\u{5e93} with space/a b.rs")).unwrap());
        assert!(!allows_write(&text, Path::new("/tmp/close seatbelt/\u{6570}\u{636e}/close.db")).unwrap());
    }

    #[test]
    fn a_quote_or_backslash_in_a_path_is_escaped_and_still_matches() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/tmp/a\"b/c\\d", "/tmp/data");
        let text = text_of(&spec);
        assert!(text.contains("(subpath \"/tmp/a\\\"b/c\\\\d\")"), "{text}");
        // The parser decodes the escapes, so the rule still matches the real path.
        assert!(allows_write(&text, Path::new("/tmp/a\"b/c\\d/x")).unwrap());
    }

    #[test]
    fn dot_segments_are_collapsed_before_rendering() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/opt/a/./b/../c//", "/opt/data");
        let text = text_of(&spec);
        assert!(text.contains("(subpath \"/opt/a/c\")"), "{text}");
        assert!(allows_write(&text, Path::new("/opt/a/c/x")).unwrap());
        assert!(!allows_write(&text, Path::new("/opt/a/b/x")).unwrap());
    }

    #[test]
    fn a_control_character_in_a_path_is_refused() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/tmp/a\nb", "/tmp/data");
        let err = generate_profile(&spec).err().expect("must refuse").to_string();
        assert!(err.contains("control character"), "{err}");
    }

    // ------------------------------------------------------- bad spec inputs ---

    #[test]
    fn an_empty_workspace_is_an_error_not_a_dangerous_profile() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "", "/tmp/data");
        let err = generate_profile(&spec).err().expect("must refuse").to_string();
        assert!(err.contains("workspace is empty"), "{err}");
        let spec = ProfileSpec::new(Tier::ReadOnly, "", "/tmp/data");
        assert!(generate_profile(&spec).is_err(), "read-only still needs a real workspace");
    }

    #[test]
    fn an_empty_data_dir_is_an_error() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/tmp/repo", "");
        let err = generate_profile(&spec).err().expect("must refuse").to_string();
        assert!(err.contains("data dir is empty"), "{err}");
    }

    #[test]
    fn a_relative_or_root_workspace_is_refused() {
        for bad in ["repo", "/", "/tmp/.."] {
            let spec = ProfileSpec::new(Tier::WorkspaceWrite, bad, "/tmp/data");
            assert!(generate_profile(&spec).is_err(), "{bad} must be refused");
        }
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/tmp/repo", "/");
        assert!(generate_profile(&spec).is_err(), "a data dir of / would deny everything");
    }

    #[test]
    fn a_workspace_inside_the_data_dir_is_refused() {
        let spec = ProfileSpec::new(Tier::WorkspaceWrite, "/tmp/data/repo", "/tmp/data");
        let err = generate_profile(&spec).err().expect("must refuse").to_string();
        assert!(err.contains("inside the data dir"), "{err}");
    }

    #[test]
    fn a_scratch_root_of_slash_is_refused() {
        let spec = spec(Tier::WorkspaceWrite).with_scratch(vec![PathBuf::from("/")]);
        let err = generate_profile(&spec).err().expect("must refuse").to_string();
        assert!(err.contains("scratch root"), "{err}");
    }

    // ----------------------------------------------------------- validate() ---

    #[test]
    fn validate_accepts_the_generated_profiles() {
        for tier in [Tier::ReadOnly, Tier::WorkspaceWrite] {
            for open in [false, true] {
                let text = text_of(&spec(tier).with_network_outbound(open));
                validate_profile(&text).unwrap_or_else(|e| panic!("{tier:?}/{open}: {e}"));
            }
        }
    }

    #[test]
    fn validate_rejects_a_profile_without_default_deny() {
        let err = validate_profile("(allow file-read*)\n")
            .err()
            .expect("must reject")
            .to_string();
        assert!(err.contains("deny default"), "{err}");
    }

    #[test]
    fn validate_rejects_allow_default() {
        for text in [
            "(deny default)\n(allow default)\n",
            "(version 1)\n(deny default)\n(allow default (subpath \"/tmp\"))\n",
        ] {
            let err = validate_profile(text).err().unwrap_or_else(|| panic!("{text}")).to_string();
            assert!(err.contains("allow default"), "{err}");
        }
    }

    #[test]
    fn validate_rejects_unbalanced_parentheses() {
        for text in [
            "(deny default)\n(allow file-read*\n",
            "(deny default))\n",
            "(deny default)\n(allow file-read* (subpath \"/tmp\")",
        ] {
            let err = validate_profile(text).err().unwrap_or_else(|| panic!("{text}")).to_string();
            assert!(err.contains("unbalanced parentheses"), "{text}: {err}");
        }
    }

    #[test]
    fn validate_rejects_an_unterminated_string() {
        let text = "(deny default)\n(allow file-read* (subpath \"/tmp))\n";
        let err = validate_profile(text).err().expect("must reject").to_string();
        assert!(err.contains("unterminated string"), "{err}");
    }

    #[test]
    fn validate_rejects_an_empty_profile() {
        let err = validate_profile("  ; only a comment\n")
            .err()
            .expect("must reject")
            .to_string();
        assert!(err.contains("no rules"), "{err}");
    }

    #[test]
    fn validate_rejects_a_blanket_write_allow() {
        let text = "(deny default)\n(allow file-write*)\n";
        let err = validate_profile(text).err().expect("must reject").to_string();
        assert!(err.contains("no path filter"), "{err}");
    }

    #[test]
    fn validate_rejects_a_write_allow_on_the_filesystem_root() {
        for text in [
            "(deny default)\n(allow file-write* (subpath \"/\"))\n",
            "(deny default)\n(allow file-write* (literal \"/\"))\n",
        ] {
            let err = validate_profile(text).err().unwrap_or_else(|| panic!("{text}")).to_string();
            assert!(err.contains("filesystem root"), "{err}");
        }
    }

    #[test]
    fn validate_rejects_an_unknown_top_level_form() {
        let text = "(deny default)\n(sandbox-exec-please \"x\")\n";
        let err = validate_profile(text).err().expect("must reject").to_string();
        assert!(err.contains("unsupported top-level form"), "{err}");
    }

    #[test]
    fn validate_denials_needs_an_explicit_rule_not_just_the_default() {
        // Denied only by (deny default): no rule names the path, so the next
        // (allow file-read*) would silently open it.
        let text = "(deny default)\n(deny file-read* (subpath \"/tmp/other\"))\n\
                    (deny file-write* (subpath \"/tmp/other\"))\n";
        let err = validate_denials(&text, &[Path::new("/tmp/data")])
            .err()
            .expect("must reject");
        let message = err.to_string();
        assert!(message.contains("no read deny rule"), "{message}");
        assert!(message.contains("/tmp/data"), "{message}");
    }

    #[test]
    fn validate_denials_catches_a_deny_that_a_later_allow_undoes() {
        let text = "(deny default)\n(deny file-read* (subpath \"/tmp/data\"))\n\
                    (allow file-read* (subpath \"/tmp\"))\n";
        let err = validate_denials(&text, &[Path::new("/tmp/data")])
            .err()
            .expect("must reject");
        assert!(err.to_string().contains("allows read access to /tmp/data"), "{err}");
    }

    // --------------------------------------------------------------- tilde ---

    #[test]
    fn tilde_expands_against_the_supplied_home() {
        let home = Path::new("/tmp/fake-home");
        assert_eq!(
            expand_tilde("~/proj", home).unwrap(),
            PathBuf::from("/tmp/fake-home/proj")
        );
        assert_eq!(expand_tilde("~", home).unwrap(), PathBuf::from("/tmp/fake-home"));
        assert_eq!(
            expand_tilde("  /abs/path ", home).unwrap(),
            PathBuf::from("/abs/path")
        );
    }

    #[test]
    fn tilde_user_form_is_refused() {
        let err = expand_tilde("~someone/proj", Path::new("/tmp/h"))
            .err()
            .expect("must refuse");
        assert!(err.to_string().contains("~user"), "{err}");
        let err = expand_tilde("", Path::new("/tmp/h")).err().expect("must refuse");
        assert!(err.to_string().contains("empty path"), "{err}");
    }

    #[test]
    fn an_expanded_config_path_can_feed_a_spec_directly() {
        let home = Path::new("/tmp/fake-home");
        let workspace = expand_tilde("~/repo", home).unwrap();
        let data = expand_tilde("~/.close-code", home).unwrap();
        let text = text_of(&ProfileSpec::new(Tier::WorkspaceWrite, workspace, data));
        assert!(allows_write(&text, Path::new("/tmp/fake-home/repo/x")).unwrap());
        assert!(!allows_write(&text, Path::new("/tmp/fake-home/.close-code/close.db")).unwrap());
    }

    // ---------------------------------------------------------------- argv ---

    #[test]
    fn command_argv_wraps_the_program_for_pexec() {
        let args = vec!["-c".to_string(), "pwd".to_string()];
        let argv = command_argv(Path::new("/tmp/profile.sb"), TEST_SHELL, &args);
        assert_eq!(
            argv,
            vec![
                "/usr/bin/sandbox-exec".to_string(),
                "-f".to_string(),
                "/tmp/profile.sb".to_string(),
                "--".to_string(),
                TEST_SHELL.to_string(),
                "-c".to_string(),
                "pwd".to_string(),
            ]
        );
    }

    #[test]
    fn command_argv_keeps_arguments_verbatim() {
        let args = vec!["my file.txt".to_string(), "a;b".to_string(), "$HOME".to_string()];
        let argv = command_argv(Path::new("/tmp/p.sb"), "/bin/echo", &args);
        assert_eq!(&argv[5..], &args[..], "argv entries must not be quoted or re-split");
        let argv = command_argv(Path::new("/tmp/a b/p.sb"), "/bin/echo", &[]);
        assert_eq!(argv[2], "/tmp/a b/p.sb");
    }

    #[test]
    fn direct_argv_is_the_unconfined_form() {
        let args = vec!["status".to_string()];
        assert_eq!(
            direct_argv("git", &args),
            vec!["git".to_string(), "status".to_string()]
        );
        assert_eq!(direct_argv("true", &[]), vec!["true".to_string()]);
    }

    // ---------------------------------------------------------------- tier ---

    #[test]
    fn tier_parses_the_config_spellings_and_confines_by_default() {
        assert_eq!(Tier::parse("read-only"), Tier::ReadOnly);
        assert_eq!(Tier::parse("workspace-write"), Tier::WorkspaceWrite);
        assert_eq!(Tier::parse("danger-full-access"), Tier::DangerFullAccess);
        assert_eq!(
            Tier::parse("typo"),
            Tier::WorkspaceWrite,
            "a typo must not disable the profile"
        );
        assert!(Tier::ReadOnly.is_confined());
        assert!(Tier::WorkspaceWrite.is_confined());
        assert!(!Tier::DangerFullAccess.is_confined());
        assert_eq!(Tier::parse("readonly").as_str(), "read-only");
    }
}

// Portable shell for fixtures: the pair keeps every target compiling, which is
// what platform-audit.py requires (a bare cfg! is a hard failure).
#[cfg(unix)]
const TEST_SHELL: &str = "/bin/sh";
#[cfg(not(unix))]
const TEST_SHELL: &str = "cmd";
