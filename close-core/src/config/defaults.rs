use super::*;

pub(super) fn default_gateway_path() -> String {
    "/chat/completions".to_string()
}

pub(super) fn default_gateway_auth_header() -> String {
    "Authorization".to_string()
}

pub(super) fn default_gateway_auth_prefix() -> String {
    "Bearer ".to_string()
}

pub(super) fn default_gateway_models_path() -> String {
    "/models".to_string()
}

pub(super) fn default_net_mode() -> String {
    "log".to_string()
}

pub(super) fn default_storage_limit_mb() -> u64 {
    2048
}

pub(super) fn default_journal_keep_days() -> u64 {
    14
}

pub(super) fn default_attachments_keep_days() -> u64 {
    30
}

/// v3.0 R9-H3-2: how many database backups to keep. Ten, not three: a backup
/// only appears when a database needed recovering, they are small, and throwing
/// away a user's third-oldest recovery point to save 9 MB is a bad trade. The
/// number is a ceiling, not a target.
pub(super) fn default_backups_keep() -> usize {
    10
}

/// v3.2: the shipped approval-policy default.
pub(super) fn default_approval_policy_str() -> String {
    "ask".to_string()
}

/// v4.3.0: GUI-only tools follow the run surface unless configured otherwise.
pub(super) fn default_cli_gui_tools() -> String {
    "auto".to_string()
}

/// v3.0.6: the documented default for `[tools] grep_max_results`.
pub(super) fn default_grep_max_results() -> usize {
    50
}

/// v3.0.6: the documented default for `[tools] grep_max_matches`.
pub(super) fn default_grep_max_matches() -> usize {
    2_000
}

/// v3.0.6: the documented default for `[tools] grep_timeout_secs`.
pub(super) fn default_grep_timeout_secs() -> u64 {
    10
}

/// v3.0.6: the documented default for `[tools] repo_map_max_files`.
pub(super) fn default_repo_map_max_files() -> usize {
    10_000
}

pub(super) fn default_approval_timeout() -> u32 {
    600
}

/// v3.0.6: the judge deadline when `[tools] judge_timeout_ms` is absent or 0.
/// Kept in sync with `intercept::DEFAULT_JUDGE_TIMEOUT_MS` by a test there.
pub(super) fn default_judge_timeout_ms() -> u64 {
    2_000
}

/// v3.0.6: the context ladder defaults. Kept in sync with
/// `context_budget::Thresholds::default` by a test in that module.
pub(super) fn default_context_warn_pct() -> usize {
    crate::context_budget::Thresholds::default().warn
}

pub(super) fn default_context_compact_pct() -> usize {
    crate::context_budget::Thresholds::default().compact
}

pub(super) fn default_context_reset_pct() -> usize {
    crate::context_budget::Thresholds::default().reset
}

pub(super) fn default_sandbox_mode() -> String {
    "workspace".to_string()
}

pub(super) fn default_true() -> bool {
    true
}

/// v5.3.1: the smallest tool output (in bytes) that is archived locally.
/// 16 KiB: below that the text is cheaper to keep in the conversation than to
/// write to disk and read back.
pub(super) fn default_tool_output_archive_min_bytes() -> u64 {
    16_384
}

pub(super) fn default_temp() -> f64 {
    0.1
}

// v1.0.109: 4096 was too small once reasoning tokens started counting against
// the same budget — the model's thinking was being truncated, which reads as
// "decides fast, thinks shallow". 16384 leaves room for reasoning plus answer.
pub(super) fn default_max_tokens() -> u32 {
    16384
}

pub(super) fn default_timeout() -> u32 {
    30
}

pub(super) fn default_search_engine() -> String {
    "duckduckgo".to_string()
}

pub(super) fn default_theme() -> String {
    "light".to_string()
}

pub(super) fn default_confirm_timeout() -> u32 {
    99999
}

pub(super) fn default_context_window() -> u64 {
    128_000
}

pub(super) fn default_max_retries() -> u32 {
    3
}

/// v3.0 R9-H3-4: the tool concurrency ceiling (8).
pub(super) fn default_tool_concurrency() -> usize {
    8
}

/// v3.2: rolling parallel tool pool cap (reference default 10).
pub(super) fn default_max_parallel_tool_calls() -> usize {
    10
}

/// v3.2: retry policy defaults (reference llm-retry normal mode).
pub(super) fn default_retry_mode() -> String {
    "normal".to_string()
}

pub(super) fn default_retry_initial_delay_ms() -> u64 {
    500
}

pub(super) fn default_retry_max_delay_ms() -> u64 {
    10_000
}

pub(super) fn default_retry_jitter_ratio() -> f64 {
    0.1
}

/// v3.0 R9-H3-4: how many calls may wait behind the ceiling.
pub(super) fn default_tool_queue_limit() -> usize {
    64
}

/// v3.0 R9-H3-4: how long one call may wait, in seconds.
pub(super) fn default_tool_queue_wait() -> u64 {
    120
}

/// v3.0 R9-H3-3: the per-turn wall clock, in seconds (30 minutes).
pub(super) fn default_max_turn_secs() -> u64 {
    30 * 60
}

/// v5.3.1 Cruise Mode: default automatic continuation rounds per chain.
pub(super) fn default_cruise_max_rounds() -> u32 {
    crate::cruise::CRUISE_MAX_CONTINUATIONS
}

/// v5.3.1 Cruise Mode: default consecutive no-progress rounds.
pub(super) fn default_cruise_max_stalls() -> u32 {
    crate::cruise::CRUISE_MAX_STALLS
}

/// v5.3.1 Cruise Mode: default prompt + completion token budget per chain.
pub(super) fn default_cruise_token_budget() -> u64 {
    crate::cruise::CRUISE_TOKEN_BUDGET
}

/// v3.0 R10-B: the per-call tool timeout, in seconds (2 minutes).
pub(super) fn default_tool_timeout_secs() -> u64 {
    120
}

/// v3.0 R10-B: the ceiling a call may ask for, in seconds (1 hour).
pub(super) fn default_max_tool_timeout_secs() -> u64 {
    60 * 60
}

/// Default cache directory (~/.close-code/cache)
pub(super) fn default_cache_dir() -> PathBuf {
    // v1.0.72 (audit P1-8): `std::env::var` returns Ok("") for
    // `CLOSE_CODE_HOME=""`, so an exported-but-empty variable silently moved the
    // cache to the process CWD. Delegating to `paths::config_root()` keeps every
    // Close path in one place and ignores empty values.
    crate::paths::config_root().join("cache")
}

/// Best-effort home directory lookup
pub(super) fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var("HOME").ok().map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").ok().map(PathBuf::from)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Detect available parallelism
pub(super) fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}
