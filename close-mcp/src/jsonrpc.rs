//! Minimal JSON-RPC 2.0 types used by the MCP client and server.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    pub fn new(id: i64, method: &str, params: Option<Value>) -> Self {
        Self { jsonrpc: "2.0".into(), id: Some(Value::from(id)), method: method.into(), params }
    }
    pub fn notification(method: &str, params: Option<Value>) -> Self {
        Self { jsonrpc: "2.0".into(), id: None, method: method.into(), params }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: Option<Value>, result: Value) -> Self {
        Self { jsonrpc: "2.0".into(), id, result: Some(result), error: None }
    }
    pub fn err(id: Option<Value>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError { code, message: message.into(), data: None }),
        }
    }

    /// Parse one wire line into either a Response (has id) or an incoming Request.
    pub fn parse(line: &str) -> anyhow::Result<Wire> {
        let v: Value = serde_json::from_str(line)?;
        if v.get("method").is_some() {
            Ok(Wire::Request(serde_json::from_value(v)?))
        } else {
            Ok(Wire::Response(serde_json::from_value(v)?))
        }
    }
}

#[derive(Debug, Clone)]
pub enum Wire {
    Request(Request),
    Response(Response),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_request_with_id() {
        let r = Request::new(1, "tools/list", None);
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains("\"jsonrpc\":\"2.0\""));
        assert!(s.contains("\"method\":\"tools/list\""));
        assert!(!s.contains("params"));
    }

    #[test]
    fn notification_omits_id() {
        let n = Request::notification("notifications/initialized", None);
        assert!(serde_json::to_string(&n).unwrap().find("\"id\"").is_none());
    }

    #[test]
    fn parses_response_and_request_wire() {
        let resp = r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#;
        match Response::parse(resp).unwrap() {
            Wire::Response(r) => assert_eq!(r.id, Some(Value::from(7))),
            _ => panic!("expected response"),
        }
        let req = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        match Response::parse(req).unwrap() {
            Wire::Request(r) => assert_eq!(r.method, "ping"),
            _ => panic!("expected request"),
        }
    }
}
