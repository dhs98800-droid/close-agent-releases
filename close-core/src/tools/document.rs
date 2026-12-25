//! document_read / document_create / document_convert / document_render /
//! document_recalculate — Office and common-format document tools built on
//! close-core::document_kit. Contracts follow reference tool-document
//! (document_convert, document_recalculate, document_render) and extend the
//! family with document_read (extract) and document_create (generate).

use crate::document_kit::{
    self, ext_of, family_of_ext, Family, KitError, RenderOptions, DEFAULT_DPI, MAX_DPI, MIN_DPI,
};
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn ctx_cwd() -> PathBuf {
    crate::tool_ctx::current_cwd()
}

fn resolve_path(raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        ctx_cwd().join(p)
    }
}

fn read_input(args: &Value, tool: &str) -> anyhow::Result<(String, PathBuf, Vec<u8>)> {
    let raw = args
        .get("input")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{tool}: missing required parameter 'input'"))?;
    let path = resolve_path(raw);
    if crate::path_policy::is_refused(&path) {
        return Err(anyhow::anyhow!(
            "{tool}: Cannot read {raw}: refused by path policy"
        ));
    }
    let meta = std::fs::metadata(&path).map_err(|_| {
        anyhow::anyhow!("{tool}: cannot read {raw:?}: not found")
    })?;
    if !meta.is_file() {
        return Err(anyhow::anyhow!("{tool}: cannot read {raw:?}: not a regular file"));
    }
    if meta.len() as usize > document_kit::MAX_INPUT_BYTES {
        return Err(anyhow::anyhow!(
            "{tool}: cannot read {raw:?}: input exceeds the {}-byte limit",
            document_kit::MAX_INPUT_BYTES
        ));
    }
    let bytes = std::fs::read(&path).map_err(|e| anyhow::anyhow!("{tool}: cannot read {raw:?}: {e}"))?;
    let abs = std::fs::canonicalize(&path).unwrap_or(path);
    Ok((raw.to_string(), abs, bytes))
}

fn kit_err(tool: &str, verb: &str, raw: &str, e: KitError) -> anyhow::Error {
    let hint = match e.code {
        "OFFICE_UNAVAILABLE" => " Tell the user this operation is unavailable, or retry later if the cause may be temporary; do not substitute system soffice, npx, or another converter.",
        "OFFICE_OUTPUT_TOO_LARGE" if verb == "render" => " Select fewer pages, a smaller range, or a lower dpi.",
        _ => "",
    };
    anyhow::anyhow!("{tool}: cannot {verb} {raw:?}: {}{hint} [{code}]", e.message, code = e.code)
}

fn fonts_line(missing: &[String]) -> String {
    if missing.is_empty() {
        String::new()
    } else {
        format!("\nFonts not installed and substituted: {}.", missing.join(", "))
    }
}

fn temp_output_path(stem: &str, ext: &str) -> PathBuf {
    let safe: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let name = format!(
        "{}-{}-{}.{}",
        if safe.is_empty() { "document" } else { &safe },
        std::process::id(),
        document_kit::unique_counter(),
        ext
    );
    document_kit::output_dir().join(name)
}

fn file_report(verb: &str, abs_input: &Path, format: &str, gen: &document_kit::Generated, out_path: &Path) -> String {
    let pages = match gen.page_count {
        Some(n) => format!(", {n} page{}", if n == 1 { "" } else { "s" }),
        None => String::new(),
    };
    let verb = if verb == "convert" { "Converted" } else { "Recalculated" };
    format!(
        "{verb} {} to {format} ({} bytes{pages}): {}\nCopy this temporary file to its destination with the shell now; it may be deleted after a retention period or to free space, and is deleted when this conversation ends.{}",
        abs_input.display(),
        gen.bytes.len(),
        out_path.display(),
        fonts_line(&gen.missing_fonts)
    )
}

fn allowed_outputs(family: Family) -> &'static [&'static str] {
    match family {
        Family::Text => &["pdf", "docx", "odt", "txt", "md", "html"],
        Family::Spreadsheet => &["pdf", "xlsx", "ods", "csv", "md", "html"],
        Family::Presentation => &["pdf", "pptx", "odp", "md", "html", "txt"],
        Family::Pdf => &[],
    }
}

/// document_read
pub struct DocumentReadTool;

impl Tool for DocumentReadTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "document_read".into(),
            description: "Read a document and return its text or structured JSON. Does not modify it; supports docx, xlsx, pptx, pdf, odt, ods, odp, md, txt, csv and html.".into(),
            parameters: object_schema(
                vec!["input"],
                serde_json::json!({
                    "input": str_param("Path to the document to read."),
                    "mode": { "type": "string", "enum": ["text", "json"], "description": "Output mode: text (default) or structured json." },
                    "max_chars": { "type": "integer", "description": "Maximum characters returned (default 200000)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let (raw, abs, bytes) = read_input(&args, "document_read")?;
        let ext = ext_of(&raw);
        let model = document_kit::parse_model(&raw, &bytes)
            .map_err(|e| kit_err("document_read", "read", &raw, e))?;
        let family = family_of_ext(&ext).map(|f| f.as_str()).unwrap_or("text");
        let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("text");
        let body = if mode == "json" {
            match &model {
                document_kit::Model::Doc(doc) => serde_json::json!({
                    "kind": "document",
                    "title": doc.title,
                    "blocks": doc.blocks.iter().map(|b| match b {
                        document_kit::DocBlock::Heading { level, text } => serde_json::json!({"type":"heading","level":level,"text":text}),
                        document_kit::DocBlock::Paragraph { text } => serde_json::json!({"type":"paragraph","text":text}),
                        document_kit::DocBlock::Bullet { text } => serde_json::json!({"type":"bullet","text":text}),
                        document_kit::DocBlock::Table { rows } => serde_json::json!({"type":"table","rows":rows}),
                    }).collect::<Vec<_>>()
                }).to_string(),
                document_kit::Model::Workbook(wb) => serde_json::json!({
                    "kind": "workbook",
                    "sheets": wb.sheets.iter().map(|s| serde_json::json!({
                        "name": s.name,
                        "rows": document_kit::sheet_grid(s),
                        "formulas": s.cells.values().filter(|c| c.formula.is_some()).map(|c| serde_json::json!({
                            "ref": format!("{}{}", document_kit::col_letters(c.col), c.row + 1),
                            "formula": c.formula
                        })).collect::<Vec<_>>()
                    })).collect::<Vec<_>>()
                }).to_string(),
                document_kit::Model::Deck(deck) => serde_json::json!({
                    "kind": "presentation",
                    "slides": deck.slides.iter().map(|s| serde_json::json!({
                        "title": s.title,
                        "lines": s.lines
                    })).collect::<Vec<_>>()
                }).to_string(),
                document_kit::Model::Text(text) => serde_json::json!({"kind":"text","text":text}).to_string(),
            }
        } else {
            document_kit::model_to_text(&model)
        };
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .map(|n| n.clamp(100, 1_000_000) as usize)
            .unwrap_or(200_000);
        let mut truncated = false;
        let shown = if body.chars().count() > max_chars {
            truncated = true;
            body.chars().take(max_chars).collect::<String>()
        } else {
            body.clone()
        };
        let mut out = format!(
            "document {abs} ({family}, {} bytes)\n\n{shown}",
            bytes.len(),
            abs = abs.display()
        );
        if truncated {
            out.push_str("\n\n[output truncated]");
        }
        if mode != "text" && mode != "json" {
            return Err(anyhow::anyhow!(
                "document_read: 'mode' must be text or json (got {mode:?})"
            ));
        }
        Ok(out)
    }
}

/// document_create
pub struct DocumentCreateTool;

impl Tool for DocumentCreateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "document_create".into(),
            description: "Create a new document file from structured content or Markdown. Formats: docx, xlsx, pptx, pdf, md, html, txt, csv, json; content may be blocks, sheets, slides or markdown/CSV.".into(),
            parameters: object_schema(
                vec!["format", "path"],
                serde_json::json!({
                    "format": { "type": "string", "enum": ["docx", "xlsx", "pptx", "pdf", "md", "html", "txt", "csv", "json"], "description": "Document format to create." },
                    "path": str_param("Destination file path (relative to the workspace; extension must match format)."),
                    "title": str_param("Optional title (for docx/md/doc formats)."),
                    "content": str_param("Text/markdown/CSV content for simple formats."),
                    "blocks": { "type": "array", "description": "Text document blocks: {type: heading|paragraph|bullet|table, text, level, rows}.", "items": { "type": "object" } },
                    "sheets": { "type": "array", "description": "Workbook sheets: {name, rows:[[...]]}.", "items": { "type": "object" } },
                    "rows": { "type": "array", "description": "Single-sheet rows for xlsx/csv.", "items": { "type": "array" } },
                    "slides": { "type": "array", "description": "Presentation slides: {title, bullets:[...]}.", "items": { "type": "object" } }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let format = args
            .get("format")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("document_create: missing required parameter 'format'"))?;
        let raw_path = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("document_create: missing required parameter 'path'"))?;
        let mut path = resolve_path(raw_path);
        let ext = ext_of(&path.to_string_lossy());
        if ext.is_empty() {
            let filename = format!("{}.{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("document"), format);
            path = path.with_file_name(filename);
        } else {
            let family_match = match (format.as_str(), ext.as_str()) {
                ("md", "md" | "markdown") | ("html", "html" | "htm") | ("txt", "txt") | ("csv", "csv") | ("json", "json") | ("docx", "docx") | ("xlsx", "xlsx") | ("pptx", "pptx") | ("pdf", "pdf") => true,
                _ => false,
            };
            if !family_match {
                return Err(anyhow::anyhow!(
                    "document_create: path extension .{ext} does not match format {format}; choose a matching extension"
                ));
            }
        }
        if crate::path_policy::is_refused(&path) {
            return Err(anyhow::anyhow!(
                "document_create: [Edit Refused] {} is refused by path policy",
                path.display()
            ));
        }
        let gen = document_kit::create_document(&format, &args)
            .map_err(|e| kit_err("document_create", "create", raw_path, e))?;
        crate::sandbox::guard_write(&path)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    anyhow::anyhow!("document_create: cannot create directory {}: {e}", parent.display())
                })?;
            }
        }
        std::fs::write(&path, &gen.bytes).map_err(|e| {
            anyhow::anyhow!("document_create: cannot write {}: {e}", path.display())
        })?;
        let abs = std::fs::canonicalize(&path).unwrap_or(path.clone());
        let pages = gen
            .page_count
            .map(|n| format!(", {n} page{}", if n == 1 { "" } else { "s" }))
            .unwrap_or_default();
        Ok(format!(
            "created {} as {format} ({} bytes{pages}){}",
            abs.display(),
            gen.bytes.len(),
            fonts_line(&gen.missing_fonts)
        ))
    }
}

/// document_convert
pub struct DocumentConvertTool;

impl Tool for DocumentConvertTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "document_convert".into(),
            description: "Create a converted copy of a document in another format. Supported: docx/pdf/txt/md/html; xlsx/csv/pdf/md/html; pptx/pdf/md/html. Returns a temporary file to copy with the shell; input is not modified.".into(),
            parameters: object_schema(
                vec!["input", "format"],
                serde_json::json!({
                    "input": str_param("Path to doc, docx, odt, xls, xlsx, ods, ppt, pptx, or odp; not modified."),
                    "format": { "type": "string", "description": "Word: pdf, docx, odt, txt, md, html. Excel: pdf, xlsx, ods, csv, md, html. PowerPoint: pdf, pptx, odp, md, html, txt." },
                    "sheet": str_param("Exact worksheet name for CSV only; required when the workbook has several sheets.")
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let (raw, abs, bytes) = read_input(&args, "document_convert")?;
        let format = args
            .get("format")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("document_convert: missing required parameter 'format'"))?;
        let ext = ext_of(&raw);
        let Some(family) = family_of_ext(&ext) else {
            return Err(anyhow::anyhow!(
                "document_convert: cannot convert {raw:?}: convert accepts doc, docx, odt, xls, xlsx, ods, ppt, pptx, or odp files"
            ));
        };
        if family == Family::Pdf {
            return Err(anyhow::anyhow!(
                "document_convert: cannot convert {raw:?}: convert accepts doc, docx, odt, xls, xlsx, ods, ppt, pptx, or odp files"
            ));
        }
        let allowed = allowed_outputs(family);
        if !allowed.contains(&format.as_str()) {
            return Err(anyhow::anyhow!(
                "document_convert: cannot convert {raw:?} to {format}: this file converts to {}",
                allowed.join(", ")
            ));
        }
        let sheet = args
            .get("sheet")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if sheet.is_some() && format != "csv" {
            return Err(anyhow::anyhow!(
                "document_convert: 'sheet' applies only to CSV conversion"
            ));
        }
        let stem = Path::new(&raw)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "document".into());
        // OpenDocument outputs go through a runtime-probed LibreOffice.
        if matches!(format.as_str(), "odt" | "ods" | "odp") {
            let out_bytes = document_kit::soffice_convert_bytes(
                &abs.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "input".into()),
                &bytes,
                &format,
            )
            .map_err(|e| kit_err("document_convert", "convert", &raw, e))?;
            let out_path = temp_output_path(&stem, &format);
            std::fs::write(&out_path, &out_bytes)
                .map_err(|e| anyhow::anyhow!("document_convert: cannot write output: {e}"))?;
            let gen = document_kit::Generated { bytes: out_bytes, page_count: None, missing_fonts: Vec::new() };
            return Ok(file_report("convert", &abs, &format, &gen, &out_path));
        }
        let model = document_kit::parse_model(&raw, &bytes)
            .map_err(|e| kit_err("document_convert", "convert", &raw, e))?;
        let gen = document_kit::convert_model(&model, &format, sheet.as_deref())
            .map_err(|e| kit_err("document_convert", "convert", &raw, e))?;
        let out_path = temp_output_path(&stem, &format);
        std::fs::write(&out_path, &gen.bytes)
            .map_err(|e| anyhow::anyhow!("document_convert: cannot write output: {e}"))?;
        Ok(file_report("convert", &abs, &format, &gen, &out_path))
    }
}

/// document_render
pub struct DocumentRenderTool;

impl Tool for DocumentRenderTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "document_render".into(),
            description: "Render document pages, slides or worksheet areas as PNG images. Returns saved_path and image lines you can view. Built-in preview renderer; renderer libreoffice/poppler use installed binaries.".into(),
            parameters: object_schema(
                vec!["input"],
                serde_json::json!({
                    "input": str_param("Path to doc, docx, odt, xls, xlsx, ods, ppt, pptx, odp, or pdf; not modified."),
                    "pages": { "type": "array", "items": { "type": "integer" }, "description": "Distinct one-based pages or slides; omit for all. Spreadsheets use sheet and range instead." },
                    "sheet": str_param("Exact worksheet name; omit to render every visible sheet."),
                    "range": str_param("A1 range, such as A1:H40; requires sheet. Omit for the used area."),
                    "dpi": { "type": "integer", "description": "Resolution from 24 to 600; default 144." },
                    "renderer": { "type": "string", "enum": ["libreoffice", "poppler"], "description": "Rendering backend; omit to use the built-in preview renderer. poppler renders pdf only." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let (raw, abs, bytes) = read_input(&args, "document_render")?;
        let ext = ext_of(&raw);
        let family = family_of_ext(&ext).ok_or_else(|| {
            anyhow::anyhow!(
                "document_render: cannot render {raw:?}: render accepts doc, docx, odt, xls, xlsx, ods, ppt, pptx, odp, or pdf files"
            )
        })?;
        let dpi = args
            .get("dpi")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .unwrap_or(DEFAULT_DPI);
        if !(MIN_DPI..=MAX_DPI).contains(&dpi) {
            return Err(anyhow::anyhow!(
                "document_render: 'dpi' must be an integer from {MIN_DPI} to {MAX_DPI}"
            ));
        }
        let renderer = args
            .get("renderer")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if let Some(r) = &renderer {
            if !matches!(r.as_str(), "libreoffice" | "poppler") {
                return Err(anyhow::anyhow!(
                    "document_render: unknown renderer {r:?}; use libreoffice or poppler, or omit for built-in"
                ));
            }
            if r == "poppler" && family != Family::Pdf {
                return Err(anyhow::anyhow!(
                    "document_render: renderer poppler renders only pdf; omit renderer or choose libreoffice"
                ));
            }
        }
        let pages: Option<Vec<usize>> = match args.get("pages") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let arr = v
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("document_render: 'pages' must be an array of one-based integers"))?;
                let mut out = Vec::new();
                for p in arr {
                    let n = p.as_u64().ok_or_else(|| anyhow::anyhow!("document_render: pages must list distinct one-based page numbers"))?;
                    if n == 0 {
                        return Err(anyhow::anyhow!("document_render: pages must list distinct one-based page numbers"));
                    }
                    out.push(n as usize);
                }
                let mut seen = std::collections::HashSet::new();
                if out.is_empty() || !out.iter().all(|p| seen.insert(*p)) {
                    return Err(anyhow::anyhow!("document_render: pages must list distinct one-based page numbers"));
                }
                Some(out)
            }
        };
        let sheet = args
            .get("sheet")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let range = args
            .get("range")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if range.is_some() && sheet.is_none() {
            return Err(anyhow::anyhow!("document_render: range requires sheet"));
        }
        let out = match renderer.as_deref() {
            Some("poppler") => document_kit::render_pdf_with_poppler(&abs, pages.as_deref(), dpi)
                .map_err(|e| kit_err("document_render", "render", &raw, e))?,
            Some("libreoffice") => document_kit::render_with_libreoffice(&abs, pages.as_deref(), dpi)
                .map_err(|e| kit_err("document_render", "render", &raw, e))?,
            _ => {
                let model = document_kit::parse_model(&raw, &bytes)
                    .map_err(|e| kit_err("document_render", "render", &raw, e))?;
                let opts = RenderOptions {
                    pages: pages.clone(),
                    sheet: sheet.clone(),
                    range: range.clone(),
                    dpi,
                    renderer: None,
                };
                document_kit::render_model(&model, &opts)
                    .map_err(|e| kit_err("document_render", "render", &raw, e))?
            }
        };
        if out.images.is_empty() {
            return Err(anyhow::anyhow!(
                "document_render: renderer {} produced no images for {raw:?}",
                out.renderer
            ));
        }
        let dir = document_kit::output_dir().join("rendered");
        let _ = std::fs::create_dir_all(&dir);
        let stem: String = Path::new(&raw)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "document".into())
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let mut lines = vec![format!(
            "Rendered {} image{} of {} ({} in the document) at {} DPI with {}.{}",
            out.images.len(),
            if out.images.len() == 1 { "" } else { "s" },
            abs.display(),
            out.page_count,
            out.dpi,
            out.renderer,
            fonts_line(&out.missing_fonts)
        )];
        for (i, img) in out.images.iter().enumerate() {
            let file = dir.join(format!(
                "{}-{}-{}-{}.png",
                if stem.is_empty() { "document" } else { &stem },
                std::process::id(),
                document_kit::unique_counter(),
                i + 1
            ));
            std::fs::write(&file, &img.bytes)
                .map_err(|e| anyhow::anyhow!("document_render: cannot write rendered image: {e}"))?;
            lines.push(format!("{}: {}x{} px", img.label, img.width, img.height));
            lines.push(format!("saved_path:{}", file.display()));
            lines.push(format!("image: ![{}]({})", img.label.replace(']', ")"), file.display()));
        }
        Ok(lines.join("\n"))
    }
}

/// document_recalculate
pub struct DocumentRecalculateTool;

impl Tool for DocumentRecalculateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "document_recalculate".into(),
            description: "Recompute spreadsheet formulas and return a temporary workbook. Copy it with the shell; the input is not modified.".into(),
            parameters: object_schema(
                vec!["input", "format"],
                serde_json::json!({
                    "input": str_param("Path to an xls, xlsx, or ods workbook; not modified."),
                    "format": { "type": "string", "enum": ["xlsx", "ods"], "description": "Output workbook format." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let (raw, abs, bytes) = read_input(&args, "document_recalculate")?;
        let format = args
            .get("format")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("document_recalculate: missing required parameter 'format'"))?;
        let ext = ext_of(&raw);
        if !matches!(ext.as_str(), "xls" | "xlsx" | "ods") {
            return Err(anyhow::anyhow!(
                "document_recalculate: cannot recalculate {raw:?}: recalculate accepts xls, xlsx, or ods workbooks"
            ));
        }
        if !matches!(format.as_str(), "xlsx" | "ods") {
            return Err(anyhow::anyhow!(
                "document_recalculate: output format must be xlsx or ods (got {format:?})"
            ));
        }
        let stem = Path::new(&raw)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "workbook".into());
        if format == "ods" || ext == "ods" || ext == "xls" {
            // ODS / legacy XLS require LibreOffice for read/write.
            if document_kit::find_soffice().is_none() {
                return Err(anyhow::anyhow!(
                    "document_recalculate: cannot recalculate {raw:?}: LibreOffice (soffice) is not installed [OFFICE_UNAVAILABLE]"
                ));
            }
            if format == "ods" {
                let out_bytes = document_kit::soffice_convert_bytes(
                    &abs.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "input.xlsx".into()),
                    &bytes,
                    "ods",
                )
                .map_err(|e| kit_err("document_recalculate", "recalculate", &raw, e))?;
                let out_path = temp_output_path(&stem, "ods");
                std::fs::write(&out_path, &out_bytes)
                    .map_err(|e| anyhow::anyhow!("document_recalculate: cannot write output: {e}"))?;
                let gen = document_kit::Generated { bytes: out_bytes, page_count: None, missing_fonts: Vec::new() };
                return Ok(file_report("recalculate", &abs, "ods", &gen, &out_path));
            }
        }
        let model = document_kit::parse_model(&raw, &bytes)
            .map_err(|e| kit_err("document_recalculate", "recalculate", &raw, e))?;
        let document_kit::Model::Workbook(wb) = model else {
            return Err(anyhow::anyhow!(
                "document_recalculate: {raw:?} is not a spreadsheet workbook"
            ));
        };
        let recalculated = document_kit::recalculate_workbook(&wb)
            .map_err(|e| kit_err("document_recalculate", "recalculate", &raw, e))?;
        let gen = document_kit::Generated {
            bytes: document_kit::xlsx_bytes(&recalculated),
            page_count: Some(recalculated.sheets.len().max(1)),
            missing_fonts: Vec::new(),
        };
        let out_path = temp_output_path(&stem, &format);
        std::fs::write(&out_path, &gen.bytes)
            .map_err(|e| anyhow::anyhow!("document_recalculate: cannot write output: {e}"))?;
        Ok(file_report("recalculate", &abs, &format, &gen, &out_path))
    }
}
