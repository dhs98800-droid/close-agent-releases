//! v3.0 R17-C (B7): the search's three numbers are three separate promises.
//!
//! The old criterion was one number — "search < 100 ms" — measured from the
//! keystroke to the first DOM mutation, which in paged mode was the skeleton.
//! That is not what a user means by "search works". B7 replaces it with:
//!
//!   1. the first screen is interactive in < 100 ms: the rows already loaded are
//!      narrowed in the next frame, without a round trip, so the list answers
//!      the keystroke while the request is still open;
//!   2. it is fully settled in <= 2 s: the server's answer has replaced those
//!      rows and nothing has changed for a quiet window;
//!   3. typing during the search is not blocked: one input event costs less than
//!      a frame, no matter how large the list or how slow the answer.
//!
//! No node runs in this environment, so the client half is pinned as a contract
//! on the shipped sources — the same approach v300_tool_line_cli.rs takes for the
//! tool rows. The numbers themselves come from scripts/qa/d13_probe.py, whose
//! three measurements are pinned here too, so a probe that quietly goes back to
//! timing the skeleton fails the build.

use std::path::PathBuf;

fn repo_file(rel: &str) -> (PathBuf, String) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (path, text)
}

/// The body of the search input handler: from the listener to the debounce's
/// closing brace. Source slicing is enough here because the block is delimited
/// by two strings that appear once.
fn input_handler<'a>(shell: &'a str) -> &'a str {
    let start = shell
        .find("sessionSearchEl.addEventListener(\"input\"")
        .expect("the search box must have an input handler");
    let rest = &shell[start..];
    let end = rest
        .find("}, SEARCH_DEBOUNCE_MS);")
        .expect("the handler must end with its debounce timer");
    &rest[..end]
}

#[test]
fn the_first_screen_is_painted_locally_before_the_server_answers() {
    let (_, shell) = repo_file("web/app-shell.js");
    let (_, tools) = repo_file("web/app-tools.js");
    let handler = input_handler(&shell);

    // 1. The handler narrows the loaded rows on the NEXT FRAME. That is the
    //    first screen: it cannot wait for the server, and it cannot block the
    //    keystroke either.
    assert!(
        handler.contains("sessionLocalQuery = next;"),
        "the handler must hand the typed text to the local first screen"
    );
    assert!(
        handler.contains("requestAnimationFrame(function () {"),
        "the local paint must be scheduled for the next frame, not done in the handler"
    );
    // 2. A keystroke no longer clears the cache and paints a skeleton. That was
    //    the blank-between-keystrokes bug: resetSessionPaging() drops
    //    sessionsCache, so the first screen had nothing to show.
    assert!(
        !handler.contains("resetSessionPaging()"),
        "the search path must keep the loaded rows; resetSessionPaging() blanks them"
    );

    // 3. One server query per pause, and the pause is inside the 100 ms budget.
    let marker = "var SEARCH_DEBOUNCE_MS = ";
    let start = shell.find(marker).expect("the debounce constant") + marker.len();
    let digits: String = shell[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let debounce: u64 = digits.parse().expect("a numeric debounce");
    assert!(
        debounce <= 80,
        "a debounce of {debounce} ms already spends the first-screen budget"
    );

    // 4. renderSessions applies the local query to the rows in memory, and only
    //    drops it when the server's answer belongs to the same text.
    assert!(
        tools.contains("let sessionLocalQuery = \"\";"),
        "the local query state must exist next to sessionSearchQuery"
    );
    assert!(
        tools.contains("if (sessionLocalQuery) {"),
        "renderSessions must narrow the loaded rows while a search is in flight"
    );
    assert!(
        tools.contains("if (sessionLocalQuery === sessionSearchQuery) sessionLocalQuery = \"\";"),
        "a settled answer may only clear the local filter when the box has not moved on"
    );
}

#[test]
fn the_third_number_is_measured_while_a_request_is_in_flight() {
    let (_, probe) = repo_file("../scripts/qa/d13_probe.py");
    // The local server answers in 3-5 ms, so "during the search" has to be
    // engineered: 800 ms of CDP latency, then type after the debounce fired.
    assert!(
        probe.contains("TYPING_JS"),
        "the typing measurement must be its own phase"
    );
    assert!(
        probe.contains("Network.emulateNetworkConditions") && probe.contains("latency=800"),
        "the request must be provably open while the keystrokes are dispatched"
    );
    assert!(
        probe.contains("await sleep(140)"),
        "140 ms > the 80 ms debounce, so the fetch is already in flight"
    );
    // The throttle is removed afterwards, so the scroll measurement is not run
    // through a 800 ms pipe.
    assert!(
        probe.contains("latency=0"),
        "the probe must reset the network latency after phase 2"
    );
}

#[test]
fn the_probe_measures_three_separate_search_numbers() {
    let (_, probe) = repo_file("../scripts/qa/d13_probe.py");

    // The three measurements, by name, so the report cannot collapse them back
    // into one number.
    for needle in ["firstInteractiveMs", "settledMs", "inputHandlerMaxMs"] {
        assert!(probe.contains(needle), "the probe never measures {needle}");
    }
    assert!(
        !probe.contains("firstRepaintMs"),
        "firstRepaintMs timed any mutation (often the skeleton); B7 replaced it"
    );

    // Each measurement has its own threshold, and they are the product's:
    // 100 ms first screen, 2 s settled, one frame of input.
    for (name, value) in [
        ("FIRST_INTERACTIVE_MS", "100.0"),
        ("SETTLED_MS_MAX", "2000.0"),
        ("INPUT_BLOCK_MS_MAX", "16.0"),
    ] {
        assert!(
            probe.contains(&format!("{name} = {value}")),
            "the probe must carry {name} = {value}"
        );
    }

    // "Settled" is a quiet window measured from the LAST mutation, not a fixed
    // sleep that always reports the sleep's own length.
    assert!(
        probe.contains("MutationObserver") && probe.contains("QUIET_MS"),
        "settled must be measured as a quiet window after the last mutation"
    );
    // And the three verdicts are printed separately.
    for line in [
        "search first screen interactive",
        "search fully settled",
        "typing during search",
    ] {
        assert!(probe.contains(line), "the probe must print a separate verdict: {line}");
    }
}
