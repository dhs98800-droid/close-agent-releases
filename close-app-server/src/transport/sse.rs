//! Server-Sent Events framing: one `data: <json>` frame per message.
//!
//! The writer matches the shipped `/api/events` stream. The reader is more
//! permissive (comments, `event:`, `id:`, CRLF, multi-line data), because a proxy
//! may add lines this crate did not write.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use super::{Result, Transport, TransportError};
use crate::{ClientMessage, ServerMessage};

/// The bytes one message occupies on an SSE stream.
pub fn encode_frame(message: &ServerMessage) -> Result<String> {
    let json = serde_json::to_string(message).map_err(|err| TransportError::Encode {
        message: err.to_string(),
    })?;
    Ok(format!("data: {json}\n\n"))
}

/// Parse one accumulated SSE block (the text between blank lines).
///
/// Several `data:` lines are joined with `\n`, as the SSE specification says; an
/// empty block returns `None`.
pub fn decode_block(block: &str) -> Result<Option<ClientMessage>> {
    let mut data = String::new();
    for line in block.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        }
        // event:, id:, retry: carry framing metadata this protocol does not use.
    }
    if data.is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<ClientMessage>(&data)
        .map(Some)
        .map_err(|err| TransportError::Malformed {
            message: err.to_string(),
        })
}

/// An SSE-framed stream pair.
pub struct SseTransport<R, W> {
    reader: BufReader<R>,
    writer: W,
    scratch: Vec<u8>,
    /// v3.0.3 B-07: the block being assembled, kept across a cancelled recv.
    block: String,
}

impl<R, W> SseTransport<R, W>
where
    R: AsyncRead + Unpin,
{
    /// Wrap a reader and a writer.
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            scratch: Vec::new(),
            block: String::new(),
        }
    }
}

impl<R, W> Transport for SseTransport<R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        let frame = encode_frame(&msg)?;
        self.writer.write_all(frame.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// v3.0.3 B-07: cancellation safe, for the same reason as
    /// [super::line::LineTransport::recv]. The partial line AND the partial SSE
    /// block live in `self`, so the approval tick dropping this future cannot
    /// lose half a frame.
    async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        loop {
            if let Some(pos) = self.scratch.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.scratch.drain(..=pos).collect();
                let line = std::str::from_utf8(&line).map_err(|err| {
                    TransportError::Malformed {
                        message: format!("frame is not UTF-8: {err}"),
                    }
                })?;
                if line == "\n" || line == "\r\n" {
                    if self.block.is_empty() {
                        continue;
                    }
                    let block = std::mem::take(&mut self.block);
                    let parsed = decode_block(&block)?;
                    if parsed.is_some() {
                        return Ok(parsed);
                    }
                    continue;
                }
                self.block.push_str(line);
                continue;
            }
            let mut chunk = [0u8; 8192];
            let read = self.reader.read(&mut chunk).await?;
            if read == 0 {
                if self.block.trim().is_empty() {
                    return Ok(None);
                }
                let block = std::mem::take(&mut self.block);
                return decode_block(&block);
            }
            self.scratch.extend_from_slice(&chunk[..read]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentMode, ProtocolVersion};

    #[test]
    fn frames_use_one_data_line_and_a_blank_line_like_the_gui() {
        let frame = encode_frame(&ServerMessage::MessageDelta {
            turn_id: "t".to_string(),
            seq: 2,
            text: "hi".to_string(),
        })
        .expect("encode");
        assert!(frame.starts_with("data: {"));
        assert!(frame.ends_with("\n\n"));
        assert_eq!(frame.matches("\n\n").count(), 1);
        assert!(!frame.contains("event:") && !frame.contains("id:"));
    }

    #[test]
    fn comments_event_fields_and_multiline_data_are_tolerated() {
        let block = ": keep-alive\nevent: hello\nid: 7\ndata: {\"type\":\"set_mode\",\ndata: \"mode\":\"plan\"}\n";
        let message = decode_block(block).expect("parse").expect("one message");
        assert_eq!(
            message,
            ClientMessage::SetMode {
                id: None,
                mode: AgentMode::Plan,
            }
        );
        let _ = ProtocolVersion::new(1, 1);
    }
}
