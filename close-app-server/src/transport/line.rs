//! Newline-delimited JSON over stdin/stdout: one [`crate::ClientMessage`] or
//! [`crate::ServerMessage`] per line.
//!
//! This is the shape every editor integration and every pipe-based front end
//! expects: no length prefixes, no framing library, one JSON object per line. The
//! reader tolerates both LF and CRLF and skips blank lines, so a terminal that
//! appends a stray newline cannot desynchronise the stream.
//!
//! The type is generic over its reader and writer so a test can drive it over a
//! byte buffer; [`stdio`] attaches it to the real process pipes.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use super::{Result, Transport, TransportError};
use crate::{ClientMessage, ServerMessage};

/// The line terminator this platform's console emits.
///
/// Unix consoles end a line with LF; Windows consoles end a line with CRLF, and
/// writing CRLF there keeps a human who tails the pipe from seeing one long line.
/// The reader accepts either form on both platforms: `read_until` splits on LF and
/// the parser trims a trailing CR, so a session can be moved between platforms
/// without renegotiating anything.
#[cfg(unix)]
pub const LINE_TERMINATOR: &str = "\n";

/// The line terminator this platform's console emits.
///
/// The Windows half of the pair above; see it for why the two differ and why
/// reading is unaffected.
#[cfg(not(unix))]
pub const LINE_TERMINATOR: &str = "\r\n";

/// A transport that writes one JSON message per line and reads the same.
pub struct LineTransport<R, W> {
    reader: BufReader<R>,
    writer: W,
    scratch: Vec<u8>,
}

impl<R, W> LineTransport<R, W>
where
    R: AsyncRead + Unpin,
{
    /// Wrap a reader and a writer.
    ///
    /// The reader is buffered here, because a line-oriented protocol would
    /// otherwise read byte by byte.
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            scratch: Vec::new(),
        }
    }
}

/// One complete line's worth of bytes → a command, or `None` for a blank line.
fn parse_line(bytes: &[u8]) -> Result<Option<ClientMessage>> {
    let text = std::str::from_utf8(bytes).map_err(|err| TransportError::Malformed {
        message: format!("frame is not UTF-8: {err}"),
    })?;
    let text = text.trim_end_matches(['\r', '\n']);
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(text)
        .map(Some)
        .map_err(|err| TransportError::Malformed {
            message: err.to_string(),
        })
}

impl<R, W> LineTransport<R, W> {
    /// Consume the transport, returning the writer.
    ///
    /// A test uses this to inspect the exact bytes the peer would have received;
    /// the reader is dropped with the buffered state.
    pub fn into_writer(self) -> W {
        self.writer
    }
}

impl LineTransport<tokio::io::Stdin, tokio::io::Stdout> {
    /// Attach the transport to this process's stdin and stdout.
    ///
    /// Anything the server logs must go to stderr, or it would corrupt the stream.
    pub fn stdio() -> Self {
        Self::new(tokio::io::stdin(), tokio::io::stdout())
    }
}

impl<R, W> Transport for LineTransport<R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        let json = serde_json::to_string(&msg).map_err(|err| TransportError::Encode {
            message: err.to_string(),
        })?;
        self.writer.write_all(json.as_bytes()).await?;
        self.writer.write_all(LINE_TERMINATOR.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// v3.0.3 B-07: cancellation safe.
    ///
    /// The server now races this future against its approval tick, so a dropped
    /// `recv` must not eat a partial frame. `read_until` is NOT cancellation
    /// safe (its bytes live in a local), so the buffer is the transport's: a
    /// cancelled read leaves whatever arrived in `scratch`, and the next call
    /// resumes at the first untouched byte. `AsyncReadExt::read` itself is
    /// documented as cancellation safe.
    async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        loop {
            if let Some(pos) = self.scratch.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.scratch.drain(..=pos).collect();
                if let Some(msg) = parse_line(&line)? {
                    return Ok(Some(msg));
                }
                continue;
            }
            let mut chunk = [0u8; 8192];
            let read = self.reader.read(&mut chunk).await?;
            if read == 0 {
                // EOF: a final frame without its newline is still a frame.
                if self.scratch.is_empty() {
                    return Ok(None);
                }
                let tail = std::mem::take(&mut self.scratch);
                return match parse_line(&tail)? {
                    Some(msg) => Ok(Some(msg)),
                    None => Ok(None),
                };
            }
            self.scratch.extend_from_slice(&chunk[..read]);
        }
    }
}
