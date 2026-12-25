//! Regenerate close-gui/web/tool_text.js from close-core/data/tool-text.json.
//!
//!   cargo run -p close-core --example gen_tool_text
//!
//! The generated file is committed; a test in close-gui/tests fails when it
//! drifts from the table, so this only has to be run after a table edit.
fn main() -> std::io::Result<()> {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("close-gui")
        .join("web")
        .join("tool_text.js");
    std::fs::write(&out, close_core::tool_text::js_module())?;
    println!("wrote {}", out.display());
    Ok(())
}
