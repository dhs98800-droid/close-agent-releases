//! v1.1.22 — the empty screen is greeting + composer + suggestions, and the
//! composer slides to the bottom on the first message.
//!
//! Structural: the layout is CSS plus one JS function, and the three facts that
//! make it work are each checkable in the shipped files. A behavioural test
//! would need a layout engine; what breaks in practice is someone re-adding the
//! model chip or moving the suggestions back above the input.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The `is-empty` state has to be the default, or the first paint shows a
/// composer stuck to the bottom and then jumps to the middle.
#[test]
fn the_stage_starts_in_the_empty_state() {
    let html = web("index.html");
    let main = html
        .find("<main id=\"stage\"")
        .expect("#stage is gone");
    let tag_end = html[main..].find('>').map(|o| main + o).expect("no tag end");
    let tag = &html[main..tag_end];
    assert!(
        tag.contains("is-empty"),
        "#stage must start with `is-empty`, got: {tag}"
    );
}

/// Greeting above, input in the middle, suggestions below: the whole point of
/// the change. Document order decides that, so it is what the test pins.
#[test]
fn the_suggestions_sit_below_the_composer() {
    let html = web("index.html");
    let greeting = html.find("id=\"empty-state-a\"").expect("greeting");
    let composer = html.find("id=\"composer\"").expect("composer");
    let tail = html.find("id=\"welcome-tail\"").expect("suggestion tail");
    assert!(greeting < composer, "the greeting must come first");
    assert!(
        composer < tail,
        "the suggestions must come after the composer: composer@{composer} tail@{tail}"
    );
    // The chips moved out of the greeting block.
    let greeting_block = &html[greeting..composer];
    assert!(
        !greeting_block.contains("welcome-chip"),
        "the chips are still inside the greeting block"
    );
}

/// The model name has exactly one home now: the top-right chip. `#model-status`
/// (the working ring) had to move with it, or the indicator would be lost.
#[test]
fn the_model_name_appears_once() {
    let html = web("index.html");
    assert!(
        !html.contains("composer-model-chip"),
        "the composer model chip was re-added"
    );
    let profile = html.find("id=\"profile-chip\"").expect("profile chip");
    // The chip holds a nested <span>, so bound the slice by the NEXT chip rather
    // than by the first `</span>`.
    let after = html[profile..]
        .find("id=\"reasoning-chip\"")
        .map(|o| profile + o)
        .expect("reasoning chip");
    assert!(
        html[profile..after].contains("model-status"),
        "the working ring must live in the top-right chip"
    );
}

/// Centring is a CSS fact, and so is the "no border / no paper in the middle"
/// part: a bordered box floating in the middle of the window reads as a mistake.
#[test]
fn the_empty_stage_centres_the_stack() {
    let css = web("style.css");
    let rule = css
        .find("#stage.is-empty {")
        .expect("#stage.is-empty rule missing");
    let body = &css[rule..rule + 200];
    assert!(
        body.contains("justify-content: center"),
        "the empty stack must be centred: {body}"
    );
    let composer_rule = css
        .find("#stage.is-empty .composer {")
        .expect("composer override missing");
    let body = &css[composer_rule..composer_rule + 200];
    assert!(
        body.contains("border-top: none"),
        "the centred composer must not carry the bottom bar's border: {body}"
    );
}

/// The move has to be animated, and animated with a transform: transitioning
/// `top`/`margin` would relayout the transcript on every frame.
#[test]
fn the_composer_slides_instead_of_jumping() {
    let js = close_gui::server::app_js_source();
    let f = js.find("function slideComposer(").expect("slideComposer is gone");
    let body = &js[f..f + 1200];
    assert!(body.contains("getBoundingClientRect"), "no measurement: {body}");
    assert!(body.contains("translateY("), "no transform: {body}");
    let set = js.find("function setHasMessages(").expect("setHasMessages is gone");
    let set_body = &js[set..set + 900];
    assert!(
        set_body.contains("slideComposer("),
        "setHasMessages must route through the slide: {set_body}"
    );
    assert!(
        set_body.contains("is-empty"),
        "setHasMessages must flip the stage state: {set_body}"
    );
}
