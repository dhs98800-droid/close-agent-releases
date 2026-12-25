//! Close Agent desktop shell entry point.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;

#[cfg(target_os = "windows")]
fn suppress_windows_error_dialogs() {
    // SEM_NOGPFAULTERRORBOX = 0x0002 - Disable the "program has stopped working" dialog
    // SEM_FAILCRITICALERRORS = 0x0001 - Disable critical error dialogs
    #[link(name = "kernel32")]
    extern "system" {
        fn SetErrorMode(uMode: u32) -> u32;
    }
    const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;
    unsafe {
        SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS);
    }
}

/// Install a panic hook that writes crash details to
/// %LOCALAPPDATA%\Close\crash.log (Release-crash debugging, P7).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_dir = close_core::journal::data_root();
        let _ = std::fs::create_dir_all(&log_dir);
        let path = log_dir.join("crash.log");
        let msg = info.to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".to_string());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(
                f,
                "[{}] panic at {location}\n{msg}\n---\n",
                close_gui::now_iso()
            );
        }
    }));
}

fn main() {
    // Suppress Windows error dialogs (GPF, critical errors) - errors go to logs/model instead
    #[cfg(target_os = "windows")]
    suppress_windows_error_dialogs();
    install_panic_hook();
    close_app_lib::run();
}