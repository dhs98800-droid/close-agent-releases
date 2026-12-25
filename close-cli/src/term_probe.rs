//! Bounded probe for the terminal's default colours (`OSC 10` / `OSC 11`).
//!
//! Same technique as the reference TUI's `terminal_probe::default_colors`: ask the
//! terminal what its foreground and background actually are, and give up after
//! a short deadline. The answer is what lets `style` pick a readable palette
//! instead of guessing from `COLORFGBG`, which most terminals never set.
//!
//! Why this matters: on a dark terminal without `COLORFGBG`, the previous
//! heuristic concluded "light", painted `#1d1d1f` body text, and the result had
//! a contrast ratio of 1.01 against `#1e1e1e` — invisible. Probing removes the
//! guess.
//!
//! The probe is silent on failure: no reply, no tty, a terminal that does not
//! implement the query, or a timeout all collapse into `None`, and `style`
//! falls back to the terminal's own default colours.

use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// How long to wait for both replies. the reference implementation uses the same budget, for the same
/// reason: long enough for a slow terminal, short enough that a terminal which
/// ignores the query does not stall startup.
pub const TIMEOUT: Duration = Duration::from_millis(250);

const QUERY: &[u8] = b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultColors {
    pub fg: Option<(u8, u8, u8)>,
    pub bg: Option<(u8, u8, u8)>,
}

/// Ask the terminal for its default foreground and background.
///
/// `None` means "no answer" — never an error the caller has to handle.
pub fn default_colors(timeout: Duration) -> Option<DefaultColors> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    let raw = crossterm::terminal::enable_raw_mode().is_ok();
    let colors = query(timeout);
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    colors
}

/// Unix: read the reply straight off the tty through a duplicated descriptor.
///
/// `dup`/`poll`/`read` are Unix calls. Everything they buy is bounded and
/// optional, so the non-Unix build answers `None` instead of carrying a
/// platform shim: `style` then falls back to the terminal's own default
/// colours, which is the same path a Unix terminal takes when it ignores the
/// query. Guessing is what produced the 1.01-contrast palette this probe
/// exists to remove, so "no probe" must mean "no assumption", not "assume
/// light".
#[cfg(unix)]
fn query(timeout: Duration) -> Option<DefaultColors> {
    use std::io::Write;

    let mut stdout = std::io::stdout();
    stdout.write_all(QUERY).ok()?;
    stdout.flush().ok()?;

    // Duplicate stdin so the reply is read straight off the tty without going
    // through a buffered reader we would have to put back.
    let fd = std::io::stdin().as_raw_fd();
    let dup = unsafe { libc::dup(fd) };
    if dup < 0 {
        return None;
    }

    let deadline = Instant::now() + timeout;
    let mut buffer: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 128];
    let mut colors = None;

    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !readable(dup, left) {
            break;
        }
        let n = unsafe {
            libc::read(dup, chunk.as_mut_ptr().cast::<libc::c_void>(), chunk.len())
        };
        if n <= 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..n as usize]);
        colors = parse(&buffer);
        // A foreground is enough to stop early; the background is what the
        // palette mostly needs, but terminating on either keeps this bounded.
        if colors.is_some_and(|c| c.fg.is_some() || c.bg.is_some()) {
            // Give the second reply a short grace period before giving up on it.
            if colors.is_some_and(|c| c.bg.is_some()) {
                break;
            }
        }
    }

    unsafe { libc::close(dup) };
    colors
}

/// Windows has no `poll`; the console does not answer OSC 10/11 anyway, so the
/// probe is not attempted there (see the note on the Unix `query` above).
#[cfg(not(unix))]
fn query(_timeout: Duration) -> Option<DefaultColors> {
    None
}

#[cfg(unix)]
fn readable(fd: i32, timeout: Duration) -> bool {
    let mut poll: libc::pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    unsafe { libc::poll(&mut poll, 1, ms) > 0 }
}

fn parse(buffer: &[u8]) -> Option<DefaultColors> {
    let fg = parse_slot(buffer, 10);
    let bg = parse_slot(buffer, 11);
    if fg.is_none() && bg.is_none() {
        None
    } else {
        Some(DefaultColors { fg, bg })
    }
}

/// Find `ESC ] <slot> ; rgb:…` and decode the three components.
fn parse_slot(buffer: &[u8], slot: u8) -> Option<(u8, u8, u8)> {
    let needle = format!("\x1b]{slot};rgb:");
    let at = find(buffer, needle.as_bytes())?;
    let start = at + needle.len();
    // The payload ends at BEL or ST (`ESC \`).
    let mut end = start;
    while end < buffer.len() {
        if buffer[end] == 0x07 {
            break;
        }
        if buffer[end] == 0x1b && buffer.get(end + 1) == Some(&b'\\') {
            break;
        }
        end += 1;
    }
    let payload = std::str::from_utf8(&buffer[start..end]).ok()?;
    let mut parts = payload.split('/');
    let r = component(parts.next()?)?;
    let g = component(parts.next()?)?;
    let b = component(parts.next()?)?;
    Some((r, g, b))
}

/// One X11 colour component: 1–4 hex digits, scaled to 8 bits.
fn component(s: &str) -> Option<u8> {
    let s = s.trim();
    if s.is_empty() || s.len() > 4 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    let max = (1u32 << (4 * s.len() as u32)) - 1;
    Some(((v * 255 + max / 2) / max) as u8)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_scale_from_every_width() {
        assert_eq!(component("f"), Some(255));
        assert_eq!(component("0"), Some(0));
        assert_eq!(component("ff"), Some(255));
        assert_eq!(component("8000"), Some(128));
        assert_eq!(component("eeee"), Some(238));
        assert_eq!(component("1111"), Some(17));
        // Five digits is not a colour component.
        assert_eq!(component("fffff"), None);
    }

    #[test]
    fn a_reply_is_decoded_from_either_terminator() {
        let bel = b"\x1b]11;rgb:1e1e/1e1e/1e1e\x07";
        assert_eq!(parse(bel).and_then(|c| c.bg), Some((30, 30, 30)));

        let st = b"\x1b]11;rgb:0000/0000/0000\x1b\\";
        assert_eq!(parse(st).and_then(|c| c.bg), Some((0, 0, 0)));
    }

    #[test]
    fn both_slots_are_read_from_one_buffer() {
        let buffer =
            b"\x1b]10;rgb:eeee/eeee/eeee\x1b\\\x1b]11;rgb:1111/1111/1111\x07";
        let colors = parse(buffer).expect("both replies");
        assert_eq!(colors.fg, Some((238, 238, 238)));
        assert_eq!(colors.bg, Some((17, 17, 17)));
    }

    #[test]
    fn an_unrelated_sequence_is_not_a_reply() {
        // A DA1 reply, or any other OSC, must not be mistaken for a colour.
        assert_eq!(parse(b"\x1b[?64;1;2c"), None);
        assert_eq!(parse(b"\x1b]4;1;rgb:ffff/0000/0000\x07"), None);
    }
}
