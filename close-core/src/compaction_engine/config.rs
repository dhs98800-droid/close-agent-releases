use super::*;

impl RouteTarget {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

pub(super) fn policy_keys() -> &'static [&'static str] {
    &[
        "thresholdRatio",
        "headroomTokens",
        "retainRatio",
        "retainTokens",
        "summarizationProvider",
        "summarizationModel",
        "maxTokens",
        "compactionRetries",
        "maxOverflowRetries",
    ]
}

pub(super) fn policy_config_keys() -> &'static [&'static str] {
    &[
        "thresholdRatio",
        "headroomTokens",
        "retainRatio",
        "retainTokens",
        "summarizationProvider",
        "summarizationModel",
        "maxTokens",
        "compactionRetries",
        "maxOverflowRetries",
        "modelPolicies",
        "auto",
    ]
}

pub(super) fn ratio(name: &str, value: &Value) -> Result<f64, CompactionConfigError> {
    let Some(n) = value.as_f64() else {
        return Err(CompactionConfigError::InvalidValue {
            key: name.to_string(),
            message: "must be a number in (0, 1]".into(),
        });
    };
    if !n.is_finite() || n <= 0.0 || n > 1.0 {
        return Err(CompactionConfigError::InvalidValue {
            key: name.to_string(),
            message: format!("({n}) must be a number in (0, 1]"),
        });
    }
    Ok(n)
}

pub(super) fn unsigned(
    name: &str,
    value: &Value,
    positive: bool,
) -> Result<usize, CompactionConfigError> {
    let invalid = || CompactionConfigError::InvalidValue {
        key: name.to_string(),
        message: format!(
            "({}) must be a {} integer",
            value,
            if positive { "positive" } else { "non-negative" }
        ),
    };
    let n = value.as_u64().ok_or_else(invalid)? as usize;
    if positive && n == 0 {
        return Err(invalid());
    }
    Ok(n)
}

pub(super) fn string_field(
    name: &str,
    value: &Value,
) -> Result<Option<String>, CompactionConfigError> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(s) = value.as_str() else {
        return Err(CompactionConfigError::InvalidValue {
            key: name.to_string(),
            message: "must be a string".into(),
        });
    };
    Ok(Some(s.to_string()))
}

/// Resolve and validate compaction configuration from an untrusted JSON value
/// (the shape of a [compaction] config section), rejecting unknown keys.
pub fn parse_compaction_config_json(
    value: &Value,
) -> Result<ResolvedCompactionConfig, CompactionConfigError> {
    if value.is_null() {
        return Ok(default_resolved_config());
    }
    let Some(raw_obj) = value.as_object() else {
        return Err(CompactionConfigError::InvalidValue {
            key: "BasicCompactionConfig".into(),
            message: "must be an object".into(),
        });
    };
    // Accept both the reference camelCase spellings and Close's snake_case config.toml style.
    let mut obj = serde_json::Map::new();
    for (key, v) in raw_obj {
        let canonical = match key.as_str() {
            "threshold_ratio" => "thresholdRatio",
            "headroom_tokens" => "headroomTokens",
            "retain_ratio" => "retainRatio",
            "retain_tokens" => "retainTokens",
            "summarization_provider" => "summarizationProvider",
            "summarization_model" => "summarizationModel",
            "max_tokens" => "maxTokens",
            "compaction_retries" => "compactionRetries",
            "max_overflow_retries" => "maxOverflowRetries",
            "model_policies" => "modelPolicies",
            other => other,
        };
        if !policy_config_keys().contains(&canonical) {
            return Err(CompactionConfigError::UnknownKey(key.clone()));
        }
        obj.insert(canonical.to_string(), v.clone());
    }
    let obj = &obj;
    let headroom_tokens = match obj.get("headroomTokens") {
        Some(v) => unsigned("BasicCompactionConfig.headroomTokens", v, false)?,
        None => DEFAULT_HEADROOM_TOKENS,
    };
    let max_tokens = match obj.get("maxTokens") {
        Some(v) => unsigned("BasicCompactionConfig.maxTokens", v, true)?,
        None => headroom_tokens.max(1),
    };
    let threshold_ratio = match obj.get("thresholdRatio") {
        Some(v) => ratio("BasicCompactionConfig.thresholdRatio", v)?,
        None => DEFAULT_THRESHOLD_RATIO,
    };
    let retain_ratio = match obj.get("retainRatio") {
        Some(v) => Some(ratio("BasicCompactionConfig.retainRatio", v)?),
        None => None,
    };
    let retain_tokens = match obj.get("retainTokens") {
        Some(v) => Some(unsigned("BasicCompactionConfig.retainTokens", v, false)?),
        None => None,
    };
    if retain_ratio.is_some() && retain_tokens.is_some() {
        return Err(CompactionConfigError::InvalidValue {
            key: "BasicCompactionConfig".into(),
            message: "retainRatio and retainTokens are mutually exclusive".into(),
        });
    }
    let retention = match (retain_ratio, retain_tokens) {
        (Some(r), None) => ResolvedRetention::Ratio(r),
        (None, Some(t)) => ResolvedRetention::Tokens(t),
        _ => ResolvedRetention::Ratio(DEFAULT_RETAIN_RATIO),
    };
    if let ResolvedRetention::Ratio(r) = retention {
        if r >= threshold_ratio {
            return Err(CompactionConfigError::InvalidValue {
                key: "BasicCompactionConfig".into(),
                message: format!("retainRatio ({r}) must be less than the resolved thresholdRatio ({threshold_ratio})"),
            });
        }
    }
    let sp_value = obj
        .get("summarizationProvider")
        .cloned()
        .unwrap_or(Value::Null);
    let sm_value = obj
        .get("summarizationModel")
        .cloned()
        .unwrap_or(Value::Null);
    let summarization_provider =
        string_field("BasicCompactionConfig.summarizationProvider", &sp_value)?.unwrap_or_default();
    let summarization_model =
        string_field("BasicCompactionConfig.summarizationModel", &sm_value)?.unwrap_or_default();
    if (summarization_provider.is_empty()) != (summarization_model.is_empty()) {
        return Err(CompactionConfigError::InvalidValue {
            key: "BasicCompactionConfig".into(),
            message: "summarizationProvider and summarizationModel must be set together as an empty or non-empty pair".into(),
        });
    }
    let compaction_retries = match obj.get("compactionRetries") {
        Some(v) => unsigned("BasicCompactionConfig.compactionRetries", v, false)?,
        None => DEFAULT_COMPACTION_RETRIES,
    };
    let max_overflow_retries = match obj.get("maxOverflowRetries") {
        Some(v) => unsigned("BasicCompactionConfig.maxOverflowRetries", v, false)?,
        None => DEFAULT_MAX_OVERFLOW_RETRIES,
    };
    let auto = match obj.get("auto") {
        Some(v) => v
            .as_bool()
            .ok_or_else(|| CompactionConfigError::InvalidValue {
                key: "BasicCompactionConfig.auto".into(),
                message: "must be a boolean".into(),
            })?,
        None => true,
    };
    let mut model_policies = Vec::new();
    if let Some(policies) = obj.get("modelPolicies") {
        let Some(arr) = policies.as_array() else {
            return Err(CompactionConfigError::InvalidValue {
                key: "BasicCompactionConfig.modelPolicies".into(),
                message: "must be an array".into(),
            });
        };
        let mut seen = HashSet::new();
        for (index, item) in arr.iter().enumerate() {
            let name = format!("BasicCompactionConfig.modelPolicies[{index}]");
            let Some(raw_p) = item.as_object() else {
                return Err(CompactionConfigError::InvalidValue {
                    key: name,
                    message: "must be an object".into(),
                });
            };
            let mut normalized_p = serde_json::Map::new();
            for (key, value) in raw_p {
                let canonical = match key.as_str() {
                    "threshold_ratio" => "thresholdRatio",
                    "headroom_tokens" => "headroomTokens",
                    "retain_ratio" => "retainRatio",
                    "retain_tokens" => "retainTokens",
                    "summarization_provider" => "summarizationProvider",
                    "summarization_model" => "summarizationModel",
                    "max_tokens" => "maxTokens",
                    "compaction_retries" => "compactionRetries",
                    "max_overflow_retries" => "maxOverflowRetries",
                    other => other,
                };
                if canonical != "provider"
                    && canonical != "model"
                    && !policy_keys().contains(&canonical)
                {
                    return Err(CompactionConfigError::UnknownKey(key.clone()));
                }
                normalized_p.insert(canonical.to_string(), value.clone());
            }
            let p = &normalized_p;
            let provider = p
                .get("provider")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CompactionConfigError::InvalidValue {
                    key: format!("{name}.provider"),
                    message: "must be a non-empty string".into(),
                })?
                .to_string();
            let model = p
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CompactionConfigError::InvalidValue {
                    key: format!("{name}.model"),
                    message: "must be a non-empty string".into(),
                })?
                .to_string();
            if !seen.insert((provider.clone(), model.clone())) {
                return Err(CompactionConfigError::DuplicatePolicy { provider, model });
            }
            let p_threshold = match p.get("thresholdRatio") {
                Some(v) => Some(ratio(&format!("{name}.thresholdRatio"), v)?),
                None => None,
            };
            let p_headroom = match p.get("headroomTokens") {
                Some(v) => Some(unsigned(&format!("{name}.headroomTokens"), v, false)?),
                None => None,
            };
            let p_retain_ratio = match p.get("retainRatio") {
                Some(v) => Some(ratio(&format!("{name}.retainRatio"), v)?),
                None => None,
            };
            let p_retain_tokens = match p.get("retainTokens") {
                Some(v) => Some(unsigned(&format!("{name}.retainTokens"), v, false)?),
                None => None,
            };
            if p_retain_ratio.is_some() && p_retain_tokens.is_some() {
                return Err(CompactionConfigError::InvalidValue {
                    key: name,
                    message: "retainRatio and retainTokens are mutually exclusive".into(),
                });
            }
            let p_retention = p_retain_tokens
                .map(ResolvedRetention::Tokens)
                .or_else(|| p_retain_ratio.map(ResolvedRetention::Ratio));
            let p_sp = string_field(
                &format!("{name}.summarizationProvider"),
                p.get("summarizationProvider").unwrap_or(&Value::Null),
            )?;
            let p_sm = string_field(
                &format!("{name}.summarizationModel"),
                p.get("summarizationModel").unwrap_or(&Value::Null),
            )?;
            if let (Some(sp), Some(sm)) = (p_sp.as_ref(), p_sm.as_ref()) {
                if (sp.is_empty()) != (sm.is_empty()) {
                    return Err(CompactionConfigError::InvalidValue {
                        key: name,
                        message: "summarizationProvider and summarizationModel must be set together as an empty or non-empty pair".into(),
                    });
                }
            } else if p_sp.is_some() || p_sm.is_some() {
                return Err(CompactionConfigError::InvalidValue {
                    key: name,
                    message: "summarizationProvider and summarizationModel must be set together as an empty or non-empty pair".into(),
                });
            }
            let p_max = match p.get("maxTokens") {
                Some(v) => Some(unsigned(&format!("{name}.maxTokens"), v, true)?),
                None => None,
            };
            let p_retries = match p.get("compactionRetries") {
                Some(v) => Some(unsigned(&format!("{name}.compactionRetries"), v, false)?),
                None => None,
            };
            let p_overflow = match p.get("maxOverflowRetries") {
                Some(v) => Some(unsigned(&format!("{name}.maxOverflowRetries"), v, false)?),
                None => None,
            };
            let eff_threshold = p_threshold.unwrap_or(threshold_ratio);
            let eff_retention = p_retention.unwrap_or(retention);
            if let ResolvedRetention::Ratio(r) = eff_retention {
                if r >= eff_threshold {
                    return Err(CompactionConfigError::InvalidValue {
                        key: name,
                        message: format!("retainRatio ({r}) must be less than the resolved thresholdRatio ({eff_threshold})"),
                    });
                }
            }
            let eff_max = p_max.or(Some(max_tokens)).unwrap_or(headroom_tokens);
            if eff_max == 0 {
                return Err(CompactionConfigError::InvalidValue {
                    key: format!("{name}.maxTokens"),
                    message: "must be a positive integer".into(),
                });
            }
            model_policies.push(ResolvedModelPolicy {
                provider,
                model,
                threshold_ratio: p_threshold,
                headroom_tokens: p_headroom,
                retention: p_retention,
                summarization_provider: p_sp,
                summarization_model: p_sm,
                max_tokens: p_max,
                compaction_retries: p_retries,
                max_overflow_retries: p_overflow,
            });
        }
    }
    Ok(ResolvedCompactionConfig {
        threshold_ratio,
        headroom_tokens,
        retention,
        fields: ResolvedPolicyFields {
            summarization_provider,
            summarization_model,
            max_tokens,
            compaction_retries,
            max_overflow_retries,
        },
        model_policies,
        auto,
    })
}

/// Default resolved compaction policy (threshold 0.8, retain 0.16, headroom
/// 65536, one compaction retry, one overflow retry, auto enabled).
pub fn default_resolved_config() -> ResolvedCompactionConfig {
    ResolvedCompactionConfig {
        threshold_ratio: DEFAULT_THRESHOLD_RATIO,
        headroom_tokens: DEFAULT_HEADROOM_TOKENS,
        retention: ResolvedRetention::Ratio(DEFAULT_RETAIN_RATIO),
        fields: ResolvedPolicyFields {
            summarization_provider: String::new(),
            summarization_model: String::new(),
            max_tokens: DEFAULT_HEADROOM_TOKENS,
            compaction_retries: DEFAULT_COMPACTION_RETRIES,
            max_overflow_retries: DEFAULT_MAX_OVERFLOW_RETRIES,
        },
        model_policies: Vec::new(),
        auto: true,
    }
}

/// Merge the exact provider/model override over the validated default policy.
pub fn resolve_target_policy(
    config: &ResolvedCompactionConfig,
    target: &RouteTarget,
) -> ResolvedTargetPolicy {
    let over = config
        .model_policies
        .iter()
        .find(|p| p.provider == target.provider && p.model == target.model);
    ResolvedTargetPolicy {
        target: target.clone(),
        threshold_ratio: over
            .and_then(|p| p.threshold_ratio)
            .unwrap_or(config.threshold_ratio),
        headroom_tokens: over
            .and_then(|p| p.headroom_tokens)
            .unwrap_or(config.headroom_tokens),
        retention: over.and_then(|p| p.retention).unwrap_or(config.retention),
        fields: ResolvedPolicyFields {
            summarization_provider: over
                .and_then(|p| p.summarization_provider.clone())
                .unwrap_or_else(|| config.fields.summarization_provider.clone()),
            summarization_model: over
                .and_then(|p| p.summarization_model.clone())
                .unwrap_or_else(|| config.fields.summarization_model.clone()),
            max_tokens: over
                .and_then(|p| p.max_tokens)
                .unwrap_or(config.fields.max_tokens),
            compaction_retries: over
                .and_then(|p| p.compaction_retries)
                .unwrap_or(config.fields.compaction_retries),
            max_overflow_retries: over
                .and_then(|p| p.max_overflow_retries)
                .unwrap_or(config.fields.max_overflow_retries),
        },
    }
}

/// Scale one routed policy into concrete token budgets for its model capacity.
pub fn resolve_compact_spec(
    policy: &ResolvedTargetPolicy,
    context_window: usize,
    reserved_completion_tokens: usize,
) -> Result<ResolvedCompactSpec, CompactionConfigError> {
    let target_key = policy.target.key();
    let fail = |message: String| CompactionConfigError::TargetPressure {
        target_key: target_key.clone(),
        message,
    };
    if context_window == 0 {
        return Err(fail("contextWindow must be a positive integer".into()));
    }
    let Some(message_budget_tokens) = context_window.checked_sub(reserved_completion_tokens) else {
        return Err(fail(format!(
            "reserves {reserved_completion_tokens} completion tokens of its {context_window}-token context window, leaving no message budget"
        )));
    };
    if message_budget_tokens == 0 {
        return Err(fail(format!(
            "reserves {reserved_completion_tokens} completion tokens of its {context_window}-token context window, leaving no message budget; configure a larger contextWindow"
        )));
    }
    let Some(pressure_budget_tokens) = message_budget_tokens.checked_sub(policy.headroom_tokens)
    else {
        return Err(fail(format!(
            "reserves {reserved_completion_tokens} completion tokens and {} headroom tokens of its {context_window}-token context window, leaving no pressure budget",
            policy.headroom_tokens
        )));
    };
    if pressure_budget_tokens == 0 {
        return Err(fail(format!(
            "reserves {reserved_completion_tokens} completion tokens and {} headroom tokens of its {context_window}-token context window, leaving no pressure budget; reduce maxTokens or headroomTokens",
            policy.headroom_tokens
        )));
    }
    let window_fraction = ((context_window as f64) * policy.threshold_ratio).floor() as usize;
    let threshold_tokens = window_fraction.min(pressure_budget_tokens);
    let retain_tokens = match policy.retention {
        ResolvedRetention::Tokens(t) => t,
        ResolvedRetention::Ratio(r) => ((message_budget_tokens as f64) * r).floor() as usize,
    };
    if retain_tokens >= threshold_tokens {
        return Err(fail(format!(
            "retainTokens ({retain_tokens}) must be less than threshold tokens {threshold_tokens}"
        )));
    }
    Ok(ResolvedCompactSpec {
        target: policy.target.clone(),
        context_window,
        threshold_ratio_bps: (policy.threshold_ratio * 10_000.0).round() as u32,
        threshold_tokens,
        retain_tokens,
        summarization_provider: policy.fields.summarization_provider.clone(),
        summarization_model: policy.fields.summarization_model.clone(),
        max_tokens: policy.fields.max_tokens,
        compaction_retries: policy.fields.compaction_retries,
        max_overflow_retries: policy.fields.max_overflow_retries,
    })
}

/// Output tokens a routed request reserves in the same window as its prompt.
pub fn reserved_completion_tokens(
    header: &RequestEnvelope,
    default_max_tokens: Option<usize>,
) -> usize {
    header
        .max_tokens
        .map(|n| n as usize)
        .or(default_max_tokens)
        .unwrap_or(0)
}

impl Default for PruneConfig {
    fn default() -> Self {
        Self {
            threshold_chars: 8192,
            head_chars: 4096,
            tail_chars: 1024,
        }
    }
}

/// Resolve and validate pruning budgets.
pub fn resolve_prune_config(
    threshold_chars: usize,
    head_chars: usize,
    tail_chars: usize,
) -> Result<PruneConfig, CompactionError> {
    if threshold_chars == 0 {
        return Err(CompactionError::PruneConfig(
            "ToolResultPruneConfig: thresholdChars (0) must be a positive integer".into(),
        ));
    }
    let emitted = head_chars
        .saturating_add(code_point_length(PRUNE_MARKER))
        .saturating_add(tail_chars);
    if emitted > threshold_chars {
        return Err(CompactionError::PruneConfig(format!(
            "ToolResultPruneConfig: headChars + marker + tailChars ({emitted}) must be at most thresholdChars ({threshold_chars})"
        )));
    }
    Ok(PruneConfig {
        threshold_chars,
        head_chars,
        tail_chars,
    })
}

/// Resolve pruning budgets from untrusted JSON, rejecting unknown keys.
pub fn resolve_prune_config_json(value: &Value) -> Result<PruneConfig, CompactionError> {
    if value.is_null() {
        return Ok(PruneConfig::default());
    }
    let Some(obj) = value.as_object() else {
        return Err(CompactionError::PruneConfig(
            "ToolResultPruneConfig: must be an object".into(),
        ));
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "thresholdChars" | "headChars" | "tailChars") {
            return Err(CompactionError::PruneConfig(format!(
                "ToolResultPruneConfig: unknown key \"{key}\" (allowed: thresholdChars, headChars, tailChars)"
            )));
        }
    }
    let get = |key: &str, default: usize, positive: bool| -> Result<usize, CompactionError> {
        match obj.get(key) {
            None => Ok(default),
            Some(v) => {
                let n = v.as_u64().ok_or_else(|| {
                    CompactionError::PruneConfig(format!(
                        "ToolResultPruneConfig: {key} must be a {} integer",
                        if positive { "positive" } else { "non-negative" }
                    ))
                })? as usize;
                if positive && n == 0 {
                    return Err(CompactionError::PruneConfig(format!(
                        "ToolResultPruneConfig: {key} (0) must be a positive integer"
                    )));
                }
                Ok(n)
            }
        }
    };
    let defaults = PruneConfig::default();
    resolve_prune_config(
        get("thresholdChars", defaults.threshold_chars, true)?,
        get("headChars", defaults.head_chars, false)?,
        get("tailChars", defaults.tail_chars, false)?,
    )
}
