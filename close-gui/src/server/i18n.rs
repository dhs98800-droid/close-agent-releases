use super::*;

use serde_json::Value;
use std::collections::BTreeMap;

/// v5.3.1: the built-in English GUI dictionary (schema v1), compiled in.
/// It is the single English catalogue for the web UI; the file lives at
/// close-gui/web/lang/en.json and is documented in docs/i18n.md.
pub(super) const EN_DICTIONARY_JSON: &str = include_str!("../../web/lang/en.json");

fn english_map() -> BTreeMap<String, String> {
    close_core::i18n::Dictionary::parse(EN_DICTIONARY_JSON)
        .map(|d| d.strings)
        .unwrap_or_default()
}

fn status_json(st: &close_core::i18n::DictionaryStatus) -> Value {
    let installed: Vec<Value> = st
        .installed
        .iter()
        .map(|item| {
            serde_json::json!({
                "name": item.name,
                "locale": item.locale,
                "keys": item.keys,
                "file": item.file,
            })
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "schema": close_core::i18n::SCHEMA_VERSION,
        "fallback": "en",
        "active": st.active,
        "source": st.source,
        "name": st.name,
        "locale": st.locale,
        "path": st.path,
        "keys": st.keys,
        "dir": st.dir,
        "error": st.error,
        "installed": installed,
    })
}

fn effective_response() -> (Value, close_core::i18n::DictionaryStatus) {
    let base = english_map();
    let base_len = base.len();
    let (strings, st) = close_core::i18n::effective(base, base_len);
    let map: serde_json::Map<String, Value> = strings
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    let payload = serde_json::json!({
        "ok": true,
        "schema": close_core::i18n::SCHEMA_VERSION,
        "locale": "en",
        "fallback": "en",
        "strings": Value::Object(map),
        "status": status_json(&st),
    });
    (payload, st)
}

/// GET /api/i18n/status - current dictionary, source, key count, installed list.
pub(super) async fn api_i18n_status() -> Response {
    let base_len = english_map().len();
    let st = close_core::i18n::status(base_len);
    let mut body = status_json(&st);
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "english_keys".into(),
            Value::Number(serde_json::Number::from(base_len as u64)),
        );
    }
    Json(body).into_response()
}

/// GET /api/i18n/bootstrap - effective strings (English overlaid with the
/// active custom dictionary) for the web client. Missing custom keys keep
/// their English value.
pub(super) async fn api_i18n_bootstrap() -> Response {
    let (payload, _) = effective_response();
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        payload.to_string(),
    )
        .into_response()
}

/// GET /api/i18n/export - download the built-in English GUI dictionary.
pub(super) async fn api_i18n_export() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"close-agent-en.json\"",
            ),
        ],
        EN_DICTIONARY_JSON,
    )
        .into_response()
}

/// POST /api/i18n/import - body { name, activate?, dictionary } where
/// dictionary is a schema-v1 object or its raw JSON text. Stores the dictionary
/// in the user folder and (by default) enables it immediately.
pub(super) async fn api_i18n_import(Json(req): Json<Value>) -> Response {
    let raw = match req.get("dictionary") {
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Object(_)) => v.to_string(),
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "missing_dictionary",
                "body must carry a \"dictionary\" object or JSON string",
            )
        }
    };
    let name = req
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "custom".to_string());
    let activate = req.get("activate").and_then(|v| v.as_bool()).unwrap_or(true);
    let dict = match close_core::i18n::import_json(&name, &raw, activate) {
        Ok(d) => d,
        Err(e) => {
            return error_response(StatusCode::BAD_REQUEST, "bad_dictionary", &e);
        }
    };
    let stored_name = close_core::i18n::validate_name(&name).unwrap_or(name);
    let (_, st) = effective_response();
    let mut body = status_json(&st);
    if let Some(obj) = body.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
        obj.insert("name".into(), Value::String(stored_name));
        obj.insert("keys".into(), Value::Number(serde_json::Number::from(dict.strings.len() as u64)));
        obj.insert("enabled".into(), Value::Bool(activate));
    }
    Json(body).into_response()
}

/// POST /api/i18n/activate - body { name } enables an installed dictionary.
pub(super) async fn api_i18n_activate(Json(req): Json<Value>) -> Response {
    let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    if name.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing_name", "name is required");
    }
    if let Err(e) = close_core::i18n::activate(name) {
        return error_response(StatusCode::BAD_REQUEST, "unknown_dictionary", &e);
    }
    let (_, st) = effective_response();
    Json(status_json(&st)).into_response()
}

/// POST /api/i18n/reset - drop the active flag and return to built-in English.
pub(super) async fn api_i18n_reset() -> Response {
    if let Err(e) = close_core::i18n::reset() {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "reset_failed", &e);
    }
    let (_, st) = effective_response();
    Json(status_json(&st)).into_response()
}
