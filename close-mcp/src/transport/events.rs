//! Incremental parser for the `text/event-stream` wire format (W3C SSE).
//!
//! Both HTTP transports consume it: the deprecated HTTP+SSE transport reads one
//! long-lived stream, and Streamable HTTP may answer a single POST with a short
//! stream. Sharing the parser keeps the two paths honest.

/// One dispatched SSE event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Event {
    /// The `event:` field. `None` means the default event type, "message".
    pub event: Option<String>,
    /// All `data:` lines of the event, joined with a newline.
    pub data: String,
    /// The last `id:` field seen for this event.
    pub id: Option<String>,
    /// A `retry:` reconnection hint, in milliseconds.
    pub retry_ms: Option<u64>,
}

impl Event {
    /// The event type, defaulting to "message" as the SSE spec requires.
    pub fn name(&self) -> &str {
        self.event.as_deref().unwrap_or("message")
    }
}

/// A line-at-a-time SSE parser.
///
/// Feed every raw line (terminator stripped) to [`EventParser::push_line`]; it
/// returns an event on each blank line. A stream that ends without the final
/// blank line is flushed with [`EventParser::finish`].
#[derive(Debug, Default)]
pub struct EventParser {
    event: Option<String>,
    data: Vec<String>,
    id: Option<String>,
    retry_ms: Option<u64>,
}

impl EventParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one line. Returns the completed event when the line is blank.
    pub fn push_line(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            return self.dispatch();
        }
        // A line starting with ':' is a comment; servers use it as a keep-alive.
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            // A bare field name with no colon has an empty value.
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            "retry" => {
                if let Ok(ms) = value.trim().parse::<u64>() {
                    self.retry_ms = Some(ms);
                }
            }
            // Unknown fields must be ignored, per the spec.
            _ => {}
        }
        None
    }

    /// Flush an event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Option<Event> {
        self.dispatch()
    }

    fn dispatch(&mut self) -> Option<Event> {
        let data = std::mem::take(&mut self.data).join("\n");
        let event = self.event.take();
        let id = self.id.take();
        let retry_ms = self.retry_ms.take();
        if data.is_empty() && event.is_none() {
            return None;
        }
        Some(Event { event, data, id, retry_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(text: &str) -> Vec<Event> {
        let mut p = EventParser::new();
        let mut out = Vec::new();
        for line in text.lines() {
            if let Some(ev) = p.push_line(line) {
                out.push(ev);
            }
        }
        if let Some(ev) = p.finish() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn parses_the_endpoint_event_of_the_legacy_handshake() {
        let evs = parse_all("event: endpoint\ndata: /messages?sessionId=abc123\n\n");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].name(), "endpoint");
        assert_eq!(evs[0].data, "/messages?sessionId=abc123");
    }

    #[test]
    fn joins_multiple_data_lines_and_keeps_inner_colons() {
        let evs = parse_all("event: message\ndata: {\"a\":1,\ndata: \"b\":2}\n\n");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data, "{\"a\":1,\n\"b\":2}");
    }

    #[test]
    fn comments_and_unknown_fields_are_ignored() {
        let evs = parse_all(": keep-alive\nfoo: bar\ndata: x\n\n");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].event, None, "no event: field means the default type");
        assert_eq!(evs[0].name(), "message");
        assert_eq!(evs[0].data, "x");
    }

    #[test]
    fn carries_id_and_retry_hints() {
        let evs = parse_all("id: 42\nretry: 1500\ndata: y\n\n");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].id.as_deref(), Some("42"));
        assert_eq!(evs[0].retry_ms, Some(1500));
    }

    #[test]
    fn a_blank_line_without_data_is_not_an_event() {
        assert!(parse_all("\n\n\n").is_empty());
    }

    #[test]
    fn finish_flushes_an_unterminated_event() {
        let mut p = EventParser::new();
        assert!(p.push_line("event: endpoint").is_none());
        assert!(p.push_line("data: /m").is_none());
        let ev = p.finish().expect("unterminated event must still be delivered");
        assert_eq!(ev.name(), "endpoint");
        assert_eq!(ev.data, "/m");
    }
}
