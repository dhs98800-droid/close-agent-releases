//! v3.0 R10-A3: the tab strip must not paint outside the panel.
//!
//! The defect: with enough tabs the strip grew past #ws-tabs and drew over the
//! panel's right edge ("穿膜"), and the + — the last child of the scrolling
//! strip — could be scrolled out of reach.
//!
//! Geometry cannot be asserted in the DOM shim (no layout engine), so this
//! suite measures the REAL thing: headless Chrome loads
//! `web/tests/tabs-geometry.html`, which mounts the shipped
//! `workspace.css` and `ws-tabs.js` unchanged in a panel pinned to 600px, opens
//! 8 tabs, and writes the measured rectangles into `#out`. The assertions
//! below are the acceptance criteria, in numbers.
//!
//! Chrome is required on purpose: a suite that silently skipped when the
//! layout engine is missing would pass while the bug shipped, which is the
//! exact failure mode this round is about.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Chrome refuses to share one profile directory between two processes, and
/// cargo runs the three tests of this file in parallel: one profile per call,
/// one Chrome at a time.
static SERIAL: Mutex<()> = Mutex::new(());
static SEQ: AtomicU64 = AtomicU64::new(0);

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/web");

fn chrome() -> PathBuf {
    if let Ok(p) = std::env::var("CLOSE_CHROME") {
        return PathBuf::from(p);
    }
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        // The Windows runner image ships Chrome and Edge in these two places.
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return PathBuf::from(c);
        }
    }
    panic!(
        "no Chrome/Chromium found. The tab-strip geometry contract needs a real layout \
         engine; set CLOSE_CHROME to the binary. Checked: {candidates:?}"
    );
}

/// `label.key=value` lines from the harness, keyed by `label.key`.
fn measure() -> HashMap<String, String> {
    let html = PathBuf::from(WEB).join("tests").join("tabs-geometry.html");
    assert!(html.exists(), "missing {}", html.display());
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let profile = std::env::temp_dir().join(format!(
        "close-geo-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&profile);
    let out = Command::new(chrome())
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--window-size=1200,900",
            "--virtual-time-budget=3000",
            "--dump-dom",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("file://{}", html.display()))
        .output()
        .unwrap_or_else(|e| panic!("chromium failed to start: {e}"));
    let dom = String::from_utf8_lossy(&out.stdout).to_string();
    let start = dom
        .find("<pre id=\"out\">")
        .unwrap_or_else(|| panic!("harness printed no #out; stderr: {}", String::from_utf8_lossy(&out.stderr)));
    let rest = &dom[start + "<pre id=\"out\">".len()..];
    let end = rest.find("</pre>").expect("#out must be closed");
    let text = rest[..end].replace("&amp;", "&");
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (k, v) = line.split_once('=').expect("every line is key=value");
        map.insert(k.to_string(), v.to_string());
    }
    println!("[R10-A3] measured:\n{text}");
    let _ = std::fs::remove_dir_all(&profile);
    map
}

fn num(m: &HashMap<String, String>, key: &str) -> f64 {
    m.get(key)
        .unwrap_or_else(|| panic!("harness did not report {key}: {m:?}"))
        .parse()
        .unwrap_or_else(|_| panic!("{key} is not a number: {m:?}"))
}

#[test]
fn at_600px_with_eight_tabs_nothing_paints_past_the_right_edge() {
    let m = measure();
    assert_eq!(num(&m, "wide.tabs"), 8.0, "the harness opens 8 tabs");
    assert!(
        num(&m, "wide.minTabW") >= 44.0,
        "every tab keeps its 44px floor; measured {}",
        num(&m, "wide.minTabW")
    );
    assert!(
        num(&m, "wide.maxRightOver") <= 0.5,
        "an element inside #ws-tabs paints {}px past its right edge — this is the \
         \"穿膜\" the round was opened for",
        num(&m, "wide.maxRightOver")
    );
    assert!(
        num(&m, "wide.hostRightOverPanel") <= 0.5,
        "#ws-tabs itself must stay inside the panel ({}px over)",
        num(&m, "wide.hostRightOverPanel")
    );
    assert!(
        num(&m, "wide.addInsideStrip") < 0.5,
        "the + must be a SIBLING of the scrolling strip, not its last child"
    );
    assert!(num(&m, "wide.addW") > 0.0, "the + must have a box");
    assert!(
        num(&m, "wide.addRightOver") <= 0.5,
        "the + is not fully inside the strip's box ({}px over)",
        num(&m, "wide.addRightOver")
    );
    assert_eq!(num(&m, "wide.titles"), 8.0, "every tab keeps a title (the tooltip)");
}

/// v3.0 R17-E: the + belongs next to the last tab, not at the far right.
///
/// The reported defect: with three tabs the strip still grew to fill #ws-tabs,
/// so the + sat hundreds of pixels away from the tab it adds to. Measured on the
/// real layout: the gap from the last tab's right edge to the + must be the
/// hairline flex gap, and the strip must leave the rest of the bar empty instead
/// of stretching into it.
#[test]
fn the_plus_sits_next_to_the_last_tab_when_the_strip_fits() {
    let m = measure();
    assert_eq!(num(&m, "few.tabs"), 3.0, "the harness opens three tabs");
    let gap = num(&m, "few.addGap");
    assert!(
        (-0.5..=8.0).contains(&gap),
        "the + must be adjacent to the last tab; measured a {gap}px gap — that is \
         the button flying to the far right of the bar"
    );
    // The harness calls the host's measured width "width" (it has since R10).
    let slack = num(&m, "few.width") - num(&m, "few.stripW");
    assert!(
        slack > 40.0,
        "with three tabs the strip must not stretch to fill the bar (left {slack}px empty)"
    );
    assert!(
        num(&m, "few.addInsideStrip") < 0.5,
        "the + stays a sibling of the scrolling strip"
    );
}

#[test]
fn a_tab_squeezed_to_the_floor_shows_its_icon_and_keeps_the_tooltip() {
    let m = measure();
    // 8 tabs in 600px cannot also fit their names: the name collapses and the
    // icon is what remains. The full name lives in the title attribute.
    assert!(
        num(&m, "wide.minTitleW") < 1.0,
        "at the floor the name must give way (measured {}px)",
        num(&m, "wide.minTitleW")
    );
    assert_eq!(
        num(&m, "wide.titles"),
        8.0,
        "an icon-only tab is still identified by its title attribute"
    );
}

#[test]
fn when_the_strip_overflows_it_scrolls_and_the_plus_stays_put() {
    let m = measure();
    assert_eq!(num(&m, "narrow.tabs"), 8.0);
    assert!(
        num(&m, "narrow.minTabW") >= 44.0,
        "the floor holds at 320px too (measured {})",
        num(&m, "narrow.minTabW")
    );
    assert!(
        num(&m, "narrow.scrolls") > 0.5,
        "320px cannot hold 8 tabs at 44px, so the strip must overflow \
         (scrollWidth {} vs clientWidth {})",
        num(&m, "narrow.scrollDelta"),
        0.0
    );
    assert!(
        num(&m, "narrow.scrolled") > 0.5,
        "the overflowing strip must actually scroll"
    );
    assert!(
        num(&m, "narrow.addRightOver") <= 0.5,
        "the + must still be reachable when the strip is full ({}px over)",
        num(&m, "narrow.addRightOver")
    );
    assert!(
        num(&m, "narrow.addInsideStrip") < 0.5,
        "the + stays outside the scroll area — that is why it is reachable"
    );
    assert!(
        num(&m, "narrow.hostRightOverPanel") <= 0.5,
        "#ws-tabs must not grow past the panel at 320px ({}px over)",
        num(&m, "narrow.hostRightOverPanel")
    );
}
