//! Sandbox escalation vocabulary and choreography (reference
//! packages/sandbox/sandbox/src/escalation.ts parity).
//!
//! One home keeps the widening ladder, argument-pairing validation, the
//! model-facing denial/hint markers, and the ordered fail-closed approval
//! sequence so every enforcing tool family behaves identically.

use crate::sandbox::{canonical_mode_name, SandboxMode};

pub const SANDBOX_ESCALATION_ERROR_CODES: &[&str] = &[
    "SANDBOX_ESCALATION_INVALID_ARGUMENT",
    "SANDBOX_ESCALATION_UNAVAILABLE",
    "SANDBOX_ESCALATION_REJECTED",
    "SANDBOX_ESCALATION_CANCELLED",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscalationError {
    InvalidArgument(String),
    Unavailable(String),
    Rejected(String),
    Cancelled(String),
}

impl EscalationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "SANDBOX_ESCALATION_INVALID_ARGUMENT",
            Self::Unavailable(_) => "SANDBOX_ESCALATION_UNAVAILABLE",
            Self::Rejected(_) => "SANDBOX_ESCALATION_REJECTED",
            Self::Cancelled(_) => "SANDBOX_ESCALATION_CANCELLED",
        }
    }
}

impl std::fmt::Display for EscalationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgument(m)
            | Self::Unavailable(m)
            | Self::Rejected(m)
            | Self::Cancelled(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for EscalationError {}

/// The strictly-wider table: what a call whose effective mode is the key may
/// escalate TO. Checked at EXECUTION, never baked into a tool schema.
pub fn wider_modes(mode: SandboxMode) -> &'static [SandboxMode] {
    match mode {
        SandboxMode::ReadOnly => &[SandboxMode::Workspace, SandboxMode::Danger],
        SandboxMode::Workspace => &[SandboxMode::Danger],
        SandboxMode::Danger => &[],
    }
}

/// The closed escalation-target vocabulary (read-only is the floor; nothing
/// escalates to it).
pub fn escalation_targets() -> Vec<&'static str> {
    vec![canonical_mode_name(SandboxMode::Workspace), canonical_mode_name(SandboxMode::Danger)]
}

/// Validate the escalation argument pairing a tool schema cannot express:
/// sandbox_permissions and justification travel together and the justification
/// must be a non-blank sentence.
pub fn validate_escalation_args(
    sandbox_permissions: Option<&str>,
    justification: Option<&str>,
) -> Result<(), EscalationError> {
    if sandbox_permissions.is_some() && justification.is_none() {
        return Err(EscalationError::InvalidArgument(
            "invalid escalation: sandbox_permissions requires a justification".into(),
        ));
    }
    // A justification WITHOUT an escalation request is harmless metadata: the
    // model often explains why it runs a command while staying inside the
    // current sandbox. Rejecting it burned four attempts in a row on Linux
    // (observed in the sandbox: "invalid escalation: justification is only
    // valid together with sandbox_permissions"). Only an escalation without a
    // reason is an error, because the approval card needs one.
    if sandbox_permissions.is_none() {
        return Ok(());
    }
    if let Some(j) = justification {
        if j.trim().is_empty() {
            return Err(EscalationError::InvalidArgument(
                "invalid justification: expected a non-empty sentence".into(),
            ));
        }
    }
    Ok(())
}

/// The model-facing denial marker, identical across enforcing tool families.
pub fn sandbox_denial_marker(mode: SandboxMode) -> String {
    format!(
        "[sandbox: file access denied under {} mode]",
        canonical_mode_name(mode)
    )
}

/// The same-turn escalation hint riding a denial.
pub fn escalation_hint_marker(subject: &str) -> String {
    format!(
        "[sandbox: escalation available — retry this exact {subject} once with sandbox_permissions (the narrowest wider mode that suffices) + justification; the approval prompt asks the user]"
    )
}

/// The model-facing sandbox_permissions parameter description.
pub fn sandbox_permissions_description(subject: &str) -> String {
    format!(
        "The narrowest wider sandbox mode for a one-shot retry of the exact {subject} the sandbox just denied; the retry asks the user for approval."
    )
}

/// The closed outcome vocabulary of one escalation ask (structurally the same
/// as the approval seam's outcome).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationOutcome {
    AllowedOnce,
    Rejected,
    Cancelled,
    Unavailable,
}

impl EscalationOutcome {
    /// Map Close's approval decision onto the closed escalation outcomes:
    /// timeout never grants (it becomes rejected-like), approve grants once.
    pub fn from_decision(decision: crate::approval::Decision) -> Self {
        match decision {
            crate::approval::Decision::Approve => Self::AllowedOnce,
            crate::approval::Decision::Deny | crate::approval::Decision::Timeout => {
                Self::Rejected
            }
            crate::approval::Decision::Cancelled => Self::Cancelled,
            crate::approval::Decision::Unavailable => Self::Unavailable,
        }
    }
}

/// The execution host an escalated call runs on, as the approval prompt names
/// it (remote/SSH calls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationHost {
    pub name: String,
    pub directory: String,
}

/// One escalation request, as approve_escalation judges it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationRequest {
    pub requested_mode: String,
    pub justification: String,
    pub effective_mode: SandboxMode,
    pub subject: String,
    pub host: Option<EscalationHost>,
}

/// The audit reason shown to the user and written to approval/asked.
pub fn escalation_reason(request: &EscalationRequest, target: SandboxMode) -> String {
    let mode = canonical_mode_name(target);
    match &request.host {
        None => format!("escalate sandbox to {mode}: {}", request.justification),
        Some(host) => format!(
            "escalate sandbox to {mode} on {} in {}: {}",
            host.name, host.directory, request.justification
        ),
    }
}

/// Resolve a sandbox permission request before execution. The sandbox never
/// narrows a call: a target at or below the effective mode is a no-op that
/// returns the effective mode without approval. A strictly wider mode requires
/// approval and applies only to this call.
pub fn approve_escalation<F>(
    request: &EscalationRequest,
    ask: Option<F>,
) -> Result<SandboxMode, EscalationError>
where
    F: FnOnce(&str, &EscalationRequest) -> EscalationOutcome,
{
    let requested = SandboxMode::parse(&request.requested_mode);
    // Reject values that do NOT name a real mode spelling (parse is
    // deliberately lenient for config; escalation is not).
    let known = matches!(
        request.requested_mode.trim().to_ascii_lowercase().as_str(),
        "read-only" | "workspace" | "workspace-write" | "danger" | "danger-full-access"
    );
    if !known {
        return Err(EscalationError::InvalidArgument(format!(
            "unsupported sandbox escalation from \"{}\" to \"{}\"",
            canonical_mode_name(request.effective_mode),
            request.requested_mode
        )));
    }
    if requested == request.effective_mode || wider_modes(requested).contains(&request.effective_mode) {
        return Ok(request.effective_mode);
    }
    if !wider_modes(request.effective_mode).contains(&requested) {
        return Err(EscalationError::InvalidArgument(format!(
            "unsupported sandbox escalation from \"{}\" to \"{}\"",
            canonical_mode_name(request.effective_mode),
            canonical_mode_name(requested)
        )));
    }
    let Some(ask) = ask else {
        return Err(EscalationError::Unavailable(format!(
            "sandbox escalation to \"{}\" requires approval, but no approval service is composed",
            canonical_mode_name(requested)
        )));
    };
    let reason = escalation_reason(request, requested);
    match ask(&reason, request) {
        EscalationOutcome::AllowedOnce => Ok(requested),
        EscalationOutcome::Rejected => Err(EscalationError::Rejected(format!(
            "the user rejected escalating this {} to \"{}\"; it stays denied, so stop and explain instead of working around it",
            request.subject,
            canonical_mode_name(requested)
        ))),
        EscalationOutcome::Cancelled => Err(EscalationError::Cancelled(format!(
            "approval for escalating to \"{}\" was cancelled",
            canonical_mode_name(requested)
        ))),
        EscalationOutcome::Unavailable => Err(EscalationError::Unavailable(format!(
            "sandbox escalation to \"{}\" requires approval, but no approval channel is available",
            canonical_mode_name(requested)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::Decision;

    fn request(effective: SandboxMode, target: &str) -> EscalationRequest {
        EscalationRequest {
            requested_mode: target.into(),
            justification: "need to write the generated lockfile outside the project".into(),
            effective_mode: effective,
            subject: "command".into(),
            host: None,
        }
    }

    #[test]
    fn argument_pairing_is_enforced() {
        assert!(validate_escalation_args(None, None).is_ok());
        assert!(validate_escalation_args(Some("workspace-write"), Some("reason")).is_ok());
        let e = validate_escalation_args(Some("workspace-write"), None).unwrap_err();
        assert_eq!(e.code(), "SANDBOX_ESCALATION_INVALID_ARGUMENT");
        assert!(e.to_string().contains("requires a justification"));
        // v5.3.1: a justification alone is accepted (and simply ignored when no
        // sandbox_permissions is present); the model used to lose four retries
        // on this validation.
        assert!(validate_escalation_args(None, Some("reason")).is_ok());
        let e = validate_escalation_args(Some("danger-full-access"), Some("   ")).unwrap_err();
        assert!(e.to_string().contains("non-empty sentence"));
    }

    #[test]
    fn markers_use_reference_vocabulary() {
        assert_eq!(
            sandbox_denial_marker(SandboxMode::Workspace),
            "[sandbox: file access denied under workspace-write mode]"
        );
        assert!(escalation_hint_marker("command").contains("retry this exact command once"));
        assert!(sandbox_permissions_description("command").contains("exact command"));
    }

    #[test]
    fn same_or_weaker_target_is_a_noop_without_approval() {
        let out = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Workspace, "workspace-write"),
            None,
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Workspace);
        let out = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Workspace, "read-only"),
            None,
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Workspace);
        let out = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Danger, "danger-full-access"),
            None,
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Danger);
    }

    #[test]
    fn narrowing_is_a_noop_and_unknown_targets_are_invalid_arguments() {
        // reference escalation.ts:225 - a target at or below the effective mode is a
        // no-op that returns the effective mode without approval.
        let out = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Danger, "workspace-write"),
            None,
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Danger);
        let e = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Workspace, "whatever"),
            None,
        )
        .unwrap_err();
        assert_eq!(e.code(), "SANDBOX_ESCALATION_INVALID_ARGUMENT");
    }

    #[test]
    fn widening_without_an_approver_fails_closed() {
        let e = approve_escalation::<fn(&str, &EscalationRequest) -> EscalationOutcome>(
            &request(SandboxMode::Workspace, "danger-full-access"),
            None,
        )
        .unwrap_err();
        assert_eq!(e.code(), "SANDBOX_ESCALATION_UNAVAILABLE");
        assert!(e.to_string().contains("no approval service"));
    }

    #[test]
    fn allowed_once_grants_only_the_requested_mode_and_reasons_name_it() {
        let mut seen = String::new();
        let out = approve_escalation(
            &request(SandboxMode::ReadOnly, "workspace-write"),
            Some(|reason: &str, _req: &EscalationRequest| {
                seen = reason.to_string();
                EscalationOutcome::AllowedOnce
            }),
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Workspace);
        assert!(seen.starts_with("escalate sandbox to workspace-write: "), "{seen}");
        assert!(seen.contains("generated lockfile"));

        // remote call names host + directory in the audit reason
        let mut remote = request(SandboxMode::Workspace, "danger-full-access");
        remote.host = Some(EscalationHost { name: "build-box".into(), directory: "/srv/app".into() });
        fn allow_remote(reason: &str, _req: &EscalationRequest) -> EscalationOutcome {
            assert!(reason.contains("on build-box in /srv/app"), "{reason}");
            EscalationOutcome::AllowedOnce
        }
        let out = approve_escalation(
            &remote,
            Some(allow_remote as fn(&str, &EscalationRequest) -> EscalationOutcome),
        )
        .unwrap();
        assert_eq!(out, SandboxMode::Danger);
    }

    #[test]
    fn rejected_cancelled_unavailable_outcomes_fail_closed_with_distinct_codes() {
        for (outcome, code) in [
            (EscalationOutcome::Rejected, "SANDBOX_ESCALATION_REJECTED"),
            (EscalationOutcome::Cancelled, "SANDBOX_ESCALATION_CANCELLED"),
            (EscalationOutcome::Unavailable, "SANDBOX_ESCALATION_UNAVAILABLE"),
        ] {
            let e = approve_escalation(
                &request(SandboxMode::Workspace, "danger-full-access"),
                Some(|_: &str, _: &EscalationRequest| outcome),
            )
            .unwrap_err();
            assert_eq!(e.code(), code);
            assert!(matches!(e, EscalationError::Rejected(_) | EscalationError::Cancelled(_) | EscalationError::Unavailable(_)));
        }
        let rejected = approve_escalation(
            &request(SandboxMode::Workspace, "danger-full-access"),
            Some(|_: &str, _: &EscalationRequest| EscalationOutcome::Rejected),
        )
        .unwrap_err();
        assert!(rejected.to_string().contains("stop and explain"));
    }

    #[test]
    fn approval_decisions_map_onto_closed_escalation_outcomes() {
        assert_eq!(EscalationOutcome::from_decision(Decision::Approve), EscalationOutcome::AllowedOnce);
        assert_eq!(EscalationOutcome::from_decision(Decision::Deny), EscalationOutcome::Rejected);
        assert_eq!(EscalationOutcome::from_decision(Decision::Timeout), EscalationOutcome::Rejected);
        assert_eq!(EscalationOutcome::from_decision(Decision::Cancelled), EscalationOutcome::Cancelled);
        assert_eq!(EscalationOutcome::from_decision(Decision::Unavailable), EscalationOutcome::Unavailable);
    }

    #[test]
    fn wider_ladder_is_read_only_to_workspace_to_danger() {
        assert_eq!(wider_modes(SandboxMode::ReadOnly), &[SandboxMode::Workspace, SandboxMode::Danger]);
        assert_eq!(wider_modes(SandboxMode::Workspace), &[SandboxMode::Danger]);
        assert!(wider_modes(SandboxMode::Danger).is_empty());
        assert_eq!(escalation_targets(), vec!["workspace-write", "danger-full-access"]);
    }
}
