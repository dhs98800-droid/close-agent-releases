//! `fetch_page` - fetch a single URL and return its status + readable text.
//!
//! The `web_search` tool also fetches URLs, but a dedicated `fetch_page` tool
//! gives the model a first-class, unambiguous way to verify a locally served
//! page (e.g. `http://127.0.0.1:8000/index.html`) returns HTTP 200 and
//! contains the expected markers (CRAFT_LOOP verification step).

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// What an HTTP status means for the CALLER (T-P1-27).
///
/// `None` for 2xx. Everything else says what the body in the reply actually is,
/// because "the status is on a line somewhere" was not enough: an error page was
/// read as page content, and a redirect that ran out of hops looked like a page
/// that simply had no text.
pub(crate) fn status_note(status: u16) -> Option<String> {
    match status {
        200..=299 => None,
        300..=399 => Some(format!(
            "redirect_not_followed: true (status {status}) — the redirect chain hit the hop limit, so this body is the redirect response, NOT the page it points at. Fetch the final URL directly."
        )),
        400..=499 => Some(format!(
            "http_error: true (status {status}) — this body is the SERVER'S ERROR RESPONSE for the request, not the content you asked for. Read it as the error it is; do not treat it as page text."
        )),
        500..=599 => Some(format!(
            "http_error: true (status {status}) — the server failed. This body is its error page, not content."
        )),
        _ => Some(format!("unexpected_status: {status} — this is not a normal page response.")),
    }
}

/// Fetch a single page and surface its HTTP status + readable main text.
pub struct FetchPageTool;

impl Tool for FetchPageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fetch_page".into(),
            description: "Fetch a single URL and return its status, title and readable text. \
                Use this to verify a locally served page (e.g. http://127.0.0.1:PORT/index.html) returns 200 \
                and contains the expected markers. Also supports JSON/REST calls: method, headers, body/json, \
                timeout_secs. Args: url (required)."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["url"],
                serde_json::json!({
                    "url": { "type": "string", "description": "The URL to fetch" },
                    "method": { "type": "string", "description": "HTTP method (default GET): GET/POST/PUT/PATCH/DELETE/HEAD" },
                    "headers": { "type": "object", "description": "Optional request headers, e.g. {\"Authorization\":\"Bearer ...\"}" },
                    "body": { "type": "string", "description": "Raw request body (non-GET)" },
                    "json": { "description": "JSON request body (non-GET); sets Content-Type: application/json" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "description": "Request timeout (default 15, max 120)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if url.is_empty() {
            return Err(anyhow::anyhow!("fetch_page: missing 'url' argument"));
        }
        // v3.0 R8-H4 + R13-A: the ONE egress gate. http/https only, no cloud
        // metadata, no literal private ranges, and in strict mode only the allow
        // list — all decided in `net`, with the refusal naming the host and the
        // config line that would allow it.
        crate::net::check("tool:fetch_page", url)?;
        let timeout = args.get("timeout_secs").and_then(|v| v.as_u64()).unwrap_or(15).clamp(1, 120);
        let client = crate::net::blocking_builder_for("tool:fetch_page", url)
            .timeout(std::time::Duration::from_secs(timeout))
            .user_agent(crate::tools::web_search::user_agent())
            .build()?;

        let method = args
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("GET")
            .to_uppercase();
        let has_headers = args.get("headers").and_then(|v| v.as_object()).map(|o| !o.is_empty()).unwrap_or(false);
        let body = args.get("body").and_then(|v| v.as_str());
        let json_body = args.get("json");
        let is_plain_get = method == "GET" && !has_headers && body.is_none() && json_body.is_none();
        if is_plain_get {
            // Preserve the original readable-text behavior for ordinary fetches.
            return crate::tools::web_search::fetch_page(&client, url);
        }

        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| anyhow::anyhow!("fetch_page: unsupported HTTP method '{method}'"))?;
        let mut req = client.request(m, url);
        if let Some(h) = args.get("headers").and_then(|v| v.as_object()) {
            for (k, v) in h {
                if let Some(s) = v.as_str() {
                    req = req.header(k, s);
                }
            }
        }
        if let Some(j) = json_body {
            req = req.json(j);
        } else if let Some(b) = body {
            req = req.body(b.to_string());
        }
        // v3.0 R13-A: a refused redirect is reported with the host and the fix,
        // not with reqwest's "error following redirect" alone.
        let resp = req
            .send()
            .map_err(|e| anyhow::anyhow!("fetch_page: {}", crate::net::explain(&e)))?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        // T-P2-55: a failed body read was swallowed into an empty string, so a
        // truncated or aborted response looked like a page with no content, and
        // the decode was unconditional lossy (a UTF-8 page with one bad byte
        // came back with U+FFFD and no warning).
        let bytes = resp
            .bytes()
            .map_err(|e| anyhow::anyhow!("fetch_page: the response body could not be read: {e}"))?;
        let lossy = std::str::from_utf8(&bytes).is_err();
        let text = String::from_utf8_lossy(&bytes);
        let body = if content_type.contains("json") {
            serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or_else(|| text.to_string())
        } else {
            text.to_string()
        };
        // Cap the response so a giant payload cannot flood the context window.
        let max_chars = 64_000;
        let (body, truncated) = if body.chars().count() > max_chars {
            (body.chars().take(max_chars).collect::<String>(), true)
        } else {
            (body, false)
        };
        // T-P1-27: a 4xx/5xx was rendered exactly like a 200 — the status was a
        // line in the text and nothing else, so an error page read as content.
        // A 3xx that survived the redirect limit is the same trap: the body is
        // the redirect response, not the destination. Both now carry a banner
        // that names what the body actually is.
        let mut out = format!("url: {url}\nstatus: {status}\ncontent_type: {content_type}\n");
        if lossy {
            out.push_str("encoding: the body is NOT valid UTF-8; undecodable bytes were replaced with U+FFFD. Set `headers` with the site's charset if the text looks wrong.\n");
        }
        if let Some(banner) = status_note(status.as_u16()) {
            out.push_str(&banner);
            out.push('\n');
        }
        out.push_str("content:\n");
        out.push_str(&body);
        if truncated {
            out.push_str("\n...(truncated: the response is larger than 64000 characters)");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-P1-27: only a 2xx is a plain success. Everything else must say what the
    /// body actually is — an error page read as content is the defect.
    #[test]
    fn a_non_2xx_status_is_named_in_the_reply() {
        assert!(status_note(200).is_none());
        assert!(status_note(204).is_none());
        assert!(status_note(301)
            .expect("a hop-limited redirect")
            .contains("redirect_not_followed"));
        let not_found = status_note(404).expect("404 must be flagged");
        assert!(not_found.contains("http_error: true"), "{not_found}");
        assert!(not_found.contains("ERROR RESPONSE"), "{not_found}");
        let server = status_note(503).expect("503 must be flagged");
        assert!(server.contains("http_error: true"), "{server}");
        assert!(status_note(100).is_some(), "an unexpected status is never silent");
    }
}