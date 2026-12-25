use super::*;

// --------------------------- OpenDocument writers ---------------------------

pub(super) fn odf_package(mimetype: &str, content: String) -> Vec<u8> {
    let manifest = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.text\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/></manifest:manifest>";
    zip_store(&[
        ("mimetype".into(), mimetype.as_bytes().to_vec()),
        ("content.xml".into(), content.into_bytes()),
        ("META-INF/manifest.xml".into(), manifest.as_bytes().to_vec()),
    ])
}

/// Write a minimal .odt package.
pub fn write_odt(doc: &TextDoc) -> Vec<u8> {
    let mut body = String::new();
    for b in &doc.blocks {
        match b {
            Block::Heading(l, t) => {
                body.push_str(&format!(
                    "<text:h text:outline-level=\"{}\">{}</text:h>",
                    (*l).clamp(1, 6),
                    xml_escape(t)
                ));
            }
            Block::Paragraph(t) => {
                body.push_str(&format!("<text:p>{}</text:p>", xml_escape(t)));
            }
            Block::Bullet(t) => {
                body.push_str(&format!("<text:p>\u{2022} {}</text:p>", xml_escape(t)));
            }
            Block::Code(t) => {
                body.push_str(&format!("<text:p>{}</text:p>", xml_escape(t)));
            }
        }
    }
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" office:version=\"1.2\"><office:body><office:text>{body}</office:text></office:body></office:document-content>"
    );
    odf_package("application/vnd.oasis.opendocument.text", content)
}

/// Read a .odt package back into a text document.
pub fn read_odt(bytes: &[u8]) -> Option<TextDoc> {
    let entries = zip_read(bytes)?;
    let content = String::from_utf8_lossy(entries.get("content.xml")?).to_string();
    let mut blocks = Vec::new();
    let mut rest = content.as_str();
    while let Some(pos) = rest.find("<text:") {
        let tail = &rest[pos + 6..];
        let tag_end = tail.find('>')?;
        let tag = &tail[..tag_end];
        let after = &tail[tag_end + 1..];
        let close = after.find("</text:")?;
        let text = xml_unescape(&strip_tags(&after[..close]));
        if tag.starts_with('h') {
            let level = tag
                .split("outline-level=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(1);
            blocks.push(Block::Heading(level, text));
        } else if text.starts_with("\u{2022} ") {
            blocks.push(Block::Bullet(
                text.trim_start_matches("\u{2022} ").to_string(),
            ));
        } else {
            blocks.push(Block::Paragraph(text));
        }
        rest = &after[close..];
    }
    let title = blocks
        .iter()
        .find_map(|b| match b {
            Block::Heading(1, t) => Some(t.clone()),
            _ => None,
        })
        .unwrap_or_default();
    Some(TextDoc { title, blocks })
}

/// Write a minimal .ods package.
pub fn write_ods(wb: &Workbook) -> Vec<u8> {
    let mut tables = String::new();
    let sheets = if wb.sheets.is_empty() {
        vec![Sheet {
            name: "Sheet1".into(),
            rows: Vec::new(),
        }]
    } else {
        wb.sheets.clone()
    };
    for sheet in &sheets {
        let name = if sheet.name.trim().is_empty() {
            "Sheet1".to_string()
        } else {
            sheet.name.clone()
        };
        tables.push_str(&format!(
            "<table:table table:name=\"{}\">",
            xml_escape(&name)
        ));
        for row in &sheet.rows {
            tables.push_str("<table:table-row>");
            for cell in row {
                tables.push_str(&format!(
                    "<table:table-cell office:value-type=\"string\"><text:p>{}</text:p></table:table-cell>",
                    xml_escape(cell)
                ));
            }
            tables.push_str("</table:table-row>");
        }
        tables.push_str("</table:table>");
    }
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" office:version=\"1.2\"><office:body><office:spreadsheet>{tables}</office:spreadsheet></office:body></office:document-content>"
    );
    odf_package("application/vnd.oasis.opendocument.spreadsheet", content)
}

/// Read a .ods package back into a workbook.
pub fn read_ods(bytes: &[u8]) -> Option<Workbook> {
    let entries = zip_read(bytes)?;
    let content = String::from_utf8_lossy(entries.get("content.xml")?).to_string();
    let mut sheets = Vec::new();
    let mut rest = content.as_str();
    while let Some(pos) = rest.find("<table:table ") {
        let tail = &rest[pos + 13..];
        let tag_end = tail.find('>')?;
        let tag = &tail[..tag_end];
        let name = attr_value(tag, "table:name").unwrap_or_else(|| "Sheet".into());
        let after = &tail[tag_end + 1..];
        let end = after.find("</table:table>").unwrap_or(after.len());
        let body = &after[..end];
        let mut rows = Vec::new();
        for row_chunk in body.split("<table:table-row") {
            if !row_chunk.contains("</table:table-row>") && !row_chunk.contains("<table:table-cell")
            {
                continue;
            }
            let mut cells = Vec::new();
            let mut r = row_chunk;
            while let Some(cpos) = r.find("<table:table-cell") {
                let ctail = &r[cpos..];
                let cend = ctail.find('>').unwrap_or(ctail.len());
                let cafter = &ctail[cend + 1..];
                let cclose = cafter.find("</table:table-cell>").unwrap_or(cafter.len());
                let inner = &cafter[..cclose];
                cells.push(xml_unescape(&strip_tags(inner)));
                r = &cafter[cclose.min(cafter.len())..];
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
        }
        sheets.push(Sheet { name, rows });
        rest = &after[end..];
    }
    if sheets.is_empty() {
        return None;
    }
    Some(Workbook { sheets })
}

/// Write a minimal .odp package.
pub fn write_odp(deck: &Deck) -> Vec<u8> {
    let mut pages = String::new();
    for (idx, slide) in deck.slides.iter().enumerate() {
        pages.push_str(&format!(
            "<draw:page draw:name=\"page{}\"><draw:frame><draw:text-box><text:p>{}</text:p>",
            idx + 1,
            xml_escape(&slide.title)
        ));
        for b in &slide.bullets {
            pages.push_str(&format!("<text:p>{}</text:p>", xml_escape(b)));
        }
        pages.push_str("</draw:text-box></draw:frame></draw:page>");
    }
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" office:version=\"1.2\"><office:body><office:presentation>{pages}</office:presentation></office:body></office:document-content>"
    );
    odf_package("application/vnd.oasis.opendocument.presentation", content)
}

/// Read a .odp package back into a deck.
pub fn read_odp(bytes: &[u8]) -> Option<Deck> {
    let entries = zip_read(bytes)?;
    let content = String::from_utf8_lossy(entries.get("content.xml")?).to_string();
    let mut slides = Vec::new();
    let mut rest = content.as_str();
    while let Some(pos) = rest.find("<draw:page") {
        let tail = &rest[pos..];
        let tag_end = tail.find('>')?;
        let after = &tail[tag_end + 1..];
        let end = after.find("</draw:page>").unwrap_or(after.len());
        let body = &after[..end];
        let mut texts = Vec::new();
        let mut r = body;
        while let Some(ppos) = r.find("<text:p>") {
            let ptail = &r[ppos + 8..];
            let pend = ptail.find("</text:p>").unwrap_or(ptail.len());
            texts.push(xml_unescape(&ptail[..pend]));
            r = &ptail[pend..];
        }
        slides.push(Slide {
            title: texts.first().cloned().unwrap_or_default(),
            bullets: texts.into_iter().skip(1).collect(),
        });
        rest = &after[end..];
    }
    Some(Deck { slides })
}

// ------------------------------ PDF writer ----------------------------------

pub(super) fn pdf_escape(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            c if (c as u32) < 0x20 => out.push(' '),
            c if (c as u32) > 0x7e => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

/// Write a minimal multi-page PDF 1.4 document from plain text.
pub fn write_pdf(text: &str) -> Vec<u8> {
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.chars().take(100).collect::<String>())
        .collect();
    let lines = if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    };
    let per_page = 55usize;
    let pages: Vec<&[String]> = lines.chunks(per_page).collect();
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: catalog, 2: pages, 3: font, then per page: page object + content stream.
    let page_count = pages.len();
    let mut kids: Vec<String> = Vec::new();
    let first_page_obj = 4usize;
    for i in 0..page_count {
        kids.push(format!("{} 0 R", first_page_obj + i * 2));
    }
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        )
        .into_bytes(),
    );
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    for (idx, page_lines) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            first_page_obj + idx * 2 + 1
        ).into_bytes());
        let mut content = String::from("BT /F1 11 Tf 50 740 Td 14 TL\n");
        for line in page_lines.iter() {
            content.push_str(&format!("({}) Tj T*\n", pdf_escape(line)));
        }
        content.push_str("ET");
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            )
            .into_bytes(),
        );
    }
    let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_pos
        )
        .as_bytes(),
    );
    out
}

// -------------------------- Detection and conversion ------------------------

pub(super) fn csv_escape(cell: &str) -> String {
    if cell.contains(',') || cell.contains('"') || cell.contains('\n') {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_string()
    }
}

/// Parse CSV/TSV text into rows (handles quoted fields and embedded newlines).
pub fn parse_csv(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => in_quotes = true,
                c if c == delimiter => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                c => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Render rows as CSV text.
pub fn to_csv(rows: &[Vec<String>]) -> String {
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|c| csv_escape(c))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render rows as Markdown pipe table.
pub fn to_markdown_table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let mut line = String::from("|");
        for c in 0..cols {
            line.push(' ');
            line.push_str(&row.get(c).cloned().unwrap_or_default().replace('|', "\\|"));
            line.push_str(" |");
        }
        out.push_str(&line);
        out.push('\n');
        if i == 0 {
            let mut sep = String::from("|");
            for _ in 0..cols {
                sep.push_str(" --- |");
            }
            out.push_str(&sep);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub(super) fn text_from_extracted(text: &str) -> String {
    text.trim().to_string()
}

/// Read an input document (any supported family) into a normalized model.
pub fn read_family(ext: &str, bytes: &[u8]) -> Result<ReadDocument, OfficeError> {
    let family = family_of_extension(ext).ok_or_else(|| {
        OfficeError::new(
            "unsupported-format",
            format!("unsupported office extension '.{ext}'"),
        )
    })?;
    match family {
        Family::Text => {
            if ext == "docx" {
                if let Some(doc) = read_docx(bytes) {
                    return Ok(ReadDocument::Text(doc));
                }
            }
            if ext == "odt" {
                if let Some(doc) = read_odt(bytes) {
                    return Ok(ReadDocument::Text(doc));
                }
            }
            if ext == "pdf" {
                let extracted = crate::document::extract_from_bytes("x.pdf", bytes)
                    .map(|e| e.text)
                    .unwrap_or_default();
                return Ok(ReadDocument::Text(TextDoc::from_plain(
                    &text_from_extracted(&extracted),
                )));
            }
            let extracted = crate::document::extract_from_bytes(&format!("x.{ext}"), bytes)
                .map(|e| e.text)
                .unwrap_or_else(|| String::from_utf8_lossy(bytes).to_string());
            Ok(ReadDocument::Text(TextDoc::from_extracted(&extracted)))
        }
        Family::Spreadsheet => {
            if ext == "xlsx" {
                if let Some(wb) = read_xlsx(bytes) {
                    return Ok(ReadDocument::Workbook(wb));
                }
            }
            if ext == "ods" {
                if let Some(wb) = read_ods(bytes) {
                    return Ok(ReadDocument::Workbook(wb));
                }
            }
            let text = String::from_utf8_lossy(bytes).to_string();
            let delimiter = if ext == "tsv" { '\t' } else { ',' };
            let rows = parse_csv(&text, delimiter);
            Ok(ReadDocument::Workbook(Workbook {
                sheets: vec![Sheet {
                    name: "Sheet1".into(),
                    rows,
                }],
            }))
        }
        Family::Presentation => {
            if ext == "pptx" {
                if let Some(deck) = read_pptx(bytes) {
                    return Ok(ReadDocument::Presentation(deck));
                }
            }
            if ext == "odp" {
                if let Some(deck) = read_odp(bytes) {
                    return Ok(ReadDocument::Presentation(deck));
                }
            }
            let text = String::from_utf8_lossy(bytes).to_string();
            let deck = Deck {
                slides: text
                    .split("\n\n")
                    .filter(|s| !s.trim().is_empty())
                    .map(|chunk| {
                        let mut lines = chunk.lines();
                        Slide {
                            title: lines.next().unwrap_or("").to_string(),
                            bullets: lines.map(str::to_string).collect(),
                        }
                    })
                    .collect(),
            };
            Ok(ReadDocument::Presentation(deck))
        }
        Family::Pdf => {
            let extracted = crate::document::extract_from_bytes("x.pdf", bytes)
                .map(|e| e.text)
                .unwrap_or_default();
            Ok(ReadDocument::Text(TextDoc::from_plain(
                &text_from_extracted(&extracted),
            )))
        }
    }
}

impl ReadDocument {
    pub fn family(&self) -> Family {
        match self {
            Self::Text(_) => Family::Text,
            Self::Workbook(_) => Family::Spreadsheet,
            Self::Presentation(_) => Family::Presentation,
        }
    }

    pub fn plain_text(&self) -> String {
        match self {
            Self::Text(d) => d.plain_text(),
            Self::Workbook(wb) => wb
                .sheets
                .iter()
                .map(|s| format!("[{}]\n{}", s.name, to_markdown_table(&s.rows)))
                .collect::<Vec<_>>()
                .join("\n\n"),
            Self::Presentation(deck) => deck
                .slides
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let mut out = format!("Slide {}\n{}", i + 1, s.title);
                    for b in &s.bullets {
                        out.push_str(&format!("\n- {b}"));
                    }
                    out
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        }
    }
}
