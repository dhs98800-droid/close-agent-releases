//! v3.2 CLI/TUI i18n end-to-end gate.
//!
//! Two layers:
//!   1. the real binary refuses a bare `close` without a TTY in the language the
//!      environment asks for (CLOSE_LANG / LC_ALL / LANG), with English as the
//!      fallback and the pre-v3.2 English text preserved byte for byte;
//!   2. the library helpers the TUI calls (receipt_for_lang, turn_receipt_text_lang,
//!      tool_row_text_lang) produce localized sentences and never leak Chinese
//!      into an English/non-zh locale.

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

#[test]
fn bare_close_refuses_in_english_by_default() {
    let (code, stdout, stderr) = bare_close(&[]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "refusal belongs on stderr: {stdout}");
    assert!(stderr.contains("close: no subcommand"), "stderr: {stderr}");
    assert!(stderr.contains("close --help"), "stderr: {stderr}");
    assert!(stderr.contains("interactive interface"), "stderr: {stderr}");
    // The English fallback must have no CJK at all.
    assert!(!stderr.chars().any(|c| (0x3040..=0x9FFF).contains(&(c as u32))));
}

#[test]
fn bare_close_follows_close_lang_and_locale_env_in_all_nine_languages() {
    let cases: [(&str, &str, &str); 9] = [
        ("en", "no subcommand", "close: no subcommand"),
        ("zh", "未指定子命令", "未指定子命令"),
        ("ja", "サブコマンドがありません", "サブコマンドがありません"),
        ("ko", "하위 명령이 없습니다", "하위 명령이 없습니다"),
        ("de", "kein Unterbefehl", "kein Unterbefehl"),
        ("fr", "aucune sous-commande", "aucune sous-commande"),
        ("es", "falta el subcomando", "falta el subcomando"),
        ("pt", "nenhum subcomando", "nenhum subcomando"),
        ("ru", "не указана подкоманда", "не указана подкоманда"),
    ];
    for (code, needle, full) in cases {
        let (exit, stdout, stderr) = bare_close(&[("CLOSE_LANG", code)]);
        assert_eq!(exit, 2, "[{code}] exit code; stderr={stderr}");
        assert!(stdout.is_empty(), "[{code}] stdout must stay empty");
        assert!(stderr.contains(needle), "[{code}] missing {needle:?} in stderr: {stderr}");
        assert!(stderr.contains(full), "[{code}] full sentence missing");
        if code != "en" {
            assert!(
                !stderr.contains("close: no subcommand"),
                "[{code}] fell back to English instead of translating"
            );
        }
    }
}

#[test]
fn lang_env_with_region_and_encoding_selects_the_translation() {
    // LANG=ja_JP.UTF-8 / de_DE.UTF-8 / pt_BR.UTF-8 must resolve like CLOSE_LANG.
    let (_, _, ja) = bare_close(&[("LANG", "ja_JP.UTF-8")]);
    assert!(ja.contains("サブコマンドがありません"), "LANG=ja_JP.UTF-8 -> {ja}");
    let (_, _, de) = bare_close(&[("LANG", "de_DE.UTF-8")]);
    assert!(de.contains("kein Unterbefehl"), "LANG=de_DE.UTF-8 -> {de}");
    // LC_ALL outranks LANG.
    let (_, _, fr) = bare_close(&[("LC_ALL", "fr_FR.UTF-8"), ("LANG", "ja_JP.UTF-8")]);
    assert!(fr.contains("aucune sous-commande"), "LC_ALL=fr_FR outranks LANG -> {fr}");
    // Explicit CLOSE_LANG outranks LC_ALL.
    let (_, _, ko) = bare_close(&[("CLOSE_LANG", "ko"), ("LC_ALL", "fr_FR.UTF-8")]);
    assert!(ko.contains("하위 명령이 없습니다"), "CLOSE_LANG=ko outranks LC_ALL -> {ko}");
}

#[test]
fn library_receipts_and_tool_rows_are_localized_without_zh_leak() {
    let calls = [("read_file", 10u64), ("run_shell", 20), ("web_search", 30)];
    let zh = close_cli::tool_row::receipt_for_lang(Lang::Zh, &calls);
    assert_eq!(zh, close_cli::tool_row::receipt_for(&calls), "zh must equal legacy");
    assert_eq!(zh, "查看 1 个文件，执行 1 条命令，搜索 1 次");
    let en = close_cli::tool_row::receipt_for_lang(Lang::En, &calls);
    assert_eq!(en, "viewed 1 files, ran 1 commands, 1 searches");
    assert!(!en.chars().any(|c| (0x3400..=0x9FFF).contains(&(c as u32))));
    let ja = close_cli::tool_row::receipt_for_lang(Lang::Ja, &calls);
    assert!(ja.contains("1 件のファイルを表示") && ja.contains("1 件のコマンドを実行"), "{ja}");
    let de = close_cli::tool_row::receipt_for_lang(Lang::De, &calls);
    assert!(de.contains("1 Dateien angesehen") && de.contains("1 Befehle ausgeführt"), "{de}");

    assert_eq!(close_cli::tool_row::turn_receipt_text_lang(Lang::Zh, 1_200), "共执行 1 秒");
    assert_eq!(close_cli::tool_row::turn_receipt_text_lang(Lang::En, 1_200), "1s total");
    assert_eq!(close_cli::tool_row::turn_receipt_text_lang(Lang::Ja, 1_200), "合計 1 秒");
    assert_eq!(close_cli::tool_row::turn_receipt_text_lang(Lang::Fr, 475_000), "total 7 min 55 s");
    assert_eq!(close_cli::tool_row::turn_receipt_text_lang(Lang::Ru, 0), "");

    let args = r#"{"path":"work/notes.txt"}"#;
    let row_zh = close_cli::tool_row::tool_row_text_lang("zh", "read_file", args, true, None);
    assert_eq!(row_zh, "已读取文件 notes.txt");
    let row_en = close_cli::tool_row::tool_row_text_lang("en", "read_file", args, true, None);
    assert_eq!(row_en, "Read file notes.txt");
    assert!(!row_en.chars().any(|c| (0x3400..=0x9FFF).contains(&(c as u32))));
    // The legacy signature stays on the zh table for GUI/CLI parity tests.
    assert_eq!(close_cli::tool_row::tool_row_text("read_file", args, true, None), row_zh);
    // Lang::tool_table routes every non-zh locale to the English table.
    for l in Lang::ALL {
        assert_eq!(l.tool_table(), if l == Lang::Zh { "zh" } else { "en" });
        assert_eq!(i18n::detect_with(|name| if name == "CLOSE_LANG" { Some(l.code().to_string()) } else { None }), l);
    }
}
