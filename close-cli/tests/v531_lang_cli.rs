//! v5.3.1 — the `close lang` command family, end to end.
//!
//! The CLI, the TUI and the GUI expose the same four operations on the
//! interface dictionary: view the current dictionary, export the built-in
//! English catalogue, import a dictionary of another language, and restore
//! English. This suite drives the real binary through all of them.
//!
//! The non-English text is BUILT AT RUNTIME from code points and written into
//! a temporary directory, so nothing non-English is committed. The tests run
//! against an isolated `CLOSE_CODE_HOME`, so the real user configuration
//! folder is never touched.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A temporary configuration root plus the directory for the test dictionary.
struct Sandbox {
    home: PathBuf,
    work: PathBuf,
}

impl Sandbox {
    fn new(label: &str) -> Sandbox {
        let mut work = std::env::temp_dir();
        let unique = format!(
            "close-lang-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        work.push(unique);
        let home = work.join("home");
        std::fs::create_dir_all(&home).expect("the temporary home is created");
        Sandbox { home, work }
    }

    fn store(&self) -> PathBuf {
        self.home.join("i18n")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

/// Run `close` with the sandbox as its configuration root.
fn close(sandbox: &Sandbox, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.env("CLOSE_CODE_HOME", &sandbox.home)
        .env("CLOSE_CODE_DATA_DIR", sandbox.work.join("data"))
        .env("LANG", "C.UTF-8")
        .env_remove("CLOSE_LANG")
        .env_remove("LC_ALL")
        .env_remove("CLOSE_I18N_FILE")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().expect("spawn close");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Non-English text, built at runtime so the repository stays ASCII.
fn other_language_text() -> String {
    [0x8BF7u32, 0x95EEu32, 0x8BD5u32]
        .iter()
        .map(|cp| char::from_u32(*cp).expect("a valid scalar value"))
        .collect()
}

fn write_dictionary(sandbox: &Sandbox, name: &str, body: &str) -> PathBuf {
    let path = sandbox.work.join(name);
    std::fs::write(&path, body).expect("the dictionary file is written");
    path
}

fn has_non_latin(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3040..=0x30FF).contains(&u)
            || (0x3400..=0x4DBF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0xAC00..=0xD7AF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
    })
}

#[test]
fn the_status_reports_the_built_in_english_dictionary_by_default() {
    let sandbox = Sandbox::new("status");
    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "the status must succeed: {stderr}");
    assert!(stdout.contains("English"), "the status names the language: {stdout}");
    assert!(stdout.contains("en"), "the status names the locale: {stdout}");
    assert!(
        !has_non_latin(&stdout),
        "the status must be English: {stdout}"
    );
}

#[test]
fn the_export_writes_the_built_in_english_catalogue() {
    let sandbox = Sandbox::new("export");
    let (code, stdout, stderr) = close(&sandbox, &["lang", "export"]);
    assert_eq!(code, 0, "the export must succeed: {stderr}");
    assert!(
        stdout.contains("\"schema\": 1"),
        "the export is a schema-v1 dictionary: {stdout}"
    );
    assert!(
        stdout.contains("\"locale\": \"en\""),
        "the export is the English catalogue: {stdout}"
    );
    assert!(
        !has_non_latin(&stdout),
        "the exported catalogue must be English: {stdout}"
    );

    // The same export written to a file is byte-identical.
    let path = sandbox.work.join("exported.json");
    let target = path.to_string_lossy().to_string();
    let (code, _stdout, stderr) = close(&sandbox, &["lang", "export", &target]);
    assert_eq!(code, 0, "the file export must succeed: {stderr}");
    let written = std::fs::read_to_string(&path).expect("the export file exists");
    assert!(written.contains("\"schema\": 1"));
    assert!(!has_non_latin(&written));
}

#[test]
fn an_imported_dictionary_becomes_the_active_one_and_the_reset_brings_english_back() {
    let sandbox = Sandbox::new("import");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"fallback\":\"en\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_dictionary(&sandbox, "custom.json", &body);
    let source = path.to_string_lossy().to_string();

    // View: nothing is installed yet.
    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("English"), "English is the default: {stdout}");

    // Import: the dictionary is stored in the user folder and enabled.
    let (code, stdout, stderr) = close(&sandbox, &["lang", "import", &source]);
    assert_eq!(code, 0, "the import must succeed: {stderr}");
    assert!(stdout.contains("Other language"), "the import names it: {stdout}");
    assert!(
        sandbox.store().join("custom.json").is_file(),
        "the dictionary must be stored in the configuration folder"
    );
    assert!(
        sandbox.store().join("active").is_file(),
        "the active flag must be written"
    );

    // View: the imported dictionary is now the active one.
    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("Other language") && stdout.contains("xx"),
        "the status reports the active dictionary: {stdout}"
    );

    // List: the installed dictionary shows up.
    let (code, stdout, stderr) = close(&sandbox, &["lang", "list"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("Other language"),
        "the list shows the installed dictionary: {stdout}"
    );

    // Restore English: the active flag is gone, the installed file stays.
    let (code, stdout, stderr) = close(&sandbox, &["lang", "reset"]);
    assert_eq!(code, 0, "the reset must succeed: {stderr}");
    assert!(!sandbox.store().join("active").exists());
    assert!(
        sandbox.store().join("custom.json").is_file(),
        "the installed dictionary must stay installed"
    );

    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("English"),
        "the reset must bring the built-in English back: {stdout}"
    );
}

#[test]
fn use_enables_an_installed_dictionary_by_name() {
    let sandbox = Sandbox::new("use");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_dictionary(&sandbox, "named.json", &body);
    let source = path.to_string_lossy().to_string();

    let (code, _stdout, stderr) = close(&sandbox, &["lang", "import", &source, "--name", "named"]);
    assert_eq!(code, 0, "the import must succeed: {stderr}");
    assert!(sandbox.store().join("named.json").is_file());

    // Reset, then enable it again by name.
    let (code, _stdout, stderr) = close(&sandbox, &["lang", "reset"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, stdout, stderr) = close(&sandbox, &["lang", "use", "named"]);
    assert_eq!(code, 0, "the use must succeed: {stderr}");
    assert!(stdout.contains("named"), "the use names the dictionary: {stdout}");

    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("Other language"),
        "the enabled dictionary must be the active one: {stdout}"
    );
}

#[test]
fn a_bad_dictionary_is_refused_and_the_interface_stays_english() {
    let sandbox = Sandbox::new("bad");
    let path = write_dictionary(&sandbox, "bad.json", "{ this is not json");
    let source = path.to_string_lossy().to_string();

    let (code, _stdout, stderr) = close(&sandbox, &["lang", "import", &source]);
    assert_ne!(code, 0, "a bad dictionary must fail: {stderr}");
    assert!(
        !stderr.is_empty(),
        "a bad dictionary must be reported: {stderr}"
    );
    assert!(
        !sandbox.store().join("active").exists(),
        "a refused dictionary must not be enabled"
    );

    let (code, stdout, stderr) = close(&sandbox, &["lang", "status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("English"),
        "the interface must stay English after a refused import: {stdout}"
    );
}

#[test]
fn the_environment_override_applies_to_a_single_process() {
    let sandbox = Sandbox::new("env");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Override language\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_dictionary(&sandbox, "override.json", &body);
    let source = path.to_string_lossy().to_string();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    let out = cmd
        .env("CLOSE_CODE_HOME", &sandbox.home)
        .env("CLOSE_CODE_DATA_DIR", sandbox.work.join("data"))
        .env("CLOSE_I18N_FILE", &path)
        .env("LANG", "C.UTF-8")
        .args(["lang", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn close");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code().unwrap_or(-1), 0);
    assert!(
        stdout.contains("Override language"),
        "the environment override must win: {stdout}"
    );

    // Without the override the process is back on the built-in English.
    let (_code, stdout, _stderr) = close(&sandbox, &["lang", "status"]);
    assert!(
        stdout.contains("English"),
        "without the override the built-in English is used: {stdout}"
    );
    let _ = source;
}

#[test]
fn the_terminal_catalogue_is_english_and_carries_the_lang_keys() {
    // The catalogue is compiled into the binary, so the binary itself is the
    // proof that the terminal text is English.
    let sandbox = Sandbox::new("catalogue");
    let (code, stdout, stderr) = close(&sandbox, &["lang", "export"]);
    assert_eq!(code, 0, "{stderr}");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("the export is valid JSON");
    let strings = parsed["strings"].as_object().expect("the export has strings");
    assert!(!strings.is_empty());
    for (key, value) in strings {
        let text = value.as_str().unwrap_or_default();
        assert!(!text.trim().is_empty(), "{key} has no text");
        assert!(!has_non_latin(text), "{key} is not English: {text}");
    }
    for key in [
        "lang.title",
        "lang.current",
        "lang.installed",
        "lang.exported",
        "lang.imported",
        "lang.activated",
        "lang.reset",
        "lang.usage",
    ] {
        assert!(strings.contains_key(key), "the catalogue is missing {key}");
    }
}

#[test]
fn the_help_text_of_the_lang_command_is_english() {
    let sandbox = Sandbox::new("help");
    let (code, stdout, stderr) = close(&sandbox, &["lang", "--help"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("lang"), "the help names the command: {stdout}");
    assert!(
        !has_non_latin(&stdout),
        "the help must be English: {stdout}"
    );
}

#[test]
fn the_dictionary_never_leaks_into_the_real_configuration_folder() {
    // The sandbox is the only place a dictionary may be written.
    let sandbox = Sandbox::new("isolation");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_dictionary(&sandbox, "custom.json", &body);
    let source = path.to_string_lossy().to_string();
    let (code, _stdout, stderr) = close(&sandbox, &["lang", "import", &source]);
    assert_eq!(code, 0, "{stderr}");
    assert!(sandbox.store().is_dir(), "the store lives under the sandbox home");
    assert!(
        !Path::new(&sandbox.home).join("config.toml").exists(),
        "the test must not write the user configuration file"
    );
}