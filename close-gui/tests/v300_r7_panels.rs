//! v3.0 R7-A/0: the expanded pane, and a run summary that counts thinking.
//!
//! Two kinds of assertion live here:
//!   * behaviour, executed for real in boa (`assignThinks`, the header sentence,
//!     the edit row's numbers) — the same code the browser runs;
//!   * the stylesheet contract the criteria name in computed terms (radius ≥ 8,
//!     320/240 ceilings, a shine that exists ONLY while a row is running, and a
//!     reduced-motion switch), pinned at the source so a later edit cannot drop
//!     one silently.

mod common;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn table_and_card() -> (String, String) {
    (web("tool_text.js"), web("tool_card.js"))
}

/// Runs one expression against the shared table + the card module and returns
/// what it printed.
fn card_eval(expr: &str) -> String {
    let (table, js) = table_and_card();
    common::eval(&format!("var self = {{}};\n{table}\n{js}\n{expr}"))
}

/// The declaration block of one selector, up to the next blank-line pair.
fn css_rule(css: &str, selector: &str) -> String {
    let at = css
        .find(selector)
        .unwrap_or_else(|| panic!("{selector} must exist in the stylesheet"));
    let rest = &css[at..];
    let open = rest.find('{').expect("a rule opens");
    let close = rest[open..].find('}').map(|i| open + i).expect("a rule closes");
    rest[..close].to_string()
}

/// The same, but only after `marker`: several rules share a selector in this
/// sheet (R7 neutralised the old `.tool-detail.open` strip), and the test must
/// read the one this round owns.
fn css_rule_after(css: &str, marker: &str, selector: &str) -> String {
    let start = css.find(marker).unwrap_or_else(|| panic!("{marker} must exist"));
    let rest = &css[start..];
    let at = rest
        .find(selector)
        .unwrap_or_else(|| panic!("{selector} must exist after {marker}"));
    let rest = &rest[at..];
    let open = rest.find('{').expect("a rule opens");
    let close = rest[open..].find('}').map(|i| open + i).expect("a rule closes");
    rest[..close].to_string()
}

#[test]
fn a_turn_that_thought_twice_and_ran_three_commands_says_so() {
    let line = card_eval("print(self.CloseToolCard.summaryLine({think: 2, run: 3}));");
    assert_eq!(line, "2 thoughts, ran 3 commands");
}

/// The ownership rule, without a DOM: each thought belongs to the last group
/// that started before it, and a thought before every group belongs to the
/// turn's first group.
#[test]
fn every_thought_is_counted_by_exactly_one_group() {
    // Two groups at positions 0 and 4; thoughts at 1, 3 (before group two) and 5
    // (after it, i.e. a thought during the second group's run).
    let out = card_eval("print(JSON.stringify(self.CloseToolCard.assignThinks([0, 4], [1, 3, 5])));");
    assert_eq!(out, "[2,1]");
    // A thought before any group belongs to the first group, not to nobody.
    let out = card_eval("print(JSON.stringify(self.CloseToolCard.assignThinks([6, 9], [1])));");
    assert_eq!(out, "[1,0]");
    // No group, no count — and no crash on the empty turn.
    let out = card_eval("print(JSON.stringify(self.CloseToolCard.assignThinks([], [1, 2])));");
    assert_eq!(out, "[]");
}

/// The header counts thoughts because the counting code looks for reasoning
/// blocks outside the group body. A regression here is exactly the R6 defect:
/// two thoughts and three commands rendered as only "ran 3 commands".
#[test]
fn the_header_counts_reasoning_blocks_that_are_not_cards() {
    let js = web("app-tools.js");
    assert!(js.contains("var THINK_SELECTOR = \".ref-think, [data-reasoning], .reasoning-block\";"),
        "the think selector must include .ref-think");
    let at = js.find("function groupThinkCount(body)").expect("the counter must exist");
    let body = &js[at..];
    let body = &body[..body.find("\n}\n").expect("function ends")];
    // The walk must start at the TRANSCRIPT-level node: a reasoning block lives
    // inside an assistant bubble, whose siblings are the bubble's children.
    assert!(body.contains("turnScopeOf(topLevelOf(body))"), "the count is scoped to the turn");
    assert!(js.contains("function topLevelOf(node)"), "one helper owns that climb");
    assert!(body.contains("CloseToolCard.assignThinks"), "one shared ownership rule");
    let head = js.find("counts.think += groupThinkCount(body);").expect("the header must add it");
    assert!(head > 0);
    // A thought that arrives after the cards must refresh the header, not wait
    // for the next call.
    assert!(js.contains("refreshGroupHeadsInTurn(el)"), "a new thought refreshes the header");
    let chat = web("app-chat.js");
    assert!(chat.contains("refreshGroupHeadsInTurn(el)"),
        "a settled thought refreshes the header too");
}

/// A1/A2/A3: a rounded container, two labelled sections, both ceilings, no
/// horizontal scroll.
#[test]
fn the_expanded_pane_is_one_container_with_two_sections() {
    let css = web("style.css");
    let r7 = "v3.0 R7-A: the expanded pane is a container";
    let open = css_rule_after(&css, r7, ".tool-detail.open {");
    assert!(open.contains("border: 1px solid var(--edge)"), "{open}");
    assert!(open.contains("border-radius: var(--r12)"), "{open}");
    assert!(open.contains("padding: 10px 12px"), "{open}");
    assert!(open.contains("max-height: 320px"), "{open}");
    assert!(open.contains("overflow-y: auto"), "{open}");
    assert!(open.contains("overflow-x: hidden"), "{open}");
    let sec = css_rule_after(&css, r7, ".tool-detail-sec {");
    assert!(sec.contains("max-height: 240px"), "{sec}");
    assert!(sec.contains("overflow-y: auto"), "{sec}");
    assert!(sec.contains("overflow-x: hidden"), "{sec}");
    let sep = css_rule_after(&css, r7, ".tool-detail-sec + .tool-detail-sec {");
    assert!(sep.contains("border-top: 1px solid var(--edge)"), "a rule between the two: {sep}");
    let head = css_rule_after(&css, r7, ".tool-detail-h {");
    assert!(head.contains("font-size: 11px"), "the section head is 11px: {head}");

    // The builder produces the two fixed sections, and the third only on error.
    let js = web("tool_card.js");
    assert!(js.contains("detailSection(doc, \"input\""), "the input section must be built");
    assert!(js.contains("detailSection(doc, \"output\""), "the output section must be built");
    let advice = js.find("function adviceSection(").expect("the advice section must exist");
    let advice_body = &js[advice..];
    assert!(advice_body.contains("if (!hint) return null;"),
        "a call that did not fail has no advice section");
}

/// A4: the shine names the row's own state, is painted behind the text, and is
/// switched off for reduced motion. Nothing else in the sheet animates a row.
#[test]
fn the_shine_exists_only_while_the_row_is_running() {
    let css = web("style.css");
    let r7 = "v3.0 R7-A: the expanded pane is a container";
    let after = css_rule_after(&css, r7, ".tool-card[data-status=\"running\"] .tool-line::after {");
    assert!(after.contains("animation: row-shine 1.4s linear infinite"), "{after}");
    assert!(after.contains("z-index: -1"), "the band goes behind the digits: {after}");
    assert!(after.contains("pointer-events: none"), "{after}");
    assert!(css.contains("@keyframes row-shine"), "the keyframes must exist");
    let calm = css_rule_after(&css, r7, "@media (prefers-reduced-motion: reduce) {");
    assert!(calm.contains("animation: none"), "reduced motion must stop it: {calm}");
    // Exactly one rule declares the animation, and that rule is the running
    // one (asserted above): a finished row cannot keep a moving band.
    assert_eq!(
        css.matches("animation: row-shine").count(),
        1,
        "the shine must be declared once, on the running row only"
    );
    // The attribute the CSS reads is written by the single card builder.
    let js = web("tool_card.js");
    assert!(js.contains("card.dataset.status = status || \"running\";"),
        "the builder must stamp data-status");
}

/// A5: +N is what was added, -M is what was removed, and a number the call did
/// not carry is `?`.
///
/// v3.0 R24: the arrows left the row. The reference row reads "Edited f +17 -0",
/// so the sign carries the meaning and two arrow glyphs per row do not.
#[test]
fn an_edit_never_invents_a_count() {
    let create = card_eval(
        "print(self.CloseToolCard.toolLine('create_file', {path: '/tmp/a.rs', content: 'a\\nb\\nc'}, 'ok', null));",
    );
    assert_eq!(create, "Edited a.rs +3 -0", "a new file removes nothing");
    let write = card_eval(
        "print(self.CloseToolCard.toolLine('write_file', {path: '/tmp/a.rs', content: 'a\\nb'}, 'ok', null));",
    );
    assert_eq!(write, "Edited a.rs +2 ?", "an overwrite has no measured removal");
    let unknown = card_eval(
        "print(self.CloseToolCard.toolLine('apply_patch', {path: '/tmp/a.rs'}, 'ok', null));",
    );
    assert_eq!(unknown, "Edited a.rs ? ?", "a call with no diff measures nothing");
}
