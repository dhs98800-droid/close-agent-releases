//! `json_query` - inspect JSON without writing Python.
//!
//! Reads a JSON file (or inline JSON) and evaluates a path such as
//! `$.users[0].name`, `$.items[*].id`, or an RFC 6901 pointer (`/users/0/name`).
//! Actions: get (default), keys, length, type, pretty.

use serde_json::Value;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct JsonQueryTool;

impl Tool for JsonQueryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "json_query".into(),
            description: "Read/query JSON without Python. Provide `path` (a .json file) or \
                `json` (inline text), plus a dot path like $.users[0].name or $.items[*].id \
                (RFC 6901 pointers such as /users/0/name also work). Actions: get (default), \
                keys, length, type, pretty. Read-only; edit JSON with the file tools."
                .into(),
            parameters: crate::tool::object_schema(
                vec![],
                serde_json::json!({
                    "path": { "type": "string", "description": "JSON file to read" },
                    "json": { "type": "string", "description": "Inline JSON text (alternative to path)" },
                    "query": { "type": "string", "description": "Path/pointer (default $ = whole document)" },
                    "action": {
                        "type": "string",
                        "enum": ["get", "keys", "length", "type", "pretty"],
                        "description": "Operation (default get)"
                    },
                    "max_results": { "type": "integer", "minimum": 1, "description": "Cap for wildcard results (default 200)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let doc: Value = if let Some(p) = args.get("path").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
            let bytes = std::fs::read(p).map_err(|e| anyhow::anyhow!("json_query: cannot read {p}: {e}"))?;
            let text = crate::util::decode_text(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            serde_json::from_str(text).map_err(|e| anyhow::anyhow!("json_query: invalid JSON in {p}: {e}"))?
        } else if let Some(s) = args.get("json").and_then(|v| v.as_str()) {
            let s = s.strip_prefix('\u{feff}').unwrap_or(s);
            serde_json::from_str(s).map_err(|e| anyhow::anyhow!("json_query: invalid inline JSON: {e}"))?
        } else {
            return Err(anyhow::anyhow!("json_query: provide 'path' or 'json'"));
        };

        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("get");
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("$");
        let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(200) as usize;

        match action {
            "pretty" => Ok(serde_json::to_string_pretty(&doc).unwrap_or_default()),
            "keys" => {
                let target = select(&doc, query)?;
                match target {
                    Value::Object(m) => Ok(m.keys().cloned().collect::<Vec<_>>().join("\n")),
                    Value::Array(a) => Ok((0..a.len()).map(|i| i.to_string()).collect::<Vec<_>>().join("\n")),
                    other => Err(anyhow::anyhow!("json_query: keys requires an object/array, got {}", type_name(other))),
                }
            }
            "length" => {
                let target = select(&doc, query)?;
                match target {
                    Value::Array(a) => Ok(a.len().to_string()),
                    Value::Object(m) => Ok(m.len().to_string()),
                    Value::String(s) => Ok(s.chars().count().to_string()),
                    other => Err(anyhow::anyhow!("json_query: length is undefined for {}", type_name(other))),
                }
            }
            "type" => Ok(type_name(select(&doc, query)?).to_string()),
            _ => {
                let results = select_all(&doc, query)?;
                if results.is_empty() {
                    return Ok(format!("(no matches for {query})"));
                }
                let mut out = String::new();
                for (i, v) in results.iter().take(max).enumerate() {
                    if i > 0 {
                        out.push('\n');
                    }
                    match v {
                        Value::String(s) => out.push_str(s),
                        Value::Null | Value::Bool(_) | Value::Number(_) => {
                            out.push_str(&v.to_string())
                        }
                        _ => out.push_str(&serde_json::to_string_pretty(v).unwrap_or_default()),
                    }
                }
                if results.len() > max {
                    out.push_str(&format!("\n... ({} more matches truncated)", results.len() - max));
                }
                Ok(out)
            }
        }
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

enum Seg {
    Key(String),
    Index(usize),
    /// P2-88: an RFC 6901 pointer token. Whether it is an object key or an
    /// array index depends on the value it is applied to; converting numeric
    /// tokens to Index up front made "/0" fail on an object with key "0".
    Pointer(String),
    Wildcard,
}

fn parse_path(query: &str) -> anyhow::Result<Vec<Seg>> {
    let mut q = query.trim();
    if q.is_empty() || q == "$" {
        return Ok(Vec::new());
    }
    if q.starts_with('/') {
        // RFC 6901 pointer.
        return q[1..]
            .split('/')
            .map(|part| {
                let part = part.replace("~1", "/").replace("~0", "~");
                Ok(Seg::Pointer(part))
            })
            .collect();
    }
    if q.starts_with('$') {
        q = &q[1..];
    }
    let bytes = q.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                if start == i {
                    return Err(anyhow::anyhow!("json_query: empty path segment"));
                }
                out.push(Seg::Key(q[start..i].to_string()));
            }
            b'[' => {
                let end = q[i..]
                    .find(']')
                    .ok_or_else(|| anyhow::anyhow!("json_query: missing ']'"))?
                    + i;
                let inner = q[i + 1..end].trim();
                if inner == "*" {
                    out.push(Seg::Wildcard);
                } else if (inner.starts_with('"') && inner.ends_with('"'))
                    || (inner.starts_with('\'') && inner.ends_with('\''))
                {
                    out.push(Seg::Key(inner[1..inner.len() - 1].to_string()));
                } else {
                    let n: usize = inner
                        .parse()
                        .map_err(|_| anyhow::anyhow!("json_query: bad array index '{inner}'"))?;
                    out.push(Seg::Index(n));
                }
                i = end + 1;
            }
            _ => {
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                out.push(Seg::Key(q[start..i].to_string()));
            }
        }
    }
    Ok(out)
}

fn select<'a>(doc: &'a Value, query: &str) -> anyhow::Result<&'a Value> {
    let segs = parse_path(query)?;
    let mut cur = doc;
    for seg in &segs {
        cur = match seg {
            Seg::Key(k) => cur
                .get(k)
                .ok_or_else(|| anyhow::anyhow!("json_query: key '{k}' not found"))?,
            Seg::Index(i) => cur
                .get(*i)
                .ok_or_else(|| anyhow::anyhow!("json_query: index {i} out of range"))?,
            Seg::Pointer(tok) => match cur {
                Value::Object(m) => m
                    .get(tok)
                    .ok_or_else(|| anyhow::anyhow!("json_query: key '{tok}' not found"))?,
                Value::Array(a) => {
                    let i: usize = tok
                        .parse()
                        .map_err(|_| anyhow::anyhow!("json_query: bad array index '{tok}'"))?;
                    a.get(i)
                        .ok_or_else(|| anyhow::anyhow!("json_query: index {i} out of range"))?
                }
                other => {
                    return Err(anyhow::anyhow!(
                        "json_query: pointer segment '{tok}' cannot be applied to {}",
                        type_name(other)
                    ))
                }
            },
            Seg::Wildcard => {
                // P2-88: the message named "keys", but keys also goes through
                // select() and rejects a wildcard. Only get supports [*].
                return Err(anyhow::anyhow!(
                    "json_query: wildcard [*] is only valid in action=get (keys/length/type need a single target path)"
                ))
            }
        };
    }
    Ok(cur)
}

fn select_all<'a>(doc: &'a Value, query: &str) -> anyhow::Result<Vec<&'a Value>> {
    let segs = parse_path(query)?;
    let mut cur = vec![doc];
    for seg in &segs {
        let mut next = Vec::new();
        for v in cur {
            match seg {
                Seg::Key(k) => {
                    if let Some(x) = v.get(k) {
                        next.push(x);
                    }
                }
                Seg::Index(i) => {
                    if let Some(x) = v.get(*i) {
                        next.push(x);
                    }
                }
                Seg::Pointer(tok) => match v {
                    Value::Object(m) => {
                        if let Some(x) = m.get(tok) {
                            next.push(x);
                        }
                    }
                    Value::Array(a) => {
                        if let Ok(i) = tok.parse::<usize>() {
                            if let Some(x) = a.get(i) {
                                next.push(x);
                            }
                        }
                    }
                    _ => {}
                },
                Seg::Wildcard => match v {
                    Value::Array(a) => next.extend(a.iter()),
                    Value::Object(m) => next.extend(m.values()),
                    _ => {}
                },
            }
        }
        cur = next;
    }
    Ok(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Value {
        serde_json::json!({
            "users": [{"name": "Ada", "age": 36}, {"name": "Bob", "age": 40}],
            "meta": {"count": 2}
        })
    }

    #[test]
    fn dot_and_pointer_paths() {
        assert_eq!(select(&doc(), "$.users[0].name").unwrap(), &Value::String("Ada".into()));
        assert_eq!(select(&doc(), "/meta/count").unwrap(), &serde_json::json!(2));
    }

    #[test]
    fn wildcard_selects_all() {
        let d = doc();
        let vals = select_all(&d, "$.users[*].name").unwrap();
        assert_eq!(vals.len(), 2);
        assert_eq!(vals[1], &Value::String("Bob".into()));
    }

    #[test]
    fn tool_actions() {
        let t = JsonQueryTool;
        let out = t
            .run(serde_json::json!({
                "json": "{\"a\":[1,2,3]}",
                "query": "$.a",
                "action": "length"
            }))
            .unwrap();
        assert_eq!(out, "3");
        let keys = t
            .run(serde_json::json!({"json": "{\"a\":1,\"b\":2}", "action": "keys"}))
            .unwrap();
        assert!(keys.contains('a') && keys.contains('b'));
    }

    #[test]
    fn rejects_missing_source() {
        assert!(JsonQueryTool.run(serde_json::json!({})).is_err());
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-88: a numeric RFC 6901 token was forced to Index even on an object,
    /// so "/0" could never reach an object key named "0".
    #[test]
    fn p2_88_pointer_numeric_token_resolves_object_keys_too() {
        let d = serde_json::json!({"0": "zero", "name": "n", "users": [{"name": "Ada"}]});
        assert_eq!(select(&d, "/0").unwrap(), &Value::String("zero".into()));
        assert_eq!(select(&d, "/users/0/name").unwrap(), &Value::String("Ada".into()));
        let out = JsonQueryTool
            .run(serde_json::json!({"json": "{\"0\":\"zero\"}", "query": "/0"}))
            .unwrap();
        assert_eq!(out, "zero");
    }

    /// P2-88: the wildcard error claimed keys works, but keys also rejects it.
    #[test]
    fn p2_88_wildcard_error_names_only_the_working_action() {
        let err = JsonQueryTool
            .run(serde_json::json!({
                "json": "{\"a\":[1,2]}",
                "query": "$.a[*]",
                "action": "keys"
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("only valid in action=get"), "{err}");
        assert!(!err.contains("get/keys"), "{err}");
    }
}
