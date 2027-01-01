//! v3.0 (#14): a chart inside an answer.
//!
//! The defect was not "no chart library": it was that an answer could only be
//! text, a table or code, so anything with a shape to it had to be described in
//! prose. The renderer is a separate file on purpose (the frontend is one long
//! script), and it is pinned here at the three points where it can silently
//! stop working: the asset is not served, the pipeline never calls it, and a
//! malformed spec throws instead of degrading to its own source.

const INDEX_HTML: &str = include_str!("../web/index.html");
fn app_js() -> &'static str {
    static SRC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SRC.get_or_init(close_gui::server::app_js_source)
}
const SERVER_RS: &str = include_str!("../src/server.rs");
const CHART_JS: &str = include_str!("../web/chart-block.js");
const AGENT_RS: &str = concat!(
    include_str!("../../close-core/src/agent/mod.rs"),
    include_str!("../../close-core/src/agent/prompt.rs")
);

fn at(haystack: &str, needle: &str, what: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("{what} is gone"))
}

#[test]
fn the_renderer_is_served_as_an_embedded_asset() {
    // include_str! means a file on disk that is not in the table is a 404, and
    // the failure mode is silent: the answer simply has no chart.
    assert!(
        SERVER_RS.contains("path: \"/chart-block.js\""),
        "/chart-block.js must be registered in EMBEDDED_ASSETS"
    );
    assert!(
        SERVER_RS.contains("include_str!(\"../web/chart-block.js\")"),
        "the asset must be embedded, not read from disk at runtime"
    );
    // It has to load BEFORE app.js: app.js calls window.CloseCharts while it is
    // being evaluated, not later.
    let chart_tag = at(INDEX_HTML, "chart-block.js", "the script tag");
    let app_tag = at(INDEX_HTML, "<script src=\"app-core.js\">", "the client's first slice");
    assert!(
        chart_tag < app_tag,
        "chart-block.js must be loaded before app.js"
    );
}

#[test]
fn the_pipeline_extracts_before_markdown_and_injects_after_sanitising() {
    // The answer is sanitised: style tags, inline styles and unknown active
    // markup are stripped. An SVG built before that point would be destroyed,
    // so the order of these calls is load-bearing.
    let extract = at(app_js(), "window.CloseCharts.extract(", "the extraction call");
    let parse = at(app_js(), "marked.parse(cleaned)", "the markdown parse");
    let inject = at(app_js(), "window.CloseCharts.inject(", "the injection call");
    let sanitize = at(app_js(), "sanitizeHtml(typeof parsed", "the sanitiser call");
    assert!(extract < parse, "charts must be pulled out before parsing");
    assert!(sanitize < inject, "charts must be injected after sanitising");
}

#[test]
fn a_malformed_spec_degrades_to_its_own_source() {
    // Acceptance: a chart that fails to parse must show its source, not an
    // empty box and not an exception that kills the whole message.
    assert!(CHART_JS.contains("function degraded("), "degrade path is gone");
    assert!(
        CHART_JS.contains("Could not parse the chart"),
        "the user must be told the chart could not be read"
    );
    assert!(
        CHART_JS.contains("html = html.split(b.token).join(piece)"),
        "injection must be a literal split/join: the token is plain text in the HTML"
    );
    assert!(
        CHART_JS.contains("catch (e) { return null; }"),
        "parseSpec must return null on bad JSON, never throw"
    );
}

#[test]
fn every_kind_of_chart_the_prompt_offers_is_implemented() {
    // The prompt names three kinds; a kind that is named but not built is the
    // advertised-but-absent failure this project keeps repeating.
    for kind in ["bar", "line", "pie"] {
        assert!(
            CHART_JS.contains(&format!("{kind}: 1")),
            "the prompt offers {kind} but the renderer does not know it"
        );
    }
}

#[test]
fn the_model_is_told_the_fence_it_can_use() {
    assert!(AGENT_RS.contains("pub const INLINE_CHART_PROMPT"), "the chart contract must exist");
    assert!(AGENT_RS.contains("INLINE_CHART_PROMPT"), "chart prompt const referenced by assembly");
    assert!(AGENT_RS.contains("\"type\":\"bar\""), "the prompt must show a concrete, parseable example");
    let dir = tempfile::tempdir().expect("tempdir");
    let p = close_core::agent::build_system_prompt(close_core::config::AutonomyLevel::Balanced, dir.path().to_str().unwrap());
    assert!(p.contains(close_core::agent::INLINE_CHART_PROMPT), "rendered system prompt must carry INLINE_CHART_PROMPT verbatim");
}
