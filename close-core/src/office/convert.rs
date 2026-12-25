use super::*;

impl OfficeError {
    pub(super) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OfficeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for OfficeError {}

/// Convert one document to a target format; returns produced bytes.
pub fn convert_bytes(
    filename: &str,
    bytes: &[u8],
    format: &str,
) -> Result<(Vec<u8>, Converted), OfficeError> {
    let format = format.trim().to_ascii_lowercase();
    let format = format.trim_start_matches('.').to_string();
    let ext = extension_of(filename);
    let family = family_of_extension(&ext).ok_or_else(|| {
        OfficeError::new(
            "unsupported-format",
            format!("cannot convert \"{filename}\": unsupported extension"),
        )
    })?;
    if family == Family::Pdf {
        return Err(OfficeError::new(
            "unsupported-format",
            format!("cannot convert \"{filename}\": pdf is an input-only format"),
        ));
    }
    let allowed = conversion_outputs(family);
    if !allowed.contains(&format.as_str()) {
        return Err(OfficeError::new(
            "unsupported-format",
            format!(
                "cannot convert \"{filename}\" to {format}: this file converts to {}",
                allowed.join(", ")
            ),
        ));
    }
    let doc = read_family(&ext, bytes)?;
    let (out, page_count): (Vec<u8>, usize) = match format.as_str() {
        "txt" => (doc.plain_text().into_bytes(), 0),
        "md" => {
            let md = match &doc {
                ReadDocument::Text(d) => d.markdown(),
                ReadDocument::Workbook(wb) => wb
                    .sheets
                    .iter()
                    .map(|s| format!("## {}\n\n{}", s.name, to_markdown_table(&s.rows)))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                ReadDocument::Presentation(deck) => deck
                    .slides
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let mut out = format!("## Slide {}\n\n{}", i + 1, s.title);
                        for b in &s.bullets {
                            out.push_str(&format!("\n- {b}"));
                        }
                        out
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            };
            (md.into_bytes(), 0)
        }
        "html" => {
            let text = doc.plain_text();
            let html = format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>Document</title></head><body><pre>{}</pre></body></html>",
                xml_escape(&text)
            );
            (html.into_bytes(), 0)
        }
        "docx" => {
            let text_doc = match &doc {
                ReadDocument::Text(d) => d.clone(),
                other => TextDoc::from_plain(&other.plain_text()),
            };
            let out = write_docx(&text_doc);
            (out, 0)
        }
        "odt" => {
            let text_doc = match &doc {
                ReadDocument::Text(d) => d.clone(),
                other => TextDoc::from_plain(&other.plain_text()),
            };
            (write_odt(&text_doc), 0)
        }
        "xlsx" => {
            let wb = match &doc {
                ReadDocument::Workbook(w) => w.clone(),
                other => csv_to_workbook(&other.plain_text()),
            };
            (write_xlsx(&wb), 0)
        }
        "ods" => {
            let wb = match &doc {
                ReadDocument::Workbook(w) => w.clone(),
                other => csv_to_workbook(&other.plain_text()),
            };
            (write_ods(&wb), 0)
        }
        "csv" => {
            let wb = match &doc {
                ReadDocument::Workbook(w) => w.clone(),
                other => csv_to_workbook(&other.plain_text()),
            };
            let rows = wb
                .sheets
                .first()
                .map(|s| s.rows.clone())
                .unwrap_or_default();
            (to_csv(&rows).into_bytes(), 0)
        }
        "json" => {
            let wb = match &doc {
                ReadDocument::Workbook(w) => w.clone(),
                other => csv_to_workbook(&other.plain_text()),
            };
            let value = json!({
                "sheets": wb.sheets.iter().map(|s| json!({"name": s.name, "rows": s.rows})).collect::<Vec<_>>()
            });
            (serde_json::to_vec_pretty(&value).unwrap_or_default(), 0)
        }
        "pptx" => {
            let deck = match &doc {
                ReadDocument::Presentation(d) => d.clone(),
                other => text_to_deck(&other.plain_text()),
            };
            (write_pptx(&deck), deck.slides.len())
        }
        "odp" => {
            let deck = match &doc {
                ReadDocument::Presentation(d) => d.clone(),
                other => text_to_deck(&other.plain_text()),
            };
            (write_odp(&deck), deck.slides.len())
        }
        "pdf" => {
            let text = doc.plain_text();
            let lines = text.lines().count().max(1);
            (write_pdf(&text), lines.div_ceil(55))
        }
        other => {
            return Err(OfficeError::new(
                "unsupported-format",
                format!("unsupported output format '{other}'"),
            ));
        }
    };
    Ok((
        out.clone(),
        Converted {
            format,
            bytes: out.len(),
            page_count,
        },
    ))
}

pub(super) fn csv_to_workbook(text: &str) -> Workbook {
    Workbook {
        sheets: vec![Sheet {
            name: "Sheet1".into(),
            rows: parse_csv(text, ','),
        }],
    }
}

pub(super) fn text_to_deck(text: &str) -> Deck {
    let slides: Vec<Slide> = text
        .split("\n\n")
        .filter(|s| !s.trim().is_empty())
        .map(|chunk| {
            let mut lines = chunk.lines();
            Slide {
                title: lines.next().unwrap_or("").to_string(),
                bullets: lines.map(str::to_string).collect(),
            }
        })
        .collect();
    Deck { slides }
}

/// Recalculate a workbook and emit it in xlsx or ods (validating the target).
pub fn recalculate_bytes(
    filename: &str,
    bytes: &[u8],
    format: &str,
) -> Result<(Vec<u8>, Converted), OfficeError> {
    let ext = extension_of(filename);
    let family = family_of_extension(&ext).ok_or_else(|| {
        OfficeError::new(
            "unsupported-format",
            format!("cannot recalculate \"{filename}\""),
        )
    })?;
    if family != Family::Spreadsheet {
        return Err(OfficeError::new(
            "unsupported-format",
            format!("cannot recalculate \"{filename}\": recalculate accepts xls, xlsx, or ods workbooks"),
        ));
    }
    let format = format.trim().to_ascii_lowercase();
    if !RECALCULATION_FORMATS.contains(&format.as_str()) {
        return Err(OfficeError::new(
            "unsupported-format",
            format!(
                "recalculate format must be one of {}",
                RECALCULATION_FORMATS.join(", ")
            ),
        ));
    }
    let doc = read_family(&ext, bytes)?;
    let wb = match doc {
        ReadDocument::Workbook(w) => w,
        other => csv_to_workbook(&other.plain_text()),
    };
    let out = if format == "xlsx" {
        write_xlsx(&wb)
    } else {
        write_ods(&wb)
    };
    let converted = Converted {
        format,
        bytes: out.len(),
        page_count: 0,
    };
    Ok((out, converted))
}

/// Validate render arguments against the input family (mirrors
/// checkRenderArguments in reference tool-document/formats.ts).
pub fn validate_render_args(args: &RenderArgs) -> Result<Family, OfficeError> {
    let ext = extension_of(&args.input);
    let family = family_of_extension(&ext).ok_or_else(|| {
        OfficeError::new(
            "invalid-args",
            format!("cannot render \"{}\": render accepts doc, docx, odt, xls, xlsx, ods, ppt, pptx, odp, or pdf files", args.input),
        )
    })?;
    if let Some(pages) = &args.pages {
        if family == Family::Spreadsheet {
            return Err(OfficeError::new(
                "invalid-args",
                "pages does not apply to spreadsheets; select sheet and range instead",
            ));
        }
        if pages.is_empty()
            || pages.iter().any(|p| *p == 0)
            || pages
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != pages.len()
        {
            return Err(OfficeError::new(
                "invalid-args",
                "pages must list distinct one-based page numbers",
            ));
        }
    }
    if family != Family::Spreadsheet && args.sheet.is_some() {
        return Err(OfficeError::new(
            "invalid-args",
            "sheet applies only to spreadsheets",
        ));
    }
    if args.range.is_some() && args.sheet.is_none() {
        return Err(OfficeError::new("invalid-args", "range requires sheet"));
    }
    if args
        .sheet
        .as_deref()
        .map(|s| s.trim().is_empty())
        .unwrap_or(false)
    {
        return Err(OfficeError::new(
            "invalid-args",
            "sheet must be an exact worksheet name",
        ));
    }
    if let Some(dpi) = args.dpi {
        if !(24..=600).contains(&dpi) {
            return Err(OfficeError::new(
                "invalid-args",
                "dpi must be an integer from 24 to 600",
            ));
        }
    }
    if let Some(renderer) = args.renderer.as_deref() {
        if !matches!(renderer, "libreoffice" | "poppler" | "close-preview") {
            return Err(OfficeError::new(
                "invalid-args",
                "renderer must be libreoffice, poppler or close-preview",
            ));
        }
        if renderer == "poppler" && family != Family::Pdf {
            return Err(OfficeError::new(
                "invalid-args",
                "renderer poppler renders only pdf; omit renderer or choose libreoffice",
            ));
        }
    }
    Ok(family)
}

pub(super) fn apply_range(
    rows: &[Vec<String>],
    range: &str,
) -> Result<Vec<Vec<String>>, OfficeError> {
    let range = range.trim().to_ascii_uppercase();
    let (start, end) = range.split_once(':').ok_or_else(|| {
        OfficeError::new(
            "invalid-args",
            format!("range \"{range}\" must be an A1 range such as A1:H40"),
        )
    })?;
    let parse_ref = |r: &str| -> Result<(usize, usize), OfficeError> {
        let letters: String = r.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let digits: String = r.chars().skip_while(|c| c.is_ascii_alphabetic()).collect();
        if letters.is_empty() || digits.is_empty() || letters.len() > 3 {
            return Err(OfficeError::new(
                "invalid-args",
                format!("range endpoint '{r}' is not an A1 cell"),
            ));
        }
        let mut col = 0usize;
        for ch in letters.chars() {
            col = col * 26 + (ch as usize - 'A' as usize + 1);
        }
        let row: usize = digits.parse().map_err(|_| {
            OfficeError::new(
                "invalid-args",
                format!("range endpoint '{r}' is not an A1 cell"),
            )
        })?;
        if row == 0 || col == 0 {
            return Err(OfficeError::new(
                "invalid-args",
                "range endpoints are one-based",
            ));
        }
        Ok((row - 1, col - 1))
    };
    let (r1, c1) = parse_ref(&start)?;
    let (r2, c2) = parse_ref(&end)?;
    if r2 < r1 || c2 < c1 {
        return Err(OfficeError::new(
            "invalid-args",
            "range end must not precede its start",
        ));
    }
    let mut out = Vec::new();
    for r in r1..=r2 {
        let mut row = Vec::new();
        for c in c1..=c2 {
            row.push(
                rows.get(r)
                    .and_then(|x| x.get(c))
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        out.push(row);
    }
    Ok(out)
}

/// Render a document into HTML/text preview pages with argument validation.
pub fn render_document(
    filename: &str,
    bytes: &[u8],
    args: &RenderArgs,
) -> Result<RenderResult, OfficeError> {
    let check = RenderArgs {
        input: filename.to_string(),
        ..args.clone()
    };
    let family = validate_render_args(&check)?;
    if let Some(r) = args.renderer.as_deref() {
        if r == "libreoffice" || r == "poppler" {
            // External backends are optional: report unavailable honestly rather
            // than silently claiming their output.
            return Err(OfficeError::new(
                "unavailable",
                format!("renderer {r} is not bundled; omit renderer to use close-preview"),
            ));
        }
    }
    let ext = extension_of(filename);
    let doc = read_family(&ext, bytes)?;
    match (&doc, family) {
        (ReadDocument::Workbook(wb), Family::Spreadsheet) => {
            let mut pages = Vec::new();
            for sheet in &wb.sheets {
                if let Some(want) = &args.sheet {
                    if &sheet.name != want {
                        continue;
                    }
                }
                let rows = match &args.range {
                    Some(range) => apply_range(&sheet.rows, range)?,
                    None => sheet.rows.clone(),
                };
                let text = to_csv(&rows);
                let html = format!("<table>{}</table>", table_html(&rows));
                pages.push(RenderedPage {
                    page: None,
                    sheet: Some(sheet.name.clone()),
                    range: args.range.clone(),
                    html,
                    text,
                });
            }
            if pages.is_empty() {
                return Err(OfficeError::new(
                    "not-found",
                    format!(
                        "worksheet {:?} not found",
                        args.sheet.as_deref().unwrap_or("")
                    ),
                ));
            }
            Ok(RenderResult {
                renderer: "close-preview".into(),
                page_count: pages.len(),
                pages,
                missing_fonts: vec![],
            })
        }
        _ => {
            let text = match &doc {
                ReadDocument::Text(d) => d.plain_text(),
                other => other.plain_text(),
            };
            let per_page = 55usize;
            let chunks: Vec<String> = text
                .lines()
                .collect::<Vec<_>>()
                .chunks(per_page)
                .map(|c| c.join("\n"))
                .collect();
            let total = chunks.len().max(1);
            let wanted: Vec<usize> = match &args.pages {
                Some(pages) => {
                    if let Some(bad) = pages.iter().find(|p| **p > total) {
                        return Err(OfficeError::new(
                            "invalid-args",
                            format!("page {bad} is beyond the {total}-page document"),
                        ));
                    }
                    pages.clone()
                }
                None => (1..=total).collect(),
            };
            let mut pages = Vec::new();
            for p in wanted {
                let text = chunks.get(p - 1).cloned().unwrap_or_default();
                let html = format!(
                    "<div class=\"page\" data-page=\"{p}\"><pre>{}</pre></div>",
                    xml_escape(&text)
                );
                pages.push(RenderedPage {
                    page: Some(p),
                    sheet: None,
                    range: None,
                    html,
                    text,
                });
            }
            Ok(RenderResult {
                renderer: "close-preview".into(),
                page_count: total,
                pages,
                missing_fonts: vec![],
            })
        }
    }
}

pub(super) fn table_html(rows: &[Vec<String>]) -> String {
    rows.iter()
        .map(|r| {
            let cells = r
                .iter()
                .map(|c| format!("<td>{}</td>", xml_escape(c)))
                .collect::<Vec<_>>()
                .join("");
            format!("<tr>{cells}</tr>")
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Write converted output to a path, refusing to modify the input file.
pub fn save_converted(input: &Path, output: &Path, bytes: &[u8]) -> Result<(), OfficeError> {
    if let (Ok(a), Ok(b)) = (input.canonicalize(), output.canonicalize()) {
        if a == b {
            return Err(OfficeError::new(
                "invalid-args",
                "refusing to replace the input file; choose a different output path",
            ));
        }
    }
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir).map_err(|e| OfficeError::new("io", e.to_string()))?;
    }
    std::fs::write(output, bytes).map_err(|e| OfficeError::new("io", e.to_string()))
}
