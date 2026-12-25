//! v1.0.133 TeX delimiter tests — BEHAVIOURAL (boa_engine).
//!
//! The shipped splitMathSegments decides what is math and what is currency.
//! A wrong split either leaves formulas raw or turns "$5 and $10" into a
//! formula; both are user-visible. These cases execute the real function.

mod common;

use std::path::PathBuf;


fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped { escaped = false; }
            else if c == b'\\' { escaped = true; }
            else if c == q { quote = None; }
        } else {
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return src[start..=i].to_string(); }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

fn run_js(body: &str) -> String {
    let src = close_gui::server::app_js_source();
    let script = format!("{}\n{}", js_function(&src, "splitMathSegments"), body);
    common::eval(&script)
}

fn summarize(js_array_expr: &str) -> String {
    let body = format!(
        r#"
var segs = {js_array_expr};
print(segs.map(function (s) {{ return s.tex + "/" + (s.display ? "D" : "I") + "/" + s.start; }}).join("|"));
"#
    );
    run_js(&body)
}

/// R: dropping the $$ alternative makes display math fall through to inline.
#[test]
fn display_and_inline_dollars_split_correctly() {
    assert_eq!(
        summarize(r#"splitMathSegments("energy $E=mc^2$ tail")"#),
        "E=mc^2/I/7",
        "inline dollar math must be one inline segment at the real offset"
    );
    assert_eq!(
        summarize(r#"splitMathSegments("$$\\int_0^1 x^2 dx$$")"#),
        "\\int_0^1 x^2 dx/D/0",
        "double dollar must be one display segment"
    );
}

/// R: dropping the backslash delimiters leaves \(..\) and \[..\] raw.
#[test]
fn backslash_delimiters_split_correctly() {
    assert_eq!(
        summarize(r#"splitMathSegments("a \\(x+y\\) b")"#),
        "x+y/I/2",
        "backslash-paren is inline math"
    );
    assert_eq!(
        summarize(r#"splitMathSegments("\\[z\\]")"#),
        "z/D/0",
        "backslash-bracket is display math"
    );
}

/// R: treating currency as TeX renders prices as formulas.
#[test]
fn currency_is_not_math() {
    for text in [
        r#""cost $5 and $10 today""#,
        r#""$5""#,
        r#""$1,200""#,
    ] {
        assert_eq!(
            summarize(&format!("splitMathSegments({text})")),
            "",
            "currency must not become a formula: {text}"
        );
    }
}

/// R: ignoring the escape makes a literal dollar pair render as math.
#[test]
fn an_escaped_dollar_is_not_a_delimiter() {
    assert_eq!(
        summarize(r#"splitMathSegments("price \\$x\\$ only")"#),
        "",
        "a backslash-escaped dollar must stay literal"
    );
}

/// R: a greedy matcher swallows the middle of multiple formulas.
#[test]
fn multiple_formulas_keep_their_boundaries() {
    assert_eq!(
        summarize(r#"splitMathSegments("a $x$ b $$y$$ c \\(z\\)")"#),
        "x/I/2|y/D/8|z/I/16",
        "each formula must produce exactly one segment with its own display flag"
    );
}
