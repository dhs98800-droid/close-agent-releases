//! v1.0.133 squircle painter tests — BEHAVIOURAL (boa_engine).
//!
//! The old painter cleared its inline SVG first and then returned early when its
//! cache key matched, so every refresh erased the shape and never put it back.
//! These tests execute the shipped functions and pin:
//!   * the superellipse path (four cubic corners, closed);
//!   * pill/radius clamping and eligibility (inline, form controls, zero radius);
//!   * fill-only and stroke-only painting;
//!   * gradient backgrounds are left alone;
//!   * a SECOND apply repaints instead of erasing the first one.

mod common;

use std::path::PathBuf;


fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in squircle.js"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..=i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

fn run_js(script: &str) -> String {
    common::eval(script)
}

const PREAMBLE: &str = r##"
var K = 0.45;
var MIN_SIZE = 8;
// The one-frame hold schedules a re-check; the tests drive the passes by hand so
// nothing may run asynchronously here.
var rafScheduled = 0;
function requestAnimationFrame(f) { rafScheduled++; return rafScheduled; }
function getComputedStyle(el) { return el._cs; }
function baseCs(over) {
  var c = {
    display: "block",
    borderTopLeftRadius: "22px",
    borderTopRightRadius: "22px",
    borderBottomRightRadius: "22px",
    borderBottomLeftRadius: "22px",
    backgroundColor: "rgb(255, 255, 255)",
    backgroundImage: "none",
    borderTopWidth: "1px",
    borderTopColor: "rgb(17, 17, 17)",
    borderTopStyle: "solid",
    transitionProperty: "background-color, transform",
    transitionDuration: "120ms, 80ms",
    transitionTimingFunction: "ease, ease-out",
    transitionDelay: "0s, 0s"
  };
  for (var k in over) c[k] = over[k];
  return c;
}
function FakeEl(tag) {
  this.nodeType = 1;
  this.tagName = String(tag || "DIV").toUpperCase();
  this.namespaceURI = "http://www.w3.org/1999/xhtml";
  this.isConnected = true;
  this.offsetWidth = 100;
  this.offsetHeight = 100;
  this.style = {};
  this._cs = baseCs({});
}
function makeEl(tag, w, h, over) {
  var e = new FakeEl(tag);
  e.offsetWidth = w || 100;
  e.offsetHeight = h || 100;
  e._cs = baseCs(over || {});
  return e;
}
"##;

const FUNCS: &[&str] = &[
    "squirclePx",
    "squircleRadii",
    "squircleIsPill",
    "squirclePath",
    "squircleSvgUrl",
    "squircleComplex",
    "squircleMotion",
    "squircleUnmotion",
    "squircleEligible",
    "squircleApply",
];

fn harness(body: &str) -> String {
    let src = web("squircle.js");
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    for name in FUNCS {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(body);
    s
}

/// R: losing a cubic segment or the closing command breaks the outline.
#[test]
fn the_path_has_four_cubic_corners_and_closes() {
    let body = r##"
var p = squirclePath(100, 100, [22, 22, 22, 22], 1);
print((p.match(/C/g) || []).length + ":" + p.charAt(p.length - 1) + ":" + (p.indexOf("M22.5,0.5") === 0));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "4:Z:true",
        "a four-corner superellipse must have four C segments, close, and stay inside the stroke inset"
    );
}

/// R: not clamping a radius (or not detecting a capsule) distorts pills.
#[test]
fn radii_clamp_to_half_the_box_and_pills_are_detected() {
    let body = r##"
var c = baseCs({
  borderTopLeftRadius: "80px",
  borderTopRightRadius: "80px",
  borderBottomRightRadius: "80px",
  borderBottomLeftRadius: "80px"
});
var r = squircleRadii(c, 100, 100);
print(r.join(",") + ":" + squircleIsPill(r, 100, 100) + ":" + squircleIsPill([22, 22, 22, 22], 100, 100));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "50,50,50,50:true:false",
        "a 999px radius must clamp to half the box, and only that is a pill"
    );
}

/// R: painting inline spans, form controls, zero-radius boxes or pills.
#[test]
fn eligibility_skips_inline_controls_zero_radius_and_pills() {
    let body = r##"
var block = makeEl("DIV", 100, 100);
var inlineEl = makeEl("SPAN", 100, 100, { display: "inline" });
var pill = makeEl("DIV", 100, 40, {
  borderTopLeftRadius: "20px", borderTopRightRadius: "20px",
  borderBottomRightRadius: "20px", borderBottomLeftRadius: "20px"
});
var input = makeEl("INPUT", 100, 40);
var flat = makeEl("DIV", 100, 100, {
  borderTopLeftRadius: "0px", borderTopRightRadius: "0px",
  borderBottomRightRadius: "0px", borderBottomLeftRadius: "0px"
});
print([squircleEligible(block), squircleEligible(inlineEl), squircleEligible(pill), squircleEligible(input), squircleEligible(flat)].join(","));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true,false,false,false,false",
        "only a non-pill, non-inline, non-control block with a radius is eligible"
    );
}

/// R: not painting a fill, or not replacing the CSS border with the path stroke.
///
/// v1.1.3 changed one half of this contract: the CSS background now MIRRORS the
/// painted fill instead of being transparent. The shape is a background-image,
/// and swapping it to a fresh data URI spends at least one frame with no image
/// painted; against a transparent backdrop that frame is an empty control, which
/// is the "the send key blinks when I hover it" report. The author colour
/// underneath turns that frame into a rounded rect of the right colour, and a
/// superellipse covers its own circular corners, so the shape does not move. The
/// border must still go transparent: the path stroke replaces it.
#[test]
fn a_filled_surface_keeps_its_fill_under_the_painted_shape() {
    let body = r##"
var e = makeEl("DIV", 200, 100);
squircleApply(e);
print((e.style.backgroundImage.indexOf("data:image/svg+xml") !== -1) + ":" + e.style.backgroundColor + ":" + e.style.borderColor + ":" + e.style.backgroundSize + ":" + e.style.transitionProperty + ":" + e.style.transitionDuration);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:rgb(255, 255, 255):transparent:100% 100%:transform:80ms",
        "the SVG path must carry the shape, the CSS colour must match the fill so an image gap cannot show an empty control, the CSS border must go transparent, and only motion transitions must be kept"
    );
}

/// R: flattening a gradient into one fill flattens the art.
#[test]
fn a_gradient_background_is_left_alone() {
    let body = r##"
var e = makeEl("DIV", 200, 100, { backgroundImage: "linear-gradient(red, blue)" });
squircleApply(e);
print((e.style.backgroundImage === "") + ":" + (e.style.backgroundColor === "") + ":" + (e.style.borderColor === ""));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:true:true",
        "a gradient must be cleared and left to the native radius, never replaced by a flat SVG fill"
    );
}

/// R: a stroke-only ghost button keeps its square-ish rounded rect.
#[test]
fn a_transparent_surface_with_a_border_is_painted_as_a_stroke() {
    let body = r##"
var e = makeEl("BUTTON", 120, 32, {
  backgroundColor: "rgba(0, 0, 0, 0)",
  borderTopLeftRadius: "8px", borderTopRightRadius: "8px",
  borderBottomRightRadius: "8px", borderBottomLeftRadius: "8px"
});
squircleApply(e);
print((e.style.backgroundImage.indexOf("data:image/svg+xml") !== -1) + ":" + e.style.borderColor);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:transparent",
        "a border-only surface must still get the continuous outline"
    );
}

/// R: the old clear-then-early-return erased the paint on every refresh.
#[test]
fn a_second_apply_repaints_instead_of_erasing_the_shape() {
    let body = r##"
var e = makeEl("DIV", 200, 100);
squircleApply(e);
var first = e.style.backgroundImage;
var firstOk = first.indexOf("data:image/svg+xml") !== -1;
squircleApply(e);
print(firstOk + ":" + (e.style.backgroundImage === first) + ":" + (e.style.backgroundImage.length > 10));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:true:true",
        "refresh must repaint the same shape, not clear it and bail out"
    );
}

/// R: painting a capsule flattens toggles and avatars.
#[test]
fn a_pill_is_never_painted() {
    let body = r##"
var e = makeEl("DIV", 100, 40, {
  borderTopLeftRadius: "20px", borderTopRightRadius: "20px",
  borderBottomRightRadius: "20px", borderBottomLeftRadius: "20px"
});
squircleApply(e);
print(e.style.backgroundImage === "");
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true",
        "a capsule must keep its native radius"
    );
}

/// R: a surface whose colour exists ONLY as an inline style must survive
/// repeated repaints. The painter writes its own fill back into that same inline
/// slot, so on the next pass it must recover the author value it replaced —
/// otherwise the second paint draws fill="none" and the card goes hollow again
/// (the same regression this release exists to kill, one pass later).
///
/// v1.1.8: the painted shape must also CARRY the author fill, not merely avoid
/// the string `none` — an empty `fill=""` used to satisfy the weaker check.
#[test]
fn an_inline_only_surface_stays_filled_when_repainted() {
    let body = r##"
var e = makeEl("DIV", 200, 100, { backgroundColor: "transparent" });
e.style.backgroundColor = "rgb(255, 255, 255)";
squircleApply(e);
var first = e.style.backgroundColor;
squircleApply(e);
squircleApply(e);
print(first + "|" + e.style.backgroundColor + "|" +
  (e.style.backgroundImage.indexOf('fill%3D%22rgb(255%2C%20255%2C%20255)%22') !== -1) + "|" +
  (e.style.backgroundImage.indexOf("fill%3D%22none%22") === -1));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "rgb(255, 255, 255)|rgb(255, 255, 255)|true|true",
        "an inline-only colour must stay filled across repaints, and the painted path must carry that fill"
    );
}

/// v1.1.8: provenance tracking must NOT freeze a colour change. When the author
/// colour comes from a stylesheet (hover/active), the painter has to follow it —
/// and the repainted SVG must carry the NEW colour, not just differ from the old
/// string.
#[test]
fn a_class_driven_colour_change_still_repaints() {
    let body = r##"
var e = makeEl("DIV", 200, 100);
squircleApply(e);
var first = e.style.backgroundImage;
e._cs.backgroundColor = "rgb(0, 0, 0)";
squircleApply(e);
print((first !== e.style.backgroundImage) + ":" + (e.style.backgroundColor === "rgb(0, 0, 0)") +
  ":" + (e.style.backgroundImage.indexOf('fill%3D%22rgb(0%2C%200%2C%200)%22') !== -1));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:true:true",
        "a stylesheet-driven colour change must repaint the NEW colour, not stay frozen on the old paint"
    );
}

/// v1.1.8 (d): the ONE-FRAME HOLD is an early return too. A surface that measures
/// 0px mid-reflow keeps its paint for one frame; if that hold restores only the
/// background, the author's inline border colour is dropped in that frame and the
/// next pass has no sentinel to recover it from — the repaint then takes the
/// stylesheet's border colour. Measured in Chromium before this was fixed:
/// rgb(17,17,17) → rgb(0,128,0).
#[test]
fn a_one_frame_layout_miss_keeps_an_inline_authored_border() {
    let body = r##"
var e = makeEl("DIV", 200, 100, { borderTopColor: "rgb(0, 128, 0)" });
e.style.backgroundColor = "rgb(255, 255, 255)";
e.style.borderColor = "rgb(17, 17, 17)";
squircleApply(e);
var painted = e.style.backgroundImage.indexOf("rgb(17%2C%2017%2C%2017)") !== -1;
e._cs.display = "none";
e.offsetWidth = 0;
e.offsetHeight = 0;
squircleApply(e);
var held = e.style.borderColor;
squircleApply(e);
var restored = e.style.borderColor;
e._cs.display = "block";
e.offsetWidth = 200;
e.offsetHeight = 100;
squircleApply(e);
print(painted + "|" + held + "|" + restored + "|" +
  (e.style.backgroundImage.indexOf("rgb(17%2C%2017%2C%2017)") !== -1) + "|" +
  (e.style.backgroundImage.indexOf("rgb(0%2C%20128%2C%200)") === -1));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true|transparent|rgb(17, 17, 17)|true|true",
        "the hold must keep the border sentinel, the bail-out must give the inline border colour back, and the repaint must use the AUTHOR colour, not the stylesheet fallback"
    );
}

/// v1.1.8 (d): the mirror contract. A border colour the STYLESHEET supplies must
/// never be copied into the inline slot: doing so pins it, and the next rule
/// change (theme switch, hover) cannot reach the hairline any more.
#[test]
fn a_bailed_out_surface_does_not_pin_a_stylesheet_border_inline() {
    let body = r##"
var e = makeEl("DIV", 200, 100, { borderTopColor: "rgb(0, 128, 0)" });
e.style.backgroundColor = "rgb(255, 255, 255)";
squircleApply(e);
var painted = e.style.backgroundImage.indexOf("rgb(0%2C%20128%2C%200)") !== -1;
e._cs.display = "none";
e.offsetWidth = 0;
e.offsetHeight = 0;
squircleApply(e);
squircleApply(e);
var pinned = e.style.borderColor;
e._cs.display = "block";
e.offsetWidth = 200;
e.offsetHeight = 100;
e._cs.borderTopColor = "rgb(0, 0, 255)";
squircleApply(e);
print(painted + "|" + (pinned === "") + "|" +
  (e.style.backgroundImage.indexOf("rgb(0%2C%200%2C%20255)") !== -1));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true|true|true",
        "a bail-out must leave a stylesheet border to the cascade, so a later colour change still reaches the path"
    );
}

/// v1.1.8 (review BLOCK): the same mirror contract on the path that has NO
/// bail-out at all — paint, cache hit, then a stylesheet rule change.
///
/// `__sqAuthorBorder` records the COMPUTED colour, so resolving the painted
/// sentinel through it unconditionally replays the old value on every pass and
/// the new rule never reaches the hairline. The bail-out test above misses this
/// because that pass starts by clearing the inline slot, so the restore branch
/// never runs; here the cached hit re-establishes the sentinel, which is exactly
/// the state a second normal pass starts from.
#[test]
fn a_cached_repaint_follows_a_stylesheet_border_colour_change() {
    let body = r##"
var e = makeEl("DIV", 200, 100, { borderTopColor: "rgb(0, 128, 0)" });
e.style.backgroundColor = "rgb(255, 255, 255)";
squircleApply(e);
var painted = e.style.backgroundImage.indexOf("rgb(0%2C%20128%2C%200)") !== -1;
var first = e.style.backgroundImage;
squircleApply(e);
var cached = e.style.backgroundImage === first;
e._cs.borderTopColor = "rgb(0, 0, 255)";
squircleApply(e);
print(painted + "|" + cached + "|" +
  (e.style.backgroundImage.indexOf("rgb(0%2C%200%2C%20255)") !== -1) + "|" +
  (e.style.backgroundImage.indexOf("rgb(0%2C%20128%2C%200)") === -1));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true|true|true|true",
        "a stylesheet border colour must stay live across a cached repaint: the painter records a computed value, and only an inline-authored one may be replayed"
    );
}
