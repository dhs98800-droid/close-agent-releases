use super::*;

/// 5x7 column bitmap font subset (uppercase + digits + punctuation). Lowercase
/// letters map to their uppercase glyph; unknown glyphs draw a hollow box.
pub(super) fn glyph_columns(c: char) -> [u8; 5] {
    let up = c.to_ascii_uppercase();
    match up {
        'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        'I' => [0x00, 0x41, 0x7F, 0x41, 0x00],
        'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        'O' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
        'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        'Q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
        'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        'V' => [0x1F, 0x20, 0x40, 0x20, 0x1F],
        'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        '0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        '1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        '.' => [0x00, 0x00, 0x60, 0x60, 0x00],
        ',' => [0x00, 0x00, 0x50, 0x30, 0x00],
        ':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        ';' => [0x00, 0x56, 0x36, 0x00, 0x00],
        '-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        '_' => [0x40, 0x40, 0x40, 0x40, 0x40],
        '+' => [0x08, 0x08, 0x3E, 0x08, 0x08],
        '=' => [0x14, 0x14, 0x14, 0x14, 0x14],
        '/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        '%' => [0x23, 0x13, 0x08, 0x64, 0x62],
        '(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
        ')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
        '[' => [0x00, 0x7F, 0x41, 0x41, 0x00],
        ']' => [0x00, 0x41, 0x41, 0x7F, 0x00],
        '$' => [0x24, 0x4A, 0x7F, 0x4A, 0x12],
        '#' => [0x14, 0x7F, 0x14, 0x7F, 0x14],
        '!' => [0x00, 0x00, 0x5F, 0x00, 0x00],
        '?' => [0x02, 0x01, 0x51, 0x09, 0x06],
        '*' => [0x14, 0x08, 0x3E, 0x08, 0x14],
        ' ' => [0x00; 5],
        '\t' => [0x00; 5],
        _ if !up.is_ascii() => [0x7F, 0x41, 0x41, 0x41, 0x7F],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

pub(super) fn draw_char(img: &mut image::RgbaImage, x: i32, y: i32, ch: char, scale: u32) {
    let glyph = glyph_columns(ch);
    let color = image::Rgba([20, 20, 24, 255]);
    for (ci, col) in glyph.iter().enumerate() {
        for row in 0..7u32 {
            if col & (1 << row) != 0 {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = x + (ci as u32 * scale + dx) as i32;
                        let py = y + (row * scale + dy) as i32;
                        if px >= 0
                            && py >= 0
                            && (px as u32) < img.width()
                            && (py as u32) < img.height()
                        {
                            img.put_pixel(px as u32, py as u32, color);
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn render_lines_to_png(
    lines: &[String],
    dpi: u32,
) -> Result<(u32, u32, Vec<u8>), KitError> {
    let scale = ((dpi as f32) / 144.0 * 2.0).round().max(1.0) as u32;
    let char_w = 6 * scale;
    let line_h = 10 * scale;
    let margin = 8 * scale;
    let max_chars = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(20, 160) as u32;
    let width = (max_chars * char_w + margin * 2).clamp(320, 2400);
    let height = (lines.len() as u32 * line_h + margin * 2).clamp(160, 6000);
    let mut img = image::RgbaImage::from_pixel(width, height, image::Rgba([255, 255, 255, 255]));
    for (li, line) in lines.iter().enumerate() {
        let mut x = margin as i32;
        let y = margin as i32 + li as i32 * line_h as i32;
        if y + 7 * scale as i32 > height as i32 {
            break;
        }
        for ch in line.chars() {
            if x + 5 * scale as i32 > width as i32 {
                break;
            }
            draw_char(&mut img, x, y, ch, scale);
            x += char_w as i32;
        }
    }
    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .map_err(|e| KitError::new(ERR_CONVERSION_FAILED, format!("PNG encode failed: {e}")))?;
    Ok((width, height, bytes))
}

pub(super) fn doc_render_lines(doc: &ParsedDoc) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for block in &doc.blocks {
        match block {
            DocBlock::Heading { text, .. } => {
                for l in wrap_line(text, 90) {
                    lines.push(l);
                }
                lines.push(String::new());
            }
            DocBlock::Paragraph { text } => {
                for l in wrap_line(text, 90) {
                    lines.push(l);
                }
            }
            DocBlock::Bullet { text } => {
                for l in wrap_line(&format!("- {text}"), 90) {
                    lines.push(l);
                }
            }
            DocBlock::Table { rows } => {
                for row in rows {
                    lines.push(row.join(" | "));
                }
            }
        }
    }
    if lines.is_empty() {
        lines.push("(empty document)".to_string());
    }
    lines
}

pub(super) fn parse_a1_range(range: &str) -> Result<(usize, usize, usize, usize), KitError> {
    let trimmed = range.trim();
    let (a, b) = trimmed.split_once(':').ok_or_else(|| {
        KitError::new(
            ERR_INVALID_REQUEST,
            format!("range must be an A1:B2 rectangle, got {range:?}"),
        )
    })?;
    let parse_cell = |s: &str| -> Result<(usize, usize), KitError> {
        let s = s.trim().trim_start_matches('$');
        let col = col_from_ref(s).ok_or_else(|| {
            KitError::new(ERR_INVALID_REQUEST, format!("bad range endpoint {s:?}"))
        })?;
        let row: usize = s
            .chars()
            .skip_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .parse()
            .map_err(|_| KitError::new(ERR_INVALID_REQUEST, format!("bad range endpoint {s:?}")))?;
        if row == 0 {
            return Err(KitError::new(
                ERR_INVALID_REQUEST,
                "range rows are one-based",
            ));
        }
        Ok((row - 1, col))
    };
    let (r1, c1) = parse_cell(a)?;
    let (r2, c2) = parse_cell(b)?;
    if r1 > r2 || c1 > c2 {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            format!("range {range:?} is inverted"),
        ));
    }
    Ok((r1, c1, r2, c2))
}

pub(super) fn workbook_pages(
    wb: &Workbook,
    opts: &RenderOptions,
) -> Result<Vec<PageSpec>, KitError> {
    if opts.range.is_some() && opts.sheet.is_none() {
        return Err(KitError::new(ERR_INVALID_REQUEST, "range requires sheet"));
    }
    if let Some(sheet_name) = &opts.sheet {
        if sheet_name.trim().is_empty() {
            return Err(KitError::new(
                ERR_INVALID_REQUEST,
                "sheet must be an exact worksheet name",
            ));
        }
        let sheet = wb
            .sheets
            .iter()
            .find(|s| &s.name == sheet_name)
            .ok_or_else(|| {
                KitError::new(
                    ERR_INVALID_REQUEST,
                    format!(
                        "unknown worksheet {sheet_name:?}; sheets: {}",
                        wb.sheets
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            })?;
        return Ok(vec![sheet_page_spec(sheet, opts.range.as_deref())?]);
    }
    Ok(wb
        .sheets
        .iter()
        .map(|s| sheet_page_spec(s, None))
        .collect::<Result<Vec<_>, _>>()?)
}

pub(super) fn sheet_page_spec(sheet: &Sheet, range: Option<&str>) -> Result<PageSpec, KitError> {
    let (r0, c0, r1, c1) = match range {
        Some(r) => parse_a1_range(r)?,
        None => (
            0,
            0,
            if sheet.max_row == 0 {
                0
            } else {
                sheet.max_row.saturating_sub(1).min(39)
            },
            if sheet.max_col == 0 {
                0
            } else {
                sheet.max_col.saturating_sub(1).min(11)
            },
        ),
    };
    let mut lines = Vec::new();
    lines.push(format!("Sheet: {}", sheet.name));
    let truncated_rows = r1 + 1 < sheet.max_row;
    let truncated_cols = c1 + 1 < sheet.max_col;
    let mut col_widths = vec![4usize; c1 - c0 + 1];
    for r in r0..=r1.min(sheet.max_row.saturating_sub(1).max(r0)) {
        for (ci, c) in (c0..=c1).enumerate() {
            let text = sheet.display((r, c));
            col_widths[ci] = col_widths[ci].max(text.chars().count().min(24));
        }
    }
    lines.push(String::new());
    for r in r0..=r1.min(sheet.max_row.saturating_sub(1).max(r0)) {
        let mut row = format!("{:>3} | ", r + 1);
        for (ci, c) in (c0..=c1).enumerate() {
            let mut cell = sheet.display((r, c));
            if cell.chars().count() > 24 {
                cell = format!("{}...", cell.chars().take(21).collect::<String>());
            }
            row.push_str(&format!("{:<width$} | ", cell, width = col_widths[ci]));
        }
        lines.push(row);
    }
    if truncated_rows || truncated_cols {
        lines.push(String::new());
        lines.push(format!(
            "(preview clipped: {} rows x {} columns; use sheet/range or document_convert for the full data)",
            sheet.max_row, sheet.max_col
        ));
    }
    Ok(PageSpec {
        label: match range {
            Some(r) => format!("Sheet \"{}\" {r}", sheet.name),
            None => format!("Sheet \"{}\"", sheet.name),
        },
        page: None,
        sheet: Some(sheet.name.clone()),
        range: range.map(|s| s.to_string()),
        lines,
    })
}

pub(super) fn page_specs_for(
    model: &Model,
    opts: &RenderOptions,
) -> Result<Vec<PageSpec>, KitError> {
    match model {
        Model::Doc(doc) => {
            let mut lines = doc_render_lines(doc);
            let mut pages = Vec::new();
            let mut page_no = 1usize;
            while !lines.is_empty() {
                let chunk: Vec<String> = if lines.len() > 48 {
                    lines.drain(..48).collect()
                } else {
                    lines.drain(..).collect()
                };
                pages.push(PageSpec {
                    label: format!("Page {page_no}"),
                    page: Some(page_no),
                    sheet: None,
                    range: None,
                    lines: chunk,
                });
                page_no += 1;
            }
            if pages.is_empty() {
                pages.push(PageSpec {
                    label: "Page 1".into(),
                    page: Some(1),
                    sheet: None,
                    range: None,
                    lines: vec!["(empty document)".into()],
                });
            }
            Ok(pages)
        }
        Model::Workbook(wb) => workbook_pages(wb, opts),
        Model::Deck(deck) => {
            let mut pages = Vec::new();
            for (i, slide) in deck.slides.iter().enumerate() {
                let mut lines = Vec::new();
                lines.push(
                    slide
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("Slide {}", i + 1)),
                );
                lines.push(String::new());
                for l in &slide.lines {
                    for w in wrap_line(&format!("- {l}"), 90) {
                        lines.push(w);
                    }
                }
                pages.push(PageSpec {
                    label: format!("Page {}", i + 1),
                    page: Some(i + 1),
                    sheet: None,
                    range: None,
                    lines,
                });
            }
            if pages.is_empty() {
                pages.push(PageSpec {
                    label: "Page 1".into(),
                    page: Some(1),
                    sheet: None,
                    range: None,
                    lines: vec!["(empty deck)".into()],
                });
            }
            Ok(pages)
        }
        Model::Text(text) => {
            let raw: Vec<String> = text.lines().map(|l| l.trim_end().to_string()).collect();
            let mut wrapped: Vec<String> = Vec::new();
            for l in raw {
                wrapped.extend(wrap_line(&l, 95));
            }
            if wrapped.is_empty() {
                wrapped.push("(empty document)".into());
            }
            let mut pages = Vec::new();
            let mut n = 1usize;
            let mut idx = 0usize;
            while idx < wrapped.len() {
                let end = (idx + 52).min(wrapped.len());
                pages.push(PageSpec {
                    label: format!("Page {n}"),
                    page: Some(n),
                    sheet: None,
                    range: None,
                    lines: wrapped[idx..end].to_vec(),
                });
                idx = end;
                n += 1;
            }
            Ok(pages)
        }
    }
}

/// Built-in renderer: renders document pages / slides / worksheet areas to PNG.
pub fn render_model(model: &Model, opts: &RenderOptions) -> Result<RenderOutput, KitError> {
    let dpi = if opts.dpi == 0 { DEFAULT_DPI } else { opts.dpi };
    if !(MIN_DPI..=MAX_DPI).contains(&dpi) {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            format!("dpi must be an integer from {MIN_DPI} to {MAX_DPI}"),
        ));
    }
    let is_workbook = matches!(model, Model::Workbook(_));
    if let Some(pages) = &opts.pages {
        if is_workbook {
            return Err(KitError::new(
                ERR_INVALID_REQUEST,
                "pages does not apply to spreadsheets; select sheet and range instead",
            ));
        }
        if pages.is_empty() || pages.iter().any(|p| *p == 0) {
            return Err(KitError::new(
                ERR_INVALID_REQUEST,
                "pages must list distinct one-based page numbers",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        if !pages.iter().all(|p| seen.insert(*p)) {
            return Err(KitError::new(
                ERR_INVALID_REQUEST,
                "pages must list distinct one-based page numbers",
            ));
        }
    }
    let specs = page_specs_for(model, opts)?;
    let page_count = specs.len();
    let selected: Vec<&PageSpec> = match &opts.pages {
        Some(pages) => {
            let mut out = Vec::new();
            for p in pages {
                let spec = specs.get(*p - 1).ok_or_else(|| {
                    KitError::new(
                        ERR_INVALID_REQUEST,
                        format!("page {p} is out of range (1..{page_count})"),
                    )
                })?;
                out.push(spec);
            }
            out
        }
        None => specs.iter().collect(),
    };
    if selected.len() > MAX_RENDER_IMAGES {
        return Err(KitError::new(
            ERR_OUTPUT_TOO_LARGE,
            format!(
                "render would return {} images, over the {MAX_RENDER_IMAGES}-image limit; select fewer pages",
                selected.len()
            ),
        ));
    }
    let mut images = Vec::new();
    for spec in selected {
        let (width, height, bytes) = render_lines_to_png(&spec.lines, dpi)?;
        images.push(RenderedImage {
            label: spec.label.clone(),
            page: spec.page,
            sheet: spec.sheet.clone(),
            range: spec.range.clone(),
            width,
            height,
            bytes,
        });
    }
    Ok(RenderOutput {
        renderer: "builtin".to_string(),
        page_count,
        dpi,
        images,
        missing_fonts: Vec::new(),
    })
}

pub(super) fn image_dimensions(bytes: &[u8]) -> (u32, u32) {
    image::load_from_memory(bytes)
        .map(|img| (img.width(), img.height()))
        .unwrap_or((0, 0))
}

pub(super) fn collect_pngs(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            std::fs::read(&p)
                .ok()
                .map(|b| (p.to_string_lossy().to_string(), b))
        })
        .collect()
}

/// Render a PDF with poppler's pdftoppm (requires the local binary).
pub fn render_pdf_with_poppler(
    pdf_path: &Path,
    pages: Option<&[usize]>,
    dpi: u32,
) -> Result<RenderOutput, KitError> {
    if !(MIN_DPI..=MAX_DPI).contains(&dpi) {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            format!("dpi must be an integer from {MIN_DPI} to {MAX_DPI}"),
        ));
    }
    let bin = find_pdftoppm().ok_or_else(|| {
        KitError::new(
            ERR_UNAVAILABLE,
            "poppler (pdftoppm) is not installed; omit renderer for the built-in preview renderer",
        )
    })?;
    let dir = output_dir().join(format!(
        "poppler-{}-{}",
        std::process::id(),
        unique_counter()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| {
        KitError::new(
            ERR_CONVERSION_FAILED,
            format!("cannot create render dir: {e}"),
        )
    })?;
    let prefix = dir.join("page");
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("-png").arg("-r").arg(dpi.to_string());
    if let Some(pages) = pages {
        if !pages.is_empty() {
            let min = pages.iter().min().copied().unwrap_or(1);
            let max = pages.iter().max().copied().unwrap_or(min);
            cmd.arg("-f")
                .arg(min.to_string())
                .arg("-l")
                .arg(max.to_string());
        }
    }
    let status = cmd
        .arg(&pdf_path)
        .arg(&prefix)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| KitError::new(ERR_UNAVAILABLE, format!("pdftoppm failed to start: {e}")))?;
    if !status.success() {
        return Err(KitError::new(
            ERR_CONVERSION_FAILED,
            format!("pdftoppm failed with status {status}"),
        ));
    }
    let pngs = collect_pngs(&dir);
    let mut images = Vec::new();
    let mut page_no = pages.and_then(|p| p.iter().min().copied()).unwrap_or(1);
    let reported_total = images.len().max(pngs.len());
    for (_, bytes) in pngs {
        let (width, height) = image_dimensions(&bytes);
        images.push(RenderedImage {
            label: format!("Page {page_no}"),
            page: Some(page_no),
            sheet: None,
            range: None,
            width,
            height,
            bytes,
        });
        page_no += 1;
    }
    if let Some(selected) = pages {
        let set: std::collections::HashSet<usize> = selected.iter().copied().collect();
        images.retain(|img| img.page.map(|p| set.contains(&p)).unwrap_or(true));
        // Re-label sequentially when a sparse selection was rendered from min..max.
        for (i, img) in images.iter_mut().enumerate() {
            let page = selected.get(i).copied().unwrap_or(i + 1);
            img.page = Some(page);
            img.label = format!("Page {page}");
        }
    }
    Ok(RenderOutput {
        renderer: "poppler".to_string(),
        page_count: reported_total,
        dpi,
        images,
        missing_fonts: Vec::new(),
    })
}

/// Render with LibreOffice (soffice -> PDF) then poppler (PDF -> PNG).
pub fn render_with_libreoffice(
    input_path: &Path,
    pages: Option<&[usize]>,
    dpi: u32,
) -> Result<RenderOutput, KitError> {
    let soffice = find_soffice().ok_or_else(|| {
        KitError::new(
            ERR_UNAVAILABLE,
            "LibreOffice (soffice) is not installed; omit renderer for the built-in preview renderer",
        )
    })?;
    if find_pdftoppm().is_none() {
        return Err(KitError::new(
            ERR_UNAVAILABLE,
            "LibreOffice rendering needs poppler (pdftoppm) to rasterize PDF output; omit renderer for the built-in preview renderer",
        ));
    }
    let dir = output_dir().join(format!("lo-{}-{}", std::process::id(), unique_counter()));
    std::fs::create_dir_all(&dir).map_err(|e| {
        KitError::new(
            ERR_CONVERSION_FAILED,
            format!("cannot create render dir: {e}"),
        )
    })?;
    let profile = dir.join("profile");
    std::fs::create_dir_all(&profile).ok();
    let status = std::process::Command::new(soffice)
        .arg(format!(
            "-env:UserInstallation=file://{}",
            profile.display()
        ))
        .arg("--headless")
        .arg("--convert-to")
        .arg("pdf")
        .arg("--outdir")
        .arg(&dir)
        .arg(input_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| KitError::new(ERR_UNAVAILABLE, format!("LibreOffice failed to start: {e}")))?;
    if !status.success() {
        return Err(KitError::new(
            ERR_CONVERSION_FAILED,
            format!("LibreOffice conversion failed ({status})"),
        ));
    }
    let stem = input_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "doc".to_string());
    let pdf = dir.join(format!("{stem}.pdf"));
    if !pdf.is_file() {
        return Err(KitError::new(
            ERR_CONVERSION_FAILED,
            "LibreOffice produced no PDF output",
        ));
    }
    let mut out = render_pdf_with_poppler(&pdf, pages, dpi)?;
    out.renderer = "libreoffice".to_string();
    Ok(out)
}
