//! Provider failures: three classes, three next steps (v3.0.6).
//!
//! Before this module the app had two answers to "the request failed": the
//! provider retried 429/5xx/timeouts (openai_provider::classify_http_status and
//! send_with_retry) and the loop retried a failed turn
//! (agent::is_retryable_turn_error). Everything that was not retryable arrived
//! at the user as ONE sentence - "The model call still failed after multiple
//! retries. Check your network/API quota and try again." - which is wrong advice
//! for a bad key and worse advice for an over-window request: nothing about the
//! network will fix a 401.
//!
//! This module does NOT add a second retry mechanism. It classifies the message
//! the existing mechanisms already produce and names the ONE action that can
//! help:
//!
//! | class            | examples                              | action                  |
//! |------------------|---------------------------------------|-------------------------|
//! | Retryable        | 429, 5xx, timeout, connection reset   | retry (already bounded) |
//! | NonRetryable     | 401/403, bad parameter, no such model | switch profile / fix key|
//! | ContextOverflow  | context_length_exceeded, context overflow | compact once, retry once|
//!
//! The retryable verdict is delegated to agent::is_retryable_turn_error, so the
//! two can never disagree about whether a retry is allowed; what this module
//! adds is the OVERFLOW class (which the loop treats as permanent, correctly -
//! re-sending the same prompt cannot fit) and the advice text.
//!
//! The advice is written for the reader of the transcript, not for a log
//! parser: every line ends with what to DO next.

/// What kind of failure this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Asking again may work: 429, 5xx, timeout, a dropped connection.
    Retryable,
    /// Asking again cannot work: auth, a bad parameter, a model that does not
    /// exist, a cancelled turn.
    NonRetryable,
    /// The request itself is too big for the model's window.
    ContextOverflow,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Retryable => "retryable",
            Class::NonRetryable => "non_retryable",
            Class::ContextOverflow => "context_overflow",
        }
    }
}

/// The ONE action that can help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// The existing backoff (provider) and turn retry (loop) handle it.
    Retry,
    /// Nothing in this request can be fixed by repeating it.
    SwitchProfile,
    /// Compact the transcript, then send the same step once more.
    CompactAndRetryOnce,
}

impl Next {
    pub fn as_str(self) -> &'static str {
        match self {
            Next::Retry => "retry",
            Next::SwitchProfile => "switch_profile",
            Next::CompactAndRetryOnce => "compact_and_retry_once",
        }
    }
}

/// A classification plus the sentence the user should read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Triage {
    pub class: Class,
    pub next: Next,
    pub advice: &'static str,
}

pub const ADVICE_RETRYABLE: &str =
    "This was a temporary failure (rate limit / 5xx / timeout or dropped connection), and it was already retried with backoff. Next step: wait a few seconds and send it again; if it keeps failing, check the network and proxy, or switch to another available profile.";

pub const ADVICE_NON_RETRYABLE: &str =
    "Retrying will not change the result for this kind of error (auth / parameters / model name). Next step: check the API Key, model name and parameters in Settings -> Models, or switch to another available profile.";

pub const ADVICE_CONTEXT_OVERFLOW: &str =
    "The context exceeds the model window. Next step: it was already compacted and retried once; if it still fails, lower max_tokens or switch to a model with a larger window.";

/// Phrases that mean "the prompt does not fit", not "the network hiccuped".
///
/// Deliberately phrased, never the bare word "context": "context deadline
/// exceeded" is a timeout and must stay retryable (that exact misfire is why
/// agent::is_retryable_turn_error exists).
const OVERFLOW_PHRASES: &[&str] = &[
    "context_length",
    "context length",
    "context window",
    "context size",
    "maximum context",
    "max context",
    "too many tokens",
    "token limit",
    "reduce the length",
    "prompt is too long",
    "input token count",
    "exceeds the maximum",
    "string too long",
];

/// Chinese provider wordings (matched as data, kept verbatim).
const OVERFLOW_CJK: &[&str] = &[
    "\u{4e0a}\u{4e0b}\u{6587}",
    "\u{8d85}\u{957f}",
    "\u{8d85}\u{51fa}\u{6700}\u{5927}",
    "tokens \u{4e0a}\u{9650}",
];

/// Is this message about the window rather than about transport or auth?
pub fn is_context_overflow(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    // A timeout is never an overflow, even though both mention "context".
    if lower.contains("deadline exceeded") {
        return false;
    }
    if OVERFLOW_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    OVERFLOW_CJK.iter().any(|p| msg.contains(p))
}

/// Advice for a request the provider rejected on its SHAPE (413/422), which is
/// not an authentication problem and used to be reported as one.
pub const ADVICE_REQUEST_REJECTED: &str =
    "The server rejected this request based on its payload (413/422); this is not an API Key problem. Next step: shrink the request (compact the context, reduce the tool surface or attachments), or fix the parameter name as the error suggests - resending the same request will not help.";

/// Phrases that mean "slow down", not "the prompt does not fit".
///
/// v3.0.6 (P2): a 429 that says "too many tokens" is a per-minute RATE limit.
/// The old order checked overflow first, so it forced a compaction round that
/// could not help while the history it discarded was gone for good.
fn looks_rate_limited(lower: &str) -> bool {
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("requests per minute")
}

/// Extract an explicit HTTP status from a provider error like "(HTTP 403, ...)".
fn parse_http_status(msg: &str) -> Option<u16> {
    let idx = msg.find("HTTP ")?;
    let digits: String = msg[idx + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Overflow phrases specific enough to outrank a rate-limit marker.
const STRONG_OVERFLOW: &[&str] = &[
    "context_length",
    "context length",
    "context window",
    "maximum context",
    "max context",
    "prompt is too long",
    "exceeds the maximum",
];

/// Classify one provider/turn error message.
pub fn classify(msg: &str) -> Triage {
    let lower = msg.to_ascii_lowercase();
    let status = parse_http_status(msg);
    let explicit_non_retryable_status = matches!(
        status,
        Some(s) if (400..500).contains(&s) && !matches!(s, 408 | 409 | 425 | 429)
    );
    if !explicit_non_retryable_status
        && looks_rate_limited(&lower)
        && !STRONG_OVERFLOW.iter().any(|p| lower.contains(p))
    {
        return Triage {
            class: Class::Retryable,
            next: Next::Retry,
            advice: ADVICE_RETRYABLE,
        };
    }
    if is_context_overflow(msg) {
        return Triage {
            class: Class::ContextOverflow,
            next: Next::CompactAndRetryOnce,
            advice: ADVICE_CONTEXT_OVERFLOW,
        };
    }
    // The SAME predicate the loop uses, so "may we retry" has one answer.
    if crate::agent::is_retryable_turn_error(msg) {
        Triage { class: Class::Retryable, next: Next::Retry, advice: ADVICE_RETRYABLE }
    } else {
        // v3.0.6 (P2): 413/422 is the provider refusing the PAYLOAD, and telling
        // the user to check their API key sends them after the wrong cause.
        let payload = matches!(status, Some(413 | 422))
            || lower.contains("payload too large")
            || lower.contains("request entity too large")
            || lower.contains("unprocessable");
        Triage {
            class: Class::NonRetryable,
            next: Next::SwitchProfile,
            advice: if payload {
                ADVICE_REQUEST_REJECTED
            } else {
                ADVICE_NON_RETRYABLE
            },
        }
    }
}

/// The cause with the next step on a second line, for a transcript or an error
/// bubble. Idempotent: a message that already carries the advice is unchanged.
pub fn explain(msg: &str) -> String {
    let t = classify(msg);
    if msg.contains(t.advice) {
        return msg.to_string();
    }
    format!("{}\n→ {}", msg.trim_end(), t.advice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_classes_map_to_three_actions() {
        let cases = [
            ("provider error (HTTP 429, https://x)", Class::Retryable, Next::Retry),
            ("provider error (HTTP 503, https://x)", Class::Retryable, Next::Retry),
            ("Request timed out: could not reach https://x in time", Class::Retryable, Next::Retry),
            ("connection reset by peer", Class::Retryable, Next::Retry),
            ("HTTP 401 Unauthorized: invalid api key", Class::NonRetryable, Next::SwitchProfile),
            ("HTTP 400 Bad Request: invalid parameter: temperature", Class::NonRetryable, Next::SwitchProfile),
            ("model does not exist", Class::NonRetryable, Next::SwitchProfile),
            ("context_length_exceeded: reduce the length of the messages", Class::ContextOverflow, Next::CompactAndRetryOnce),
            ("This model's maximum context length is 65536 tokens", Class::ContextOverflow, Next::CompactAndRetryOnce),
            ("BadRequest: prompt is too long: 210000 tokens", Class::ContextOverflow, Next::CompactAndRetryOnce),
            ("\u{4e0a}\u{4e0b}\u{6587}\u{8d85}\u{51fa}\u{6a21}\u{578b}\u{7a97}\u{53e3}", Class::ContextOverflow, Next::CompactAndRetryOnce),
        ];
        for (msg, class, next) in cases {
            let t = classify(msg);
            assert_eq!(t.class, class, "{msg} -> {:?}", t.class);
            assert_eq!(t.next, next, "{msg} -> {:?}", t.next);
        }
    }

    #[test]
    fn a_context_timeout_keeps_its_retry() {
        // The exact misfire that once killed a turn on the first hiccup.
        let t = classify("context deadline exceeded");
        assert_eq!(t.class, Class::Retryable, "a deadline is not an overflow");
        assert_eq!(t.next, Next::Retry);
    }

    #[test]
    fn the_classifier_agrees_with_the_loops_retry_predicate() {
        let corpus = [
            "provider error (HTTP 500, https://x)",
            "provider error (HTTP 429, https://x)",
            "provider error (HTTP 408, https://x)",
            "provider error (HTTP 401, https://x)",
            "provider error (HTTP 400, https://x)",
            "401 Unauthorized: bad credential",
            "authentication failed",
            "model does not exist",
            "cancelled by user",
            "upstream hiccup",
            "invalid JSON body",
            "connection closed before message completed",
            "context_length_exceeded",
            "exceeded the context window",
        ];
        for msg in corpus {
            let t = classify(msg);
            if t.class == Class::ContextOverflow {
                assert!(
                    !crate::agent::is_retryable_turn_error(msg),
                    "{msg}: an overflow is never retryable"
                );
            } else {
                let expected_retry = t.class == Class::Retryable;
                assert_eq!(
                    crate::agent::is_retryable_turn_error(msg),
                    expected_retry,
                    "{msg}: the two classifiers must agree"
                );
            }
        }
    }

    #[test]
    fn every_advice_names_a_next_step() {
        for advice in [ADVICE_RETRYABLE, ADVICE_NON_RETRYABLE, ADVICE_CONTEXT_OVERFLOW] {
            assert!(advice.contains("Next step"), "{advice}");
        }
    }

    #[test]
    fn explain_is_idempotent() {
        let once = explain("HTTP 401 Unauthorized");
        let twice = explain(&once);
        assert_eq!(once, twice);
        assert!(once.contains("Next step"), "{once}");
        assert!(once.starts_with("HTTP 401 Unauthorized"), "{once}");
    }
}

#[cfg(test)]
mod p2_tests {
    use super::*;

    /// v3.0.6 (P2): a 429 that says "too many tokens" is a per-minute RATE
    /// limit. Classifying it as an overflow forced a compaction round that could
    /// not help, and the history it discarded was gone for good.
    #[test]
    fn a_429_that_mentions_tokens_is_a_rate_limit_not_an_overflow() {
        let t = classify("provider error (HTTP 429): too many tokens per minute");
        assert_eq!(t.class, Class::Retryable);
        assert_eq!(t.next, Next::Retry);
        // A genuine overflow keeps its own classification.
        assert_eq!(
            classify("provider error (HTTP 400): context_length_exceeded").class,
            Class::ContextOverflow
        );
        assert_eq!(
            classify("This model's maximum context window is 65536 tokens").class,
            Class::ContextOverflow
        );
    }

    /// v3.0.6 (P2): 413/422 is the provider refusing the payload; telling the user
    /// to check their API key sends them after the wrong cause.
    #[test]
    fn a_payload_rejection_does_not_tell_the_user_to_check_the_api_key() {
        for msg in [
            "provider error (HTTP 413): request entity too large",
            "provider error (HTTP 422): unprocessable entity",
        ] {
            let t = classify(msg);
            assert_eq!(t.class, Class::NonRetryable, "{msg}");
            assert!(t.advice.contains("payload"), "{msg} -> {}", t.advice);
            // The old advice was "check your API Key in Settings"; the new one must
            // not send the user after the key at all.
            assert!(
                !t.advice.to_ascii_lowercase().contains("check your api key")
                    && !t.advice.to_ascii_lowercase().contains("check the api key"),
                "{msg} -> {}",
                t.advice
            );
        }
    }

    #[test]
    fn p1_10_explicit_403_and_402_quota_failures_are_not_retryable() {
        for msg in [
            "Access denied (403). Check the permissions or quota of the API key. (HTTP 403, https://api.example.com/v1)",
            "API quota exhausted (402). Check your account balance. (HTTP 402, https://api.example.com/v1)",
            "provider error (HTTP 403, https://api.example.com/v1) server: {\"error\":{\"code\":\"insufficient_quota\"}}",
        ] {
            let t = classify(msg);
            assert_eq!(t.class, Class::NonRetryable, "{msg}");
            assert_eq!(t.next, Next::SwitchProfile, "{msg}");
            assert_eq!(t.advice, ADVICE_NON_RETRYABLE, "{msg}");
        }
        let t = classify("provider error (HTTP 429, https://api.example.com/v1) server: quota exceeded");
        assert_eq!(t.class, Class::Retryable, "a 429 rate limit stays retryable");
    }

    #[test]
    fn p1_10_payload_advice_uses_http_status_not_digits_in_url_or_body() {
        let url = classify("provider error (HTTP 401, https://api.422.example.com/v1)");
        assert_eq!(url.class, Class::NonRetryable);
        assert_eq!(url.advice, ADVICE_NON_RETRYABLE, "a digit in the URL is not a 422 status");
        let body = classify("provider error (HTTP 400, https://api.example.com/v1) server: temperature 413 out of range");
        assert_eq!(body.class, Class::NonRetryable);
        assert_eq!(body.advice, ADVICE_NON_RETRYABLE, "a digit in the body is not a 413 status");
    }
}
