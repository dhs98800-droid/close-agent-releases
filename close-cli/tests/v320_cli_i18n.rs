//! v3.2 / v5.0.0 CLI/TUI language gate.
//!
//! Product decision for 5.0.0: the GUI stays multilingual, but the terminal
//! front end is English-only. These tests keep the same coverage as the old
//! localisation gate and now assert the new product rule:
//!   1. the real binary refuses a bare `close` in English for every locale
//!      environment (CLOSE_LANG / LC_ALL / LC_ALL / LANG), with no CJK output;
//!   2. every library helper the TUI calls (receipt_for_lang,
//!      turn_receipt_text_lang, tool_row_text_lang) resolves to English for
//!      every Lang value and never leaks CJK.

use close_cli::i18n::{self, Lang};
use std::process::{Command, Stdio};

fn bare_close(envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.env_remove("CLOSE_LANG")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env("LANG", "C.UTF-8");
    for (k, v) in envs {
        cmd.env(k, v);
    }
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

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3040..=0x30FF).contains(&u)
            || (0x3400..=0x4DBF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0xAC00..=0xD7AF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
    })
}

#[test]
fn bare_close_refuses_in_english_by_default() {
    let (code, stdout, stderr) = bare_close(&[]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "refusal belongs on stderr: {stdout}");
    assert!(stderr.contains("close: no subcommand"), "stderr: {stderr}");
    assert!(stderr.contains("close --help"), "stderr: {stderr}");
    assert!(stderr.contains("interactive interface"), "stderr: {stderr}");
    assert!(!has_cjk(&stderr), "English refusal must have no CJK: {stderr}");
}

#[test]
fn bare_close_stays_english_for_every_close_lang_and_locale_env() {
    // Every locale code the old catalogue knew now resolves to the English
    // refusal; no environment value may make the CLI print another language.
    for code in ["en", "zh", "zh_CN", "ja", "ko", "de", "fr", "es", "pt", "ru"] {
        let (exit, stdout, stderr) = bare_close(&[("CLOSE_LANG", code)]);
        assert_eq!(exit, 2, "[{code}] exit code; stderr={stderr}");
        assert!(stdout.is_empty(), "[{code}] stdout must stay empty");
        assert!(
            stderr.contains("close: no subcommand"),
            "[{code}] CLOSE_LANG must not translate the refusal; stderr: {stderr}"
        );
        assert!(stderr.contains("interactive interface"), "[{code}] missing English hint");
        assert!(!has_cjk(&stderr), "[{code}] CJK leaked into CLI output: {stderr}");
    }
}

#[test]
fn lang_env_with_region_and_encoding_still_resolves_to_english() {
    // LANG / LC_ALL values that used to select ja/de/fr/ko translations now
    // select the same English string.
    for envs in [
        vec![("LANG", "ja_JP.UTF-8")],
        vec![("LANG", "zh_CN.UTF-8")],
        vec![("LANG", "de_DE.UTF-8")],
        vec![("LC_ALL", "fr_FR.UTF-8"), ("LANG", "ja_JP.UTF-8")],
        vec![("CLOSE_LANG", "ko"), ("LC_ALL", "fr_FR.UTF-8")],
    ] {
        let (_, _, stderr) = bare_close(&envs);
        assert!(
            stderr.contains("close: no subcommand"),
            "env {envs:?} must stay English -> {stderr}"
        );
        assert!(!has_cjk(&stderr), "env {envs:?} leaked CJK -> {stderr}");
    }
}

#[test]
fn library_receipts_and_tool_rows_are_english_for_every_language() {
    let calls = [("read_file", 10u64), ("run_shell", 20), ("web_search", 30)];
    let legacy = close_cli::tool_row::receipt_for(&calls);
    assert_eq!(legacy, "viewed 1 files, ran 1 commands, 1 searches");
    assert!(!has_cjk(&legacy));
    for lang in Lang::ALL {
        let receipt = close_cli::tool_row::receipt_for_lang(lang, &calls);
        assert_eq!(
            receipt, legacy,
            "locale {} must resolve the receipt to English",
            lang.code()
        );
        assert!(!has_cjk(&receipt), "locale {} leaked CJK: {receipt}", lang.code());
    }

    assert_eq!(close_cli::tool_row::turn_receipt_text(0), "");
    assert_eq!(close_cli::tool_row::turn_receipt_text(1_200), "1s total");
    assert_eq!(close_cli::tool_row::turn_receipt_text(475_000), "7m 55s total");
    for lang in Lang::ALL {
        assert_eq!(close_cli::tool_row::turn_receipt_text_lang(lang, 1_200), "1s total");
        assert_eq!(close_cli::tool_row::turn_receipt_text_lang(lang, 475_000), "7m 55s total");
        assert_eq!(close_cli::tool_row::turn_receipt_text_lang(lang, 0), "");
    }

    let args = r#"{"path":"work/notes.txt"}"#;
    let row_en = close_cli::tool_row::tool_row_text_lang("en", "read_file", args, true, None);
    assert_eq!(row_en, "Read file notes.txt");
    assert!(!has_cjk(&row_en));
    // Every language argument — including the old "zh" table name — now
    // resolves to the same English row.
    for table in ["zh", "ja", "ko", "de", "fr", "es", "pt", "ru"] {
        let row = close_cli::tool_row::tool_row_text_lang(table, "read_file", args, true, None);
        assert_eq!(row, row_en, "table {table} must resolve to English");
        assert!(!has_cjk(&row), "table {table} leaked CJK: {row}");
    }
    // The legacy signature is English too.
    assert_eq!(
        close_cli::tool_row::tool_row_text("read_file", args, true, None),
        row_en
    );
    for l in Lang::ALL {
        assert_eq!(l.tool_table(), "en");
        assert_eq!(
            i18n::detect_with(|name| if name == "CLOSE_LANG" {
                Some(l.code().to_string())
            } else {
                None
            }),
            Lang::En
        );
        for key in ["tui.plan", "tui.picker.title", "tui.status.stopped", "automation.title"] {
            assert_eq!(i18n::t(l, key), i18n::t(Lang::En, key), "{key} for {}", l.code());
            assert!(!has_cjk(&i18n::t(l, key)));
        }
    }
    assert_eq!(i18n::detect(), Lang::En);
}
