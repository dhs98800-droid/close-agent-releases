//! Remote / SSH sandbox provider (reference packages/ssh/sandbox-ssh parity).
//!
//! The remote side runs the same provider chain on the SSH host and returns
//! the wrapped argv plus its enforcement facts as strict JSON. The local
//! provider never invents enforcement: any transport failure, malformed
//! response, or unknown field fails closed with SANDBOX_UNAVAILABLE.
//!
//! Protocol (one JSON object on stdin -> one JSON object on stdout):
//!
//!   request : {"argv":[...],"policy":{"mode":"workspace-write","workspace_root":"/srv/app",...}}
//!   success : {"argv":[...],"enforcement":"full|partial","denial_signatures":[...],
//!              "runner_failure_rules":[...],"backend":{"runner":"...","enforcement":"..."}|null}
//!   failure : {"error":{"code":"SANDBOX_UNAVAILABLE|SANDBOX_PREPARATION_FAILED|...","message":"..."}}
//!
//! The field names and strictness mirror reference sandbox-ssh/src/index.ts:7-8:
//! Every runner rule must carry non-empty fatal signatures; argv must be
//! non-empty; no unknown fields are accepted.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::sandbox::{Policy, SandboxMode};
use crate::sandbox_policy::ExecutionPolicy;
use crate::sandbox_provider::{
    BackendDescription, ConfinedArgv, Enforcement, RunnerFailureMatch, RunnerFailureRule,
    RunnerKind, SandboxError,
};

/// One confinement request sent to the remote host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SshSandboxRequest {
    pub argv: Vec<String>,
    pub policy: ExecutionPolicy,
}

/// Backend description as it travels on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WireBackend {
    pub runner: String,
    pub enforcement: String,
}

/// One runner-failure rule as it travels on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WireFailureRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_exit_codes: Option<Vec<i32>>,
    pub fatal_signatures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub informational_lines: Option<Vec<String>>,
}

/// The strict success response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SshConfinedFacts {
    pub argv: Vec<String>,
    pub enforcement: String,
    pub denial_signatures: Vec<String>,
    pub runner_failure_rules: Vec<WireFailureRule>,
    pub backend: Option<WireBackend>,
}

/// The error response shape.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SshErrorEnvelope {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WireErrorResponse {
    error: SshErrorEnvelope,
}

/// The parsed, validated remote facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFacts {
    pub argv: Vec<String>,
    pub enforcement: Enforcement,
    pub denial_signatures: Vec<String>,
    pub runner_failure_rules: Vec<RunnerFailureRule>,
    pub backend: Option<BackendDescription>,
}

/// Parse and strictly validate one remote response JSON document.
pub fn parse_response(body: &str) -> Result<ValidatedFacts, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("remote sandbox returned an empty response".into());
    }
    let value: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("remote sandbox response is not JSON: {e}"))?;
    if value.get("error").is_some() {
        let env: WireErrorResponse = serde_json::from_value(value)
            .map_err(|e| format!("remote sandbox error envelope malformed: {e}"))?;
        return Err(format!("{}: {}", env.error.code, env.error.message));
    }
    let facts: SshConfinedFacts = serde_json::from_value(value)
        .map_err(|e| format!("remote sandbox facts malformed: {e}"))?;
    validate_facts(facts)
}

fn validate_facts(facts: SshConfinedFacts) -> Result<ValidatedFacts, String> {
    if facts.argv.is_empty() || facts.argv.iter().any(|a| a.is_empty() && a.is_empty()) && facts.argv[0].is_empty() {
        return Err("remote sandbox facts argv must be non-empty".into());
    }
    let enforcement = Enforcement::parse(&facts.enforcement)
        .ok_or_else(|| format!("remote sandbox enforcement is unknown: {}", facts.enforcement))?;
    let backend = match facts.backend {
        None => None,
        Some(w) => {
            let runner = RunnerKind::parse(&w.runner)
                .ok_or_else(|| format!("remote sandbox runner is unknown: {}", w.runner))?;
            let enf = Enforcement::parse(&w.enforcement)
                .ok_or_else(|| format!("remote sandbox backend enforcement is unknown: {}", w.enforcement))?;
            Some(BackendDescription { runner, enforcement: enf })
        }
    };
    let mut rules = Vec::new();
    for rule in facts.runner_failure_rules {
        if rule.fatal_signatures.is_empty() || rule.fatal_signatures.iter().any(|s| s.trim().is_empty()) {
            return Err("remote sandbox runnerFailureRules need non-empty fatalSignatures".into());
        }
        rules.push(RunnerFailureRule {
            allowed_exit_codes: rule.allowed_exit_codes,
            fatal_signatures: rule.fatal_signatures,
            informational_lines: rule.informational_lines.unwrap_or_default(),
        });
    }
    Ok(ValidatedFacts {
        argv: facts.argv,
        enforcement,
        denial_signatures: facts.denial_signatures,
        runner_failure_rules: rules,
        backend,
    })
}

/// A remote transport. Implementations speak the request/response protocol
/// above; the production one runs `ssh`, tests inject fakes.
pub trait SshSandboxTransport: Send + Sync {
    fn call(&self, host: &str, request_json: &str) -> Result<String, String>;
}

/// Production transport: OpenSSH with BatchMode, request JSON on stdin, and a
/// fixed remote helper command. CLOSE_SSH_BIN overrides the ssh executable
/// (tests / non-standard installs); CLOSE_SSH_REMOTE_COMMAND overrides the
/// remote helper command.
pub struct OpenSshTransport {
    pub extra_args: Vec<String>,
}

impl Default for OpenSshTransport {
    fn default() -> Self {
        Self { extra_args: Vec::new() }
    }
}

impl SshSandboxTransport for OpenSshTransport {
    fn call(&self, host: &str, request_json: &str) -> Result<String, String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let bin = std::env::var("CLOSE_SSH_BIN").unwrap_or_else(|_| "ssh".to_string());
        let remote = std::env::var("CLOSE_SSH_REMOTE_COMMAND")
            .unwrap_or_else(|_| "close sandbox __remote-sandbox".to_string());
        let mut cmd = Command::new(&bin);
        cmd.arg("-o").arg("BatchMode=yes")
            .arg("-o").arg("ConnectTimeout=10")
            .arg("-o").arg("ServerAliveInterval=15");
        for extra in &self.extra_args {
            cmd.arg(extra);
        }
        cmd.arg(host).arg(&remote);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start ssh ({bin}): {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(request_json.as_bytes())
                .map_err(|e| format!("cannot send request to ssh stdin: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("ssh wait failed: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let detail = stderr.trim();
            return Err(format!(
                "ssh {} exited with {:?}{}",
                host,
                out.status.code(),
                if detail.is_empty() { String::new() } else { format!(": {detail}") }
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
}

/// Remote-side handler: parse the request, confine locally with the same host
/// provider chain, and return the strict facts/error JSON. Never panics and
/// never runs a command: the caller spawns the returned argv on this host.
pub fn remote_handler_response(request_json: &str) -> String {
    let request: SshSandboxRequest = match serde_json::from_str(request_json.trim()) {
        Ok(r) => r,
        Err(e) => {
            return error_json(
                "SANDBOX_UNAVAILABLE",
                &format!("invalid remote sandbox request: {e}"),
            )
        }
    };
    if request.argv.is_empty() || request.argv[0].is_empty() {
        return error_json("SANDBOX_UNAVAILABLE", "remote sandbox request argv must be non-empty");
    }
    if request.policy.mode == SandboxMode::Danger {
        return error_json(
            "SANDBOX_UNAVAILABLE",
            "danger-full-access bypasses confinement and is never sent to the sandbox provider",
        );
    }
    if !crate::sandbox_policy::is_execution_world_path(&request.policy.workspace_root) {
        return error_json(
            "SANDBOX_INVALID_ROOT",
            "remote sandbox workspace root must be an absolute execution-world path",
        );
    }
    let policy = request.policy.to_policy();
    match crate::sandbox_provider::confine_argv(&request.argv, &policy) {
        Ok(confined) => {
            let backend = crate::sandbox_provider::describe_backend().map(|d| WireBackend {
                runner: d.runner.as_str().to_string(),
                enforcement: d.enforcement.as_str().to_string(),
            });
            let facts = SshConfinedFacts {
                argv: confined.argv,
                enforcement: confined.enforcement.as_str().to_string(),
                denial_signatures: confined.denial_signatures,
                runner_failure_rules: confined
                    .runner_failure_rules
                    .into_iter()
                    .map(|r| WireFailureRule {
                        allowed_exit_codes: r.allowed_exit_codes,
                        fatal_signatures: r.fatal_signatures,
                        informational_lines: if r.informational_lines.is_empty() {
                            None
                        } else {
                            Some(r.informational_lines)
                        },
                    })
                    .collect(),
                backend,
            };
            serde_json::to_string(&facts).unwrap_or_else(|e| {
                error_json("SANDBOX_PREPARATION_FAILED", &format!("cannot encode facts: {e}"))
            })
        }
        Err(err) => error_json(err.code(), &err.to_string()),
    }
}

fn error_json(code: &str, message: &str) -> String {
    serde_json::to_string(&WireErrorResponse {
        error: SshErrorEnvelope { code: code.to_string(), message: message.to_string() },
    })
    .unwrap_or_else(|_| format!("{{\"error\":{{\"code\":\"{code}\",\"message\":\"encode failed\"}}}}"))
}

/// The local SSH-facing provider. Confinement is resolved on the SSH host;
/// the returned argv is spawned there through the paired remote subprocess.
pub struct SshSandboxProvider<T: SshSandboxTransport> {
    transport: T,
    host: String,
    description: Mutex<Option<BackendDescription>>,
}

impl<T: SshSandboxTransport> SshSandboxProvider<T> {
    pub fn new(transport: T, host: impl Into<String>) -> Self {
        Self {
            transport,
            host: host.into(),
            description: Mutex::new(None),
        }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Request confinement on the SSH host. Any transport failure, malformed
    /// response, or refused remote runner fails closed as
    /// SANDBOX_UNAVAILABLE — never an unconfined remote run.
    pub fn confine(&self, argv: &[String], policy: &Policy) -> Result<ConfinedArgv, SandboxError> {
        if policy.mode() == SandboxMode::Danger {
            return Err(SandboxError::PreparationFailed {
                detail: "danger-full-access bypasses confinement and never reaches the sandbox provider"
                    .into(),
            });
        }
        let wire_policy = ExecutionPolicy {
            mode: policy.mode(),
            workspace_root: policy.workspace().to_string_lossy().to_string(),
            additional_writable_roots: if policy.additional_writable_roots().is_empty() {
                None
            } else {
                Some(
                    policy
                        .additional_writable_roots()
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect(),
                )
            },
            session_id: policy.session_id().map(str::to_string),
        };
        let request = SshSandboxRequest { argv: argv.to_vec(), policy: wire_policy };
        let body = serde_json::to_string(&request).map_err(|e| SandboxError::PreparationFailed {
            detail: format!("cannot encode remote sandbox request: {e}"),
        })?;
        let response = self
            .transport
            .call(&self.host, &body)
            .map_err(|detail| SandboxError::Unavailable { mode: policy.mode(), detail: Some(detail) })?;
        let facts = parse_response(&response).map_err(|detail| SandboxError::Unavailable {
            mode: policy.mode(),
            detail: Some(detail),
        })?;
        if let Some(backend) = facts.backend {
            *self.description.lock().unwrap_or_else(|e| e.into_inner()) = Some(backend);
        }
        let runner = facts
            .backend
            .map(|b| b.runner)
            .unwrap_or(RunnerKind::Configured);
        Ok(ConfinedArgv {
            argv: facts.argv,
            runner,
            enforcement: facts.enforcement,
            denial_signatures: facts.denial_signatures,
            runner_failure_rules: facts.runner_failure_rules,
            landlock: None,
        })
    }

    /// Report the backend observed by the latest successful confinement.
    pub fn describe(&self) -> Option<BackendDescription> {
        *self.description.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Shell-quote one argv word with single quotes (POSIX sh safe).
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@%".contains(c))
    {
        return word.to_string();
    }
    let mut out = String::from("'");
    for c in word.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Build the remote shell command string that execs a confined argv on the
/// SSH host (each word quoted; no word re-interpreted by the local shell).
pub fn remote_shell_command(argv: &[String]) -> String {
    argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
}

/// Build the local ssh invocation that runs one remote command string.
pub fn ssh_command_argv(host: &str, remote_command: &str) -> Vec<String> {
    let bin = std::env::var("CLOSE_SSH_BIN").unwrap_or_else(|_| "ssh".to_string());
    vec![
        bin,
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        host.to_string(),
        remote_command.to_string(),
    ]
}

/// One remote confined execution's facts + attribution helper.
pub fn attribute_remote_run(
    exit_code: Option<i32>,
    stderr: &str,
    confined: &ConfinedArgv,
) -> crate::sandbox_provider::RunAttribution {
    crate::sandbox_provider::attribute_run(exit_code, stderr, confined)
}

/// Convenience: classify a runner failure from the facts alone (tests/CLI).
pub fn remote_runner_failure(
    exit_code: Option<i32>,
    stderr: &str,
    confined: &ConfinedArgv,
) -> Option<RunnerFailureMatch> {
    crate::sandbox_provider::classify_runner_failure(
        exit_code,
        stderr,
        &confined.runner_failure_rules,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTransport {
        response: Result<String, String>,
        seen: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        fn ok(request: &SshSandboxRequest) -> Self {
            let facts = SshConfinedFacts {
                argv: vec!["bwrap".into(), "--".into(), "echo".into(), "hi".into()],
                enforcement: "full".into(),
                denial_signatures: vec!["read-only file system".into()],
                runner_failure_rules: vec![WireFailureRule {
                    allowed_exit_codes: None,
                    fatal_signatures: vec!["bwrap: ".into()],
                    informational_lines: None,
                }],
                backend: Some(WireBackend { runner: "bwrap".into(), enforcement: "full".into() }),
            };
            let _ = request;
            Self { response: Ok(serde_json::to_string(&facts).unwrap()), seen: Mutex::new(Vec::new()) }
        }
        fn failing(detail: &str) -> Self {
            Self { response: Err(detail.to_string()), seen: Mutex::new(Vec::new()) }
        }
        fn body(body: &str) -> Self {
            Self { response: Ok(body.to_string()), seen: Mutex::new(Vec::new()) }
        }
    }

    impl SshSandboxTransport for FakeTransport {
        fn call(&self, host: &str, request_json: &str) -> Result<String, String> {
            self.seen
                .lock()
                .unwrap()
                .push(format!("{host}::{request_json}"));
            self.response.clone()
        }
    }

    fn policy() -> (tempfile::TempDir, Policy) {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let mut p = Policy::new(SandboxMode::Workspace, &ws);
        p = p.with_session_id("sess-1".to_string());
        (dir, p)
    }

    #[test]
    fn remote_handler_round_trips_local_facts_with_no_unknown_fields() {
        let (dir, policy) = policy();
        let request = SshSandboxRequest {
            argv: vec!["echo".into(), "hi".into()],
            policy: ExecutionPolicy {
                mode: SandboxMode::Workspace,
                workspace_root: policy.workspace().to_string_lossy().to_string(),
                additional_writable_roots: None,
                session_id: None,
            },
        };
        let json = serde_json::to_string(&request).unwrap();
        let _ = dir;
        let body = remote_handler_response(&json);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        if let Some(err) = parsed.get("error") {
            // A host with no usable backend must fail closed, never return argv.
            assert_eq!(err["code"], "SANDBOX_UNAVAILABLE", "{body}");
        } else {
            let facts: ValidatedFacts = parse_response(&body).expect("valid facts");
            assert!(!facts.argv.is_empty());
            assert!(facts.enforcement == Enforcement::Full || facts.enforcement == Enforcement::Partial);
            assert_eq!(facts.argv.last().unwrap(), "hi");
            // backend carries the local host identity
            if let Some(backend) = facts.backend {
                assert_eq!(backend.enforcement, facts.enforcement);
            }
        }
    }

    #[test]
    fn remote_handler_rejects_danger_and_invalid_requests() {
        let (dir, _policy) = policy();
        let danger = SshSandboxRequest {
            argv: vec!["sh".into()],
            policy: ExecutionPolicy {
                mode: SandboxMode::Danger,
                workspace_root: dir.path().to_string_lossy().to_string(),
                additional_writable_roots: None,
                session_id: None,
            },
        };
        let body = remote_handler_response(&serde_json::to_string(&danger).unwrap());
        let parsed: WireErrorResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.error.code, "SANDBOX_UNAVAILABLE");
        assert!(parsed.error.message.contains("danger-full-access"));
        let bad = remote_handler_response("{not json");
        assert!(bad.contains("invalid remote sandbox request"));
        let empty = remote_handler_response("{\"argv\":[],\"policy\":{\"mode\":\"workspace-write\",\"workspace_root\":\"/tmp\"}}");
        assert!(empty.contains("non-empty"));
        let relative = remote_handler_response("{\"argv\":[\"sh\"],\"policy\":{\"mode\":\"workspace-write\",\"workspace_root\":\"rel\"}}");
        assert!(relative.contains("SANDBOX_INVALID_ROOT"));
    }

    #[test]
    fn strict_response_parser_rejects_malformed_facts() {
        assert!(parse_response("").unwrap_err().contains("empty"));
        assert!(parse_response("not json").unwrap_err().contains("not JSON"));
        // unknown field
        let unknown = serde_json::json!({
            "argv": ["x"], "enforcement": "full", "denial_signatures": [],
            "runner_failure_rules": [], "backend": null, "extra": 1
        });
        assert!(parse_response(&unknown.to_string()).unwrap_err().contains("unknown field"));
        // empty argv
        let empty_argv = serde_json::json!({
            "argv": [], "enforcement": "full", "denial_signatures": [],
            "runner_failure_rules": [], "backend": null
        });
        assert!(parse_response(&empty_argv.to_string()).unwrap_err().contains("argv"));
        // unknown enforcement
        let bad_enf = serde_json::json!({
            "argv": ["x"], "enforcement": "mostly", "denial_signatures": [],
            "runner_failure_rules": [], "backend": null
        });
        assert!(parse_response(&bad_enf.to_string()).unwrap_err().contains("enforcement"));
        // unknown runner
        let bad_runner = serde_json::json!({
            "argv": ["x"], "enforcement": "full", "denial_signatures": [],
            "runner_failure_rules": [], "backend": {"runner": "magic", "enforcement": "full"}
        });
        assert!(parse_response(&bad_runner.to_string()).unwrap_err().contains("runner"));
        // empty fatal signature
        let empty_sig = serde_json::json!({
            "argv": ["x"], "enforcement": "full", "denial_signatures": [],
            "runner_failure_rules": [{"allowed_exit_codes": [1], "fatal_signatures": []}],
            "backend": null
        });
        assert!(parse_response(&empty_sig.to_string()).unwrap_err().contains("fatalSignatures"));
        // error envelope
        assert_eq!(
            parse_response("{\"error\":{\"code\":\"SANDBOX_UNAVAILABLE\",\"message\":\"boom\"}}").unwrap_err(),
            "SANDBOX_UNAVAILABLE: boom"
        );
    }

    #[test]
    fn provider_confines_through_transport_and_describes_backend() {
        let (_dir, policy) = policy();
        let provider = SshSandboxProvider::new(FakeTransport::ok(&SshSandboxRequest {
            argv: vec![],
            policy: ExecutionPolicy { mode: SandboxMode::Workspace, workspace_root: "/".into(), additional_writable_roots: None, session_id: None },
        }), "build-box");
        assert_eq!(provider.describe(), None);
        let confined = provider.confine(&["echo".into(), "hi".into()], &policy).expect("remote facts");
        assert_eq!(confined.argv[0], "bwrap");
        assert_eq!(confined.enforcement, Enforcement::Full);
        assert_eq!(confined.runner, RunnerKind::Bwrap);
        assert_eq!(provider.describe().unwrap().runner, RunnerKind::Bwrap);
        // request carried the per-call policy + session identity
        let seen = provider.transport.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].starts_with("build-box::"), "{seen:?}");
        assert!(seen[0].contains("\"session_id\":\"sess-1\""));
        assert!(seen[0].contains("\"workspace_root\""));
    }

    #[test]
    fn transport_failure_fails_closed() {
        let (_dir, policy) = policy();
        let provider = SshSandboxProvider::new(FakeTransport::failing("connection refused"), "box");
        let err = provider.confine(&["sh".into()], &policy).unwrap_err();
        assert_eq!(err.code(), "SANDBOX_UNAVAILABLE");
        assert!(err.to_string().contains("connection refused"), "{err}");
        assert!(provider.describe().is_none(), "no backend may be reported after failure");
    }

    #[test]
    fn malformed_remote_response_fails_closed() {
        let (_dir, policy) = policy();
        for body in ["", "{}", "not-json", "{\"argv\":[]}"] {
            let provider = SshSandboxProvider::new(FakeTransport::body(body), "box");
            let err = provider.confine(&["sh".into()], &policy).unwrap_err();
            assert_eq!(err.code(), "SANDBOX_UNAVAILABLE", "body={body}");
        }
    }

    #[test]
    fn danger_policy_never_reaches_the_transport() {
        let (_dir, policy) = policy();
        let danger = Policy::new(SandboxMode::Danger, policy.workspace());
        let provider = SshSandboxProvider::new(FakeTransport::failing("must not be called"), "box");
        let err = provider.confine(&["sh".into()], &danger).unwrap_err();
        assert_eq!(err.code(), "SANDBOX_PREPARATION_FAILED");
        assert!(provider.transport.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn remote_attribution_uses_the_remote_backend_dialect() {
        let (_dir, policy) = policy();
        let provider = SshSandboxProvider::new(FakeTransport::ok(&SshSandboxRequest {
            argv: vec![],
            policy: ExecutionPolicy { mode: SandboxMode::Workspace, workspace_root: "/".into(), additional_writable_roots: None, session_id: None },
        }), "box");
        let confined = provider.confine(&["touch".into()], &policy).unwrap();
        let denied = attribute_remote_run(Some(1), "touch: Read-only file system", &confined);
        assert!(matches!(denied, crate::sandbox_provider::RunAttribution::Denied { .. }));
        let runner = remote_runner_failure(Some(1), "bwrap: Can't create namespace", &confined);
        assert_eq!(runner.unwrap().detail, "bwrap: Can't create namespace");
    }

    #[test]
    fn shell_quoting_is_posix_safe() {
        assert_eq!(shell_quote("simple"), "simple");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
        let cmd = remote_shell_command(&["sh".into(), "-c".into(), "echo hi".into()]);
        assert_eq!(cmd, "sh -c 'echo hi'");
    }

    #[test]
    fn ssh_command_argv_is_batch_mode_and_quotes_nothing_locally() {
        let argv = ssh_command_argv("build-box", "sh -c 'echo hi'");
        assert_eq!(argv[0], std::env::var("CLOSE_SSH_BIN").unwrap_or_else(|_| "ssh".into()));
        assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert_eq!(argv[argv.len() - 2], "build-box");
        assert_eq!(argv[argv.len() - 1], "sh -c 'echo hi'");
    }
}
