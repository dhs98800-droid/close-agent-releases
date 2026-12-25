//! Structured output support for `close ask --output-schema` and the SDKs.
//!
//! A provider-agnostic JSON Schema subset validator (no new dependency):
//! `type`, `enum`, `const`, `properties`, `required`,
//! `additionalProperties`, `items`, `minItems`/`maxItems`,
//! `minLength`/`maxLength`, `minimum`/`maximum`,
//! `exclusiveMinimum`/`exclusiveMaximum`, `pattern`, `anyOf`, `oneOf`,
//! `allOf`, `not`. Unknown keywords are ignored (forward compatible).
//!
//! `extract_json` accepts a bare JSON document, a fenced code block
//! (```json ... ```) or the first balanced object/array embedded in prose,
//! so a model that wraps the answer in a sentence still produces structured
//! output without a silent rewrite.

use serde_json::Value;

/// Load a schema argument: inline JSON (`{...}`) or a path to a JSON file.
pub fn load_schema_arg(raw: &str) -> anyhow::Result<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("--output-schema needs a JSON schema or a path to a .json file");
    }
    let text = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        trimmed.to_string()
    } else {
        std::fs::read_to_string(trimmed)
            .map_err(|e| anyhow::anyhow!("could not read output schema {trimmed}: {e}"))?
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("output schema is not valid JSON: {e}"))?;
    if !value.is_object() && !value.is_boolean() {
        anyhow::bail!("output schema must be a JSON Schema object");
    }
    Ok(value)
}

/// Instruction appended to the system prompt so the model knows the contract.
pub fn structured_instruction(schema: &Value) -> String {
    let pretty = serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
    format!(
        "\n\n[STRUCTURED OUTPUT CONTRACT]\nReturn ONLY one JSON value that validates against this JSON Schema. Do not wrap it in prose; a single fenced json block is acceptable.\n{schema_json}\n",
        schema_json = pretty
    )
}

/// Validate `instance` against `schema`. Returns every violation found.
pub fn validate(schema: &Value, instance: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    check(schema, instance, "$", &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn matches_type(expected: &str, v: &Value) -> bool {
    match expected {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        _ => true,
    }
}

fn check(schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    if schema.is_boolean() {
        if schema.as_bool() == Some(false) {
            errors.push(format!("{path}: schema rejects every value"));
        }
        return;
    }
    let Some(obj) = schema.as_object() else {
        return;
    };

    // anyOf / oneOf / allOf / not
    if let Some(Value::Array(items)) = obj.get("anyOf") {
        let ok = items.iter().any(|s| validate(s, value).is_ok());
        if !ok {
            errors.push(format!("{path}: value does not match any schema in anyOf"));
        }
    }
    if let Some(Value::Array(items)) = obj.get("oneOf") {
        let count = items.iter().filter(|s| validate(s, value).is_ok()).count();
        if count != 1 {
            errors.push(format!("{path}: value must match exactly one schema in oneOf (matched {count})"));
        }
    }
    if let Some(Value::Array(items)) = obj.get("allOf") {
        for s in items {
            check(s, value, path, errors);
        }
    }
    if let Some(not) = obj.get("not") {
        if validate(not, value).is_ok() {
            errors.push(format!("{path}: value matches the schema forbidden by not"));
        }
    }

    if let Some(ty) = obj.get("type") {
        let ok = match ty {
            Value::String(s) => matches_type(s, value),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|v| v.as_str())
                .any(|s| matches_type(s, value)),
            _ => true,
        };
        if !ok {
            errors.push(format!(
                "{path}: expected {}, got {}",
                ty,
                type_name(value)
            ));
            return;
        }
    }
    if let Some(c) = obj.get("const") {
        if value != c {
            errors.push(format!("{path}: expected const {c}"));
        }
    }
    if let Some(Value::Array(allowed)) = obj.get("enum") {
        if !allowed.iter().any(|a| a == value) {
            errors.push(format!("{path}: value {value} is not in enum"));
        }
    }

    if let Some(s) = value.as_str() {
        let len = s.chars().count() as u64;
        if let Some(n) = obj.get("minLength").and_then(|v| v.as_u64()) {
            if len < n {
                errors.push(format!("{path}: string shorter than minLength {n}"));
            }
        }
        if let Some(n) = obj.get("maxLength").and_then(|v| v.as_u64()) {
            if len > n {
                errors.push(format!("{path}: string longer than maxLength {n}"));
            }
        }
        if let Some(pat) = obj.get("pattern").and_then(|v| v.as_str()) {
            match regex::Regex::new(pat) {
                Ok(re) if !re.is_match(s) => {
                    errors.push(format!("{path}: string does not match pattern {pat}"));
                }
                Err(e) => errors.push(format!("{path}: invalid pattern {pat}: {e}")),
                _ => {}
            }
        }
    }

    if let Some(n) = value.as_f64() {
        if let Some(m) = obj.get("minimum").and_then(|v| v.as_f64()) {
            if n < m {
                errors.push(format!("{path}: {n} is below minimum {m}"));
            }
        }
        if let Some(m) = obj.get("maximum").and_then(|v| v.as_f64()) {
            if n > m {
                errors.push(format!("{path}: {n} is above maximum {m}"));
            }
        }
        if let Some(m) = obj.get("exclusiveMinimum").and_then(|v| v.as_f64()) {
            if n <= m {
                errors.push(format!("{path}: {n} must be > {m}"));
            }
        }
        if let Some(m) = obj.get("exclusiveMaximum").and_then(|v| v.as_f64()) {
            if n >= m {
                errors.push(format!("{path}: {n} must be < {m}"));
            }
        }
    }

    if let Some(arr) = value.as_array() {
        if let Some(n) = obj.get("minItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) < n {
                errors.push(format!("{path}: array has fewer than minItems {n}"));
            }
        }
        if let Some(n) = obj.get("maxItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) > n {
                errors.push(format!("{path}: array has more than maxItems {n}"));
            }
        }
        if let Some(items) = obj.get("items") {
            match items {
                Value::Array(tuple) => {
                    for (i, item) in arr.iter().enumerate() {
                        if let Some(s) = tuple.get(i) {
                            check(s, item, &format!("{path}[{i}]"), errors);
                        }
                    }
                }
                _ => {
                    for (i, item) in arr.iter().enumerate() {
                        check(items, item, &format!("{path}[{i}]"), errors);
                    }
                }
            }
        }
    }

    if let Some(map) = value.as_object() {
        if let Some(required) = obj.get("required").and_then(|v| v.as_array()) {
            for req in required.iter().filter_map(|v| v.as_str()) {
                if !map.contains_key(req) {
                    errors.push(format!("{path}: missing required property '{req}'"));
                }
            }
        }
        let props = obj.get("properties").and_then(|v| v.as_object());
        if let Some(props) = props {
            for (k, subschema) in props {
                if let Some(v) = map.get(k) {
                    check(subschema, v, &format!("{path}.{k}"), errors);
                }
            }
        }
        match obj.get("additionalProperties") {
            Some(Value::Bool(false)) => {
                let allowed = obj
                    .get("properties")
                    .and_then(|v| v.as_object())
                    .map(|m| m.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                let patterns = obj
                    .get("patternProperties")
                    .and_then(|v| v.as_object())
                    .map(|m| m.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                for key in map.keys() {
                    if allowed.iter().any(|a| a == key) {
                        continue;
                    }
                    let pattern_ok = patterns.iter().any(|p| {
                        regex::Regex::new(p).map(|re| re.is_match(key)).unwrap_or(false)
                    });
                    if !pattern_ok {
                        errors.push(format!(
                            "{path}: additional property '{key}' is not allowed"
                        ));
                    }
                }
            }
            Some(schema_value @ Value::Object(_)) => {
                let allowed = obj
                    .get("properties")
                    .and_then(|v| v.as_object())
                    .map(|m| m.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                for (k, v) in map {
                    if !allowed.iter().any(|a| a == k) {
                        check(schema_value, v, &format!("{path}.{k}"), errors);
                    }
                }
            }
            _ => {}
        }
        if let Some(Value::Object(patterns)) = obj.get("patternProperties") {
            for (pat, subschema) in patterns {
                if let Ok(re) = regex::Regex::new(pat) {
                    for (k, v) in map {
                        if re.is_match(k) {
                            check(subschema, v, &format!("{path}.{k}"), errors);
                        }
                    }
                }
            }
        }
    }
}

/// Extract one JSON value from a model answer. Tries the whole text, then a
/// fenced code block, then the first balanced object/array in prose.
pub fn extract_json(answer: &str) -> Option<Value> {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    // Fenced blocks: prefer one tagged json, then any fence.
    let mut fences: Vec<String> = Vec::new();
    let mut rest = answer;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("```") else { break };
        let block = &after[..end];
        let body = block
            .split_once('\n')
            .map(|(tag, b)| {
                if tag.trim().is_empty() || tag.trim().eq_ignore_ascii_case("json")
                    || tag.trim().eq_ignore_ascii_case("jsonc")
                {
                    Some(b)
                } else {
                    None
                }
            })
            .unwrap_or(None);
        if let Some(b) = body {
            if b.trim().is_empty() {
                // one-line fence without newline: treat the whole block as body
                fences.push(block.trim().to_string());
            } else {
                fences.push(b.trim().to_string());
            }
        }
        rest = &after[end + 3..];
    }
    for f in &fences {
        if let Ok(v) = serde_json::from_str::<Value>(f) {
            return Some(v);
        }
    }
    // First balanced object or array in prose (string/escape aware).
    let bytes = answer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'{' || c == b'[' {
            if let Some(end) = balanced_end(answer, i) {
                if let Ok(v) = serde_json::from_str::<Value>(&answer[i..=end]) {
                    return Some(v);
                }
            }
        }
        i += 1;
    }
    None
}

fn balanced_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let open = bytes[start];
    let close = if open == b'{' { b'}' } else { b']' };
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return if b == close || open == b'[' && b == b']' || open == b'{' && b == b'}' {
                        Some(i)
                    } else {
                        None
                    };
                }
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// Validate an answer against a schema and extract the structured value.
pub fn validate_answer(schema: &Value, answer: &str) -> Result<Value, Vec<String>> {
    let Some(value) = extract_json(answer) else {
        return Err(vec![format!(
            "$: answer contains no JSON value (expected a document matching the schema)"
        )]);
    };
    validate(schema, &value).map(|_| value)
}

/// One repair prompt sent after an invalid structured answer.
pub fn repair_prompt(errors: &[String], schema: &Value) -> String {
    let joined = errors
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "Your previous reply did not satisfy the required JSON Schema: {joined}. Return ONLY one valid JSON value that matches the schema:\n{}",
        serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_object_types_required_and_additional_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 2},
                "count": {"type": "integer", "minimum": 1},
                "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                "mode": {"enum": ["a", "b"]},
                "code": {"type": "string", "pattern": "^[A-Z]{2}$"}
            },
            "required": ["name", "count"],
            "additionalProperties": false
        });
        let ok = json!({"name": "ok", "count": 3, "tags": ["x"], "mode": "a", "code": "AB"});
        assert_eq!(validate(&schema, &ok), Ok(()));
        let bad = json!({"name": "x", "count": 0, "tags": [], "mode": "c", "code": "ab", "extra": 1});
        let errs = validate(&schema, &bad).unwrap_err();
        let text = errs.join("\n");
        assert!(text.contains("$.name: string shorter"), "{text}");
        assert!(text.contains("$.count: 0 is below minimum 1"), "{text}");
        assert!(text.contains("$.tags: array has fewer"), "{text}");
        assert!(text.contains("$.mode: value"), "{text}");
        assert!(text.contains("$.code: string does not match pattern"), "{text}");
        assert!(text.contains("additional property 'extra'"), "{text}");
    }

    #[test]
    fn validates_combinators_and_top_level_type_array() {
        let schema = json!({
            "type": ["string", "null"],
            "anyOf": [{"minLength": 1}, {"type": "null"}]
        });
        assert!(validate(&schema, &json!("x")).is_ok());
        assert!(validate(&schema, &json!(null)).is_ok());
        assert!(validate(&schema, &json!("")).is_err());
        assert!(validate(&schema, &json!(5)).is_err());

        let one = json!({"oneOf": [{"type": "integer"}, {"minimum": 0}]});
        assert!(validate(&one, &json!(3)).is_err(), "3 matches both branches");
        assert!(validate(&one, &json!(-2)).is_ok());

        let not = json!({"not": {"const": "forbidden"}});
        assert!(validate(&not, &json!("ok")).is_ok());
        assert!(validate(&not, &json!("forbidden")).is_err());

        let exact = json!({"const": {"a": 1}});
        assert!(validate(&exact, &json!({"a": 1})).is_ok());
        assert!(validate(&exact, &json!({"a": 2})).is_err());
    }

    #[test]
    fn extracts_bare_fenced_and_embedded_json() {
        assert_eq!(extract_json("{\"a\":1}"), Some(json!({"a": 1})));
        assert_eq!(
            extract_json("Here you go:\n```json\n{\"a\": [1, 2]}\n```\nDone."),
            Some(json!({"a": [1, 2]}))
        );
        assert_eq!(
            extract_json("prefix {\"a\": \"}\"} suffix"),
            Some(json!({"a": "}"}))
        );
        assert_eq!(extract_json("no json here"), None);
        assert_eq!(extract_json("   "), None);
    }

    #[test]
    fn validate_answer_reports_missing_json_and_repair_prompt_names_errors() {
        let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]});
        let errs = validate_answer(&schema, "not json").unwrap_err();
        assert!(errs[0].contains("no JSON value"), "{errs:?}");
        let errs = validate_answer(&schema, "{\"ok\": \"yes\"}").unwrap_err();
        assert!(errs[0].contains("expected"), "{errs:?}");
        let prompt = repair_prompt(&errs, &schema);
        assert!(prompt.contains("did not satisfy"), "{prompt}");
        assert!(prompt.contains("\"ok\""), "{prompt}");
        assert_eq!(validate_answer(&schema, "```json\n{\"ok\": true}\n```").unwrap(), json!({"ok": true}));
    }

    #[test]
    fn load_schema_arg_accepts_inline_json_and_file_and_rejects_garbage() {
        assert_eq!(load_schema_arg("{\"type\":\"object\"}").unwrap(), json!({"type":"object"}));
        let dir = std::env::temp_dir().join(format!("close-schema-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.json");
        std::fs::write(&p, "{\"type\":\"array\",\"items\":{\"type\":\"string\"}}").unwrap();
        assert_eq!(load_schema_arg(p.to_str().unwrap()).unwrap()["type"], "array");
        assert!(load_schema_arg("not-a-file.json").is_err());
        assert!(load_schema_arg("").is_err());
        std::fs::write(&p, "{bad").unwrap();
        assert!(load_schema_arg(p.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_instruction_embeds_schema() {
        let txt = structured_instruction(&json!({"type":"object","required":["answer"]}));
        assert!(txt.contains("STRUCTURED OUTPUT CONTRACT"));
        assert!(txt.contains("\"answer\""));
    }
}
