//! The decoration contract (`docs/CLI-STYLE.md`).
//!
//! These run the real binary. The point is not that ANSI appears — it is that
//! ANSI *never* appears when nobody is watching (a pipe, a file, `TERM=dumb`),
//! because every one of these commands is something people script against.

use std::process::{Command, Stdio};

fn close() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_close"));
    // v3.0 R13-B: hermetic HOME.
    //
    // These tests exercise styling, not configuration, but they used to read the
    // developer's own ~/.close-code/config.toml — which now holds keychain
    // references, so every run asked the login keychain for five keys and printed
    // the (correct) "entry missing" errors under a pipe that must be plain. A test
    // must not depend on the machine's keychain; tests that want a specific HOME
    // still set it afterwards, and that override wins.
    let home = std::env::temp_dir().join(format!("close-cli-style-home-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    c.env("HOME", &home);
    // v3.1.1: a test that inherits the runner's isolated CLOSE_CODE_HOME /
    // CLOSE_CODE_DATA_DIR would read that shared config/data instead of the
    // fresh temp HOME each case sets up. Isolate both explicitly.
    c.env_remove("CLOSE_CODE_HOME");
    c.env_remove("CLOSE_CODE_DATA_DIR");
    c
}

fn run(mut cmd: Command) -> (i32, String, String) {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn close");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_args(args: &[&str]) -> (i32, String, String) {
    let mut cmd = close();
    cmd.args(args);
    run(cmd)
}

/// Visible columns of a line, ignoring escapes and counting CJK as two.
fn width(line: &str) -> usize {
    let mut w = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c2) {
                        break;
                    }
                }
            }
            continue;
        }
        let cp = c as u32;
        let wide = matches!(cp,
            0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6);
        w += if wide { 2 } else { 1 };
    }
    w
}

#[test]
fn no_command_emits_ansi_when_stdout_is_a_pipe() {
    // `usage` is included even though it needs a database: a missing database
    // is an error, and an error must be plain too.
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["models", "list"],
        vec!["providers"],
        vec!["tools"],
        vec!["plugin", "list"],
        vec!["self-test"],
        vec!["usage"],
    ] {
        let (code, stdout, stderr) = run_args(&args);
        let all = format!("{stdout}{stderr}");
        assert!(
            !all.contains('\x1b'),
            "`close {}` wrote ANSI to a pipe (exit {code}):\n{all}",
            args.join(" ")
        );
    }
}

#[test]
fn a_first_run_keeps_logs_off_stdout() {
    // With no config on disk, `providers` logs a WARN. That line used to be
    // printed to stdout with ANSI: it broke the pipe guarantee and would have
    // corrupted `--json`. The warning must still be visible — on stderr.
    let dir = std::env::temp_dir().join(format!("close-fresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp home");

    let mut cmd = close();
    cmd.args(["providers"]).env("HOME", &dir);
    let (code, stdout, stderr) = run(cmd);
    assert_eq!(code, 0, "providers failed: {stderr}");
    assert!(!stdout.contains('\x1b'), "stdout carried ANSI: {stdout:?}");
    assert!(
        !stdout.contains("WARN"),
        "a log line landed on stdout: {stdout:?}"
    );
    assert!(
        stderr.contains("WARN"),
        "the warning should still be reported, on stderr: {stderr:?}"
    );
}

#[test]
fn term_dumb_disables_colour_even_on_a_terminal() {
    // No pty here, so the assertion is about the environment switch: a dumb
    // terminal must not get colour, and the check must not depend on isatty.
    let mut cmd = close();
    cmd.args(["models", "list"]).env("TERM", "dumb");
    let (_, stdout, _) = run(cmd);
    assert!(!stdout.contains('\x1b'), "TERM=dumb produced colour");
}

#[test]
fn a_header_keeps_the_count_next_to_the_label() {
    let (code, stdout, _) = run_args(&["models", "list"]);
    let first = stdout.lines().next().unwrap_or_default();
    assert_eq!(code, 0, "models list failed: {stdout}");
    assert!(
        first.starts_with("models list"),
        "the head must open with the command path: {first:?}"
    );
    assert!(
        first.trim_end().ends_with("profiles"),
        "the head must carry the count: {first:?}"
    );
    // v1.1.10: the count used to be pushed to the right edge, which on a
    // 100-column terminal left an 80-column hole. the reference implementation puts it next to the
    // label; so do we. The behavioural half (label first, count present) is
    // unchanged — only the position moved.
    assert!(
        first.contains("· "),
        "the count must be introduced by the middot separator: {first:?}"
    );
    assert!(
        width(first) < 60,
        "the head must not stretch to the window edge: {first:?}"
    );
}

#[test]
fn no_line_exceeds_the_default_width() {
    // 80 columns is what a pipe gets. A hardcoded `{:<32}` column is what
    // pushed this past the edge before v1.1.10.
    for args in [
        vec!["models", "list"],
        vec!["providers"],
        vec!["tools"],
        vec!["self-test"],
    ] {
        let (_, stdout, _) = run_args(&args);
        for line in stdout.lines() {
            assert!(
                width(line) <= 80,
                "`close {}` overflowed 80 columns ({}): {line:?}",
                args.join(" "),
                width(line)
            );
        }
    }
}

#[test]
fn help_fits_the_window_at_every_width() {
    // `term_width` alone was not enough: clap wraps the description column at
    // `term_width - indent` but lets the last word run past the edge, so
    // `--help` measured 44 / 62 / 83 columns in 40 / 60 / 80 column windows.
    // The decorator now passes `width - 6`. This pins the result, because the
    // overflow is invisible unless you happen to look at a narrow terminal.
    for w in [40usize, 60, 80, 100, 120] {
        let mut cmd = close();
        cmd.arg("--help").env("COLUMNS", w.to_string());
        let (code, stdout, _) = run(cmd);
        assert_eq!(code, 0, "`--help` must exit 0 at COLUMNS={w}");
        for line in stdout.lines() {
            assert!(
                width(line) <= w,
                "`--help` overflowed {w} columns ({}) at COLUMNS={w}: {line:?}",
                width(line)
            );
        }
    }
}

#[test]
fn the_three_line_error_wraps_in_a_narrow_window() {
    // The "nothing configured" block ends in a 95-column hint. Hand-wrapped it
    // spilled out of a 40-column terminal, so both continuation lines go
    // through `note`, which wraps. The block is on stderr and exits 3.
    let dir = std::env::temp_dir().join(format!("close-noprov-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp home");

    let mut cmd = close();
    cmd.args(["ask", "hi"]).env("HOME", &dir).env("COLUMNS", "40");
    let (code, _stdout, stderr) = run(cmd);
    assert_eq!(code, 3, "an unconfigured run must exit 3: {stderr}");
    assert!(stderr.contains("hint:"), "the next step is missing: {stderr}");
    for line in stderr.lines() {
        // The log line carries a timestamp and is not ours to format.
        if line.contains("WARN") {
            continue;
        }
        assert!(
            width(line) <= 40,
            "the error block overflowed 40 columns ({}): {line:?}",
            width(line)
        );
    }
}

#[test]
fn a_narrow_terminal_is_respected_at_40_and_60() {
    // A hint is a command to copy, so it wraps instead of being cut; a table
    // shrinks column by column. Either way nothing may exceed the window.
    for cols in ["40", "60"] {
        for args in [vec!["models", "list"], vec!["providers"], vec!["--help"]] {
            let mut cmd = close();
            cmd.args(&args).env("COLUMNS", cols);
            let (_, stdout, _) = run(cmd);
            for line in stdout.lines() {
                assert!(
                    width(line) <= cols.parse::<usize>().unwrap(),
                    "`close {}` at COLUMNS={cols} overflowed ({}): {line:?}",
                    args.join(" "),
                    width(line)
                );
            }
        }
    }
}

#[test]
fn a_hint_wraps_instead_of_being_cut() {
    // `close models add --name … --base-url …` cannot fit in 40 columns; cutting
    // it with `…` would leave a command nobody can run.
    let dir = std::env::temp_dir().join(format!("close-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp home");
    let mut cmd = close();
    cmd.args(["models", "list"])
        .env("HOME", &dir)
        .env("COLUMNS", "40");
    let (_, stdout, _) = run(cmd);
    assert!(
        stdout.contains("hint:"),
        "the empty state must name a next step: {stdout}"
    );
    // Wrapping shows up as the whole sentence still being there once the line
    // breaks are undone. Truncation would lose the tail — and a hint whose URL
    // is cut to `https://…` is a command that cannot be run, so the assertion
    // names the full URL rather than accepting an ellipsis.
    let joined = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        joined.contains(
            "hint: close models add --name work --model gpt-4o \
             --base-url https://api.openai.com/v1"
        ),
        "the hint was cut instead of wrapped: {joined}"
    );
    assert!(
        !joined.contains('…'),
        "a runnable hint must not be abbreviated: {joined}"
    );
    assert!(
        stdout.lines().count() > 1,
        "at 40 columns the hint must occupy more than one line: {stdout}"
    );
    for line in stdout.lines() {
        assert!(width(line) <= 40, "wrapped hint still overflows: {line:?}");
    }
}

#[test]
fn tools_uses_prompt_blocks_and_all_shows_more() {
    let (_, short, _) = run_args(&["tools"]);
    let (_, long, _) = run_args(&["tools", "--all"]);
    // v1.1.10: `⏺`/`⎿` (the old a terminal coding agent pair) became `›`/`└`, which is
    // what current the reference implementation uses. A block still opens with a glyph and still
    // carries a marked continuation line; only the glyphs changed.
    assert!(short.contains('›'), "a block must open with the prompt glyph: {short}");
    assert!(short.contains('└'), "a block must carry a continuation line: {short}");
    let short_len: usize = short.chars().count();
    let long_len: usize = long.chars().count();
    assert!(
        long_len > short_len,
        "--all must print more than the default ({long_len} vs {short_len})"
    );
}

#[test]
fn help_is_decorated_but_still_parseable() {
    let (code, stdout, stderr) = run_args(&["--help"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Usage:"), "clap's template must survive");
    // v1.1.10: one brand line in the reference TUI's grammar (`>_ Name (vX)`), not the
    // two-line name+tagline that read like an installer banner.
    assert!(
        stdout.starts_with(">_ Close Agent (v") && stdout.contains(close_core::CORE_VERSION),
        "the wordmark must open the help: {stdout}"
    );
    assert!(stdout.contains("examples"), "the examples block is missing");
    assert!(
        stdout.lines().count() <= 62,
        "help grew past the 62-line budget: {}",
        stdout.lines().count()
    );
}

#[test]
fn a_wrong_flag_is_refused_with_a_next_step_on_stderr_only() {
    let (code, stdout, stderr) = run_args(&["--badflag"]);
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stdout.is_empty(), "a refusal belongs on stderr: {stdout}");
    assert!(stderr.contains("unexpected argument"), "stderr: {stderr}");
}

/// The one test that needs a real terminal. `script` allocates a pty, which is
/// the only way to see what `isatty` reports; if it is unavailable the test
/// says so instead of passing silently.
///
/// Unix only: `script` is the pty helper, and Windows has none of the two
/// syntaxes below.
#[cfg(unix)]
#[test]
fn a_real_terminal_gets_colour_and_no_color_takes_it_away() {
    let bin = env!("CARGO_BIN_EXE_close");
    let run_pty = |args: &[&str], envs: &[(&str, &str)]| -> Option<String> {
        let mut cmd = Command::new("script");
        if cfg!(target_os = "linux") {
            // util-linux takes the command after -c; macOS/BSD take it as
            // trailing argv. Both allocate the pty this test needs.
            let mut line = format!("'{bin}'");
            for a in args {
                line.push(' ');
                line.push('\'');
                line.push_str(a);
                line.push('\'');
            }
            cmd.arg("-q").arg("-c").arg(line).arg("/dev/null");
        } else {
            cmd.arg("-q").arg("/dev/null").arg(bin).args(args);
        }
        cmd.env("COLORTERM", "truecolor")
            .env("TERM", "xterm-256color")
            // v3.0 R13-B: hermetic HOME — this test must not read (or prompt) the
            // developer's login keychain through their real config.toml.
            .env(
                "HOME",
                std::env::temp_dir().join(format!("close-cli-pty-home-{}", std::process::id())),
            )
            .env_remove("NO_COLOR")
            .env_remove("CLOSE_NO_COLOR")
            .env_remove("CLOSE_CODE_HOME")
            .env_remove("CLOSE_CODE_DATA_DIR")
            .stdin(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };

    let Some(coloured) = run_pty(&["models", "list"], &[]) else {
        panic!("`script` is not available, so the TTY half of the contract is unverified");
    };
    assert!(
        coloured.contains('\x1b'),
        "a terminal must get colour, got: {coloured:?}"
    );

    let Some(plain) = run_pty(&["--no-color", "models", "list"], &[]) else {
        panic!("`script` is not available");
    };
    assert!(
        !plain.contains('\x1b'),
        "--no-color must win on a terminal, got: {plain:?}"
    );

    // `--help` is printed by the parser, which colours `Usage:` and the
    // placeholders itself. Turning our own decoration off left 22 sequences
    // behind, so the parser's own choice has to be set too.
    let Some(coloured_help) = run_pty(&["--help"], &[]) else {
        panic!("`script` is not available");
    };
    assert!(
        coloured_help.contains('\x1b'),
        "help on a terminal is allowed to be coloured: {coloured_help:?}"
    );
    let Some(plain_help) = run_pty(&["--no-color", "--help"], &[]) else {
        panic!("`script` is not available");
    };
    assert!(
        !plain_help.contains('\x1b'),
        "--no-color --help still emitted colour, got: {plain_help:?}"
    );
    let Some(env_off_help) = run_pty(&["--help"], &[("CLOSE_NO_COLOR", "1")]) else {
        panic!("`script` is not available");
    };
    assert!(
        !env_off_help.contains('\x1b'),
        "CLOSE_NO_COLOR=1 --help still emitted colour, got: {env_off_help:?}"
    );
}
