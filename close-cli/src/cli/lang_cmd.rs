use super::*;
use crate::i18n::{self, Lang};
use super::LangAction;

/// `close lang` - view, export, import, enable and reset display dictionaries.
/// The English dictionary is the single built-in source; a custom dictionary
/// with the same schema (docs/i18n.md) overlays it and missing keys fall back
/// to English. The GUI settings page and the TUI /language command call the
/// same store (`close_core::i18n`).
pub(super) fn cmd_lang(action: Option<LangAction>) -> anyhow::Result<()> {
    let lang = Lang::En;
    match action.unwrap_or(LangAction::Status) {
        LangAction::Status => {
            print_status();
            Ok(())
        }
        LangAction::List => {
            let status = i18n::current_status();
            if status.installed.is_empty() {
                println!("{}", i18n::tf(lang, "lang.listEmpty", &[("dir", &status.dir)]));
            } else {
                println!("{}", i18n::t(lang, "lang.installed"));
                for item in &status.installed {
                    println!("  {} ({}, {} keys)", item.name, item.locale, item.keys);
                }
            }
            Ok(())
        }
        LangAction::Export { file } => {
            let json = i18n::builtin_dictionary_json();
            match file {
                Some(path) => {
                    if let Some(parent) = std::path::Path::new(&path).parent() {
                        if !parent.as_os_str().is_empty() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    std::fs::write(&path, json)?;
                    println!("{}", i18n::tf(lang, "lang.exported", &[("path", &path)]));
                }
                None => print!("{json}"),
            }
            Ok(())
        }
        LangAction::Import {
            file,
            name,
            no_activate,
        } => {
            let dict = close_core::i18n::import_file(
                std::path::Path::new(&file),
                name.as_deref(),
                !no_activate,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            i18n::reload();
            let display_name = name.unwrap_or_else(|| {
                std::path::Path::new(&file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("dictionary")
                    .trim_end_matches(".json")
                    .to_string()
            });
            let active = if no_activate {
                " (not enabled)"
            } else {
                " and enabled"
            };
            println!(
                "{}",
                i18n::tf(
                    lang,
                    "lang.imported",
                    &[
                        ("name", &display_name),
                        ("title", &dict.name),
                        ("keys", &dict.strings.len().to_string()),
                        ("active", active),
                    ],
                )
            );
            if !no_activate {
                println!("{}", i18n::tf(lang, "lang.activated", &[("name", &display_name)]));
            }
            Ok(())
        }
        LangAction::Use { spec } => {
            let name = close_core::i18n::use_name_or_file(&spec).map_err(|e| anyhow::anyhow!("{e}"))?;
            i18n::reload();
            println!("{}", i18n::tf(lang, "lang.activated", &[("name", &name)]));
            Ok(())
        }
        LangAction::Reset => {
            close_core::i18n::reset().map_err(|e| anyhow::anyhow!("{e}"))?;
            i18n::reload();
            println!("{}", i18n::t(lang, "lang.reset"));
            Ok(())
        }
    }
}

fn print_status() {
    let lang = Lang::En;
    let status = i18n::current_status();
    println!("{}", i18n::t(lang, "lang.title"));
    let source = match status.source.as_str() {
        "env" => i18n::t(lang, "lang.source.env"),
        "active" => i18n::t(lang, "lang.source.active"),
        _ => i18n::t(lang, "lang.source.builtin"),
    };
    println!(
        "  {}",
        i18n::tf(
            lang,
            "lang.current",
            &[
                ("name", &status.name),
                ("locale", &status.locale),
                ("source", &source),
                ("keys", &status.keys.to_string()),
            ],
        )
    );
    if let Some(path) = &status.path {
        println!("  path: {path}");
    }
    println!("  {}", i18n::tf(lang, "lang.dir", &[("dir", &status.dir)]));
    if status.installed.is_empty() {
        println!("  {}", i18n::t(lang, "lang.none"));
    } else {
        println!("  {}", i18n::t(lang, "lang.installed"));
        for item in &status.installed {
            println!("    {} ({}, {} keys)", item.name, item.locale, item.keys);
        }
    }
    if let Some(err) = &status.error {
        println!("  {}", i18n::tf(lang, "lang.error", &[("error", err)]));
    }
}
