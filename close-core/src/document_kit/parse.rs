use super::*;

pub(super) fn collect_wt_text(fragment: &str) -> String {
    let mut out = String::new();
    let mut rest = fragment;
    while let Some(a) = rest.find("<w:t") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        if gt > 0 && after.as_bytes()[gt - 1] == b'/' {
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(end) = content.find("</w:t>") else {
            break;
        };
        out.push_str(&xml_unescape(&content[..end]));
        rest = &content[end + 6..];
    }
    out
}

/// Parse a DOCX byte payload into styled blocks.
pub fn parse_docx_bytes(bytes: &[u8]) -> Result<ParsedDoc, KitError> {
    let entries = zip_read_all(bytes)
        .ok_or_else(|| KitError::new(ERR_INVALID_DOCUMENT, "not a valid DOCX (ZIP) package"))?;
    let doc_xml = zip_entry(&entries, "word/document.xml")
        .ok_or_else(|| KitError::new(ERR_INVALID_DOCUMENT, "DOCX has no word/document.xml"))?;
    let xml = String::from_utf8_lossy(doc_xml).to_string();
    let mut doc = ParsedDoc::default();
    let mut pos = 0usize;
    while pos < xml.len() {
        let next_p = find_tag_boundary(&xml, pos, "<w:p");
        let next_tbl = xml[pos..].find("<w:tbl").map(|r| pos + r);
        let (kind, at) = match (next_p, next_tbl) {
            (None, None) => break,
            (Some(p), Some(t)) => {
                if p <= t {
                    ("p", p)
                } else {
                    ("tbl", t)
                }
            }
            (Some(p), None) => ("p", p),
            (None, Some(t)) => ("tbl", t),
        };
        if kind == "tbl" {
            let Some(end_rel) = xml[at..].find("</w:tbl>") else {
                break;
            };
            let end = at + end_rel + "</w:tbl>".len();
            let tbl = &xml[at..end];
            let rows = parse_doc_table(tbl);
            if !rows.is_empty() {
                doc.blocks.push(DocBlock::Table { rows });
            }
            pos = end;
            continue;
        }
        let Some(gt_rel) = xml[at..].find('>') else {
            break;
        };
        let gt = at + gt_rel;
        if xml.as_bytes().get(gt.wrapping_sub(1)) == Some(&b'/') {
            pos = gt + 1;
            continue;
        }
        let Some(end_rel) = xml[gt..].find("</w:p>") else {
            break;
        };
        let end = gt + end_rel + "</w:p>".len();
        let frag = &xml[at..end];
        let text = collect_wt_text(frag);
        if !text.trim().is_empty() {
            let style = frag.find("<w:pStyle").and_then(|i| {
                let sub = &frag[i..];
                let head_end = sub.find('>')?;
                attr(&sub[..head_end], "w:val")
            });
            let is_bullet = frag.contains("<w:numPr")
                || style
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains("list"));
            let heading_level = style.as_deref().and_then(|s| {
                let lower = s.to_lowercase();
                if lower == "title" {
                    Some(1u8)
                } else if let Some(rest) = lower.strip_prefix("heading") {
                    rest.trim().parse::<u8>().ok().map(|n| n.clamp(1, 6))
                } else {
                    None
                }
            });
            if let Some(level) = heading_level {
                doc.blocks.push(DocBlock::Heading {
                    level,
                    text: text.trim().to_string(),
                });
            } else if is_bullet {
                doc.blocks.push(DocBlock::Bullet {
                    text: text.trim().to_string(),
                });
            } else {
                doc.blocks.push(DocBlock::Paragraph {
                    text: text.trim().to_string(),
                });
            }
        }
        pos = end;
    }
    for b in &doc.blocks {
        if let DocBlock::Heading { level, text } = b {
            if *level == 1 {
                doc.title = Some(text.clone());
                break;
            }
        }
    }
    Ok(doc)
}

pub(super) fn parse_doc_table(tbl: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut rest = tbl;
    while let Some(a) = find_tag_boundary(rest, 0, "<w:tr") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        let content = &after[gt + 1..];
        let Some(end) = content.find("</w:tr>") else {
            break;
        };
        let row_xml = &content[..end];
        let mut cells = Vec::new();
        let mut cell_rest = row_xml;
        while let Some(ca) = find_tag_boundary(cell_rest, 0, "<w:tc") {
            let c_after = &cell_rest[ca..];
            let Some(c_gt) = c_after.find('>') else { break };
            let c_content = &c_after[c_gt + 1..];
            let Some(c_end) = c_content.find("</w:tc>") else {
                break;
            };
            let cell_xml = &c_content[..c_end];
            let text = collect_wt_text(cell_xml);
            cells.push(text.trim().to_string());
            cell_rest = &c_content[c_end + "</w:tc>".len()..];
        }
        rows.push(cells);
        rest = &content[end + "</w:tr>".len()..];
    }
    rows
}

pub(super) fn shared_strings(entries: &[(String, Vec<u8>)]) -> Vec<String> {
    let Some(data) = zip_entry(entries, "xl/sharedStrings.xml") else {
        return Vec::new();
    };
    let xml = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    let mut rest = xml.as_ref();
    while let Some(a) = rest.find("<si") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        let self_closing = after.as_bytes().get(gt.wrapping_sub(1)) == Some(&b'/');
        if self_closing {
            out.push(String::new());
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(end) = content.find("</si>") else {
            break;
        };
        let item = &content[..end];
        let mut text = String::new();
        let mut r = item;
        while let Some(t) = r.find("<t") {
            let ta = &r[t..];
            let Some(tgt) = ta.find('>') else { break };
            if ta.as_bytes().get(tgt.wrapping_sub(1)) == Some(&b'/') {
                r = &ta[tgt + 1..];
                continue;
            }
            let c = &ta[tgt + 1..];
            let Some(te) = c.find("</t>") else { break };
            text.push_str(&xml_unescape(&c[..te]));
            r = &c[te + 4..];
        }
        out.push(text);
        rest = &content[end + 5..];
    }
    out
}

/// Column letters (A, B, ..., AA) to 0-based index.
pub fn col_from_ref(cell_ref: &str) -> Option<usize> {
    let mut col = 0usize;
    let mut any = false;
    for c in cell_ref.chars() {
        if c.is_ascii_alphabetic() {
            any = true;
            col = col * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
        } else {
            break;
        }
    }
    if any {
        Some(col - 1)
    } else {
        None
    }
}

/// 0-based index to column letters.
pub fn col_letters(mut col: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    out.iter().rev().collect()
}

pub(super) fn parse_sheet_xml(xml: &str, shared: &[String]) -> ParsedSheetXml {
    let mut cells = BTreeMap::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut rest = xml;
    let mut current_row = 0usize;
    loop {
        let next_cell = find_tag_boundary(rest, 0, "<c");
        let next_row = find_tag_boundary(rest, 0, "<row");
        let (at, is_row) = match (next_cell, next_row) {
            (None, None) => break,
            (Some(c), Some(r)) => {
                if r < c {
                    (r, true)
                } else {
                    (c, false)
                }
            }
            (Some(c), None) => (c, false),
            (None, Some(r)) => (r, true),
        };
        if is_row {
            let head = &rest[at..];
            let Some(gt) = head.find('>') else { break };
            let tag = &head[..gt];
            if let Some(r) = attr(tag, "r").and_then(|v| v.parse::<usize>().ok()) {
                current_row = r.saturating_sub(1);
            } else {
                current_row += 1;
            }
            rest = &head[gt + 1..];
            continue;
        }
        let head = &rest[at..];
        let Some(gt) = head.find('>') else { break };
        let tag = &head[..gt];
        let self_closing = tag.ends_with('/');
        let ref_attr = attr(tag, "r").unwrap_or_default();
        let row = ref_attr
            .chars()
            .skip_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .parse::<usize>()
            .map(|n| n.saturating_sub(1))
            .unwrap_or(current_row);
        let col = col_from_ref(&ref_attr).unwrap_or(0);
        if self_closing {
            rest = &head[gt + 1..];
            max_row = max_row.max(row + 1);
            max_col = max_col.max(col + 1);
            continue;
        }
        let content = &head[gt + 1..];
        let Some(end_rel) = content.find("</c>") else {
            break;
        };
        let inner = &content[..end_rel];
        let type_attr = attr(tag, "t").unwrap_or_default();
        let formula = inner
            .find("<f")
            .and_then(|i| {
                let sub = &inner[i..];
                let fgt = sub.find('>')?;
                if sub.as_bytes().get(fgt.wrapping_sub(1)) == Some(&b'/') {
                    return None;
                }
                let after = &sub[fgt + 1..];
                let fe = after.find("</f>")?;
                Some(xml_unescape(&after[..fe]))
            })
            .filter(|s| !s.trim().is_empty());
        let v_text = inner.find("<v>").and_then(|i| {
            let after = &inner[i + 3..];
            let end = after.find("</v>")?;
            Some(after[..end].to_string())
        });
        let value = match type_attr.as_str() {
            "s" => {
                let idx = v_text
                    .as_deref()
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(usize::MAX);
                CellValue::Str(shared.get(idx).cloned().unwrap_or_default())
            }
            "inlineStr" => {
                let text = inner
                    .find("<is>")
                    .and_then(|i| {
                        let sub = &inner[i + 4..];
                        let end = sub.find("</is>")?;
                        Some(xml_text_of(&sub[..end]))
                    })
                    .or_else(|| v_text.clone().map(|v| xml_unescape(&v)))
                    .unwrap_or_default();
                CellValue::Str(text)
            }
            "str" => CellValue::Str(v_text.map(|v| xml_unescape(&v)).unwrap_or_default()),
            "b" => CellValue::Bool(v_text.as_deref().map(|v| v.trim() == "1").unwrap_or(false)),
            _ => match v_text {
                Some(v) if !v.trim().is_empty() => match v.trim().parse::<f64>() {
                    Ok(n) => CellValue::Num(n),
                    Err(_) => CellValue::Str(xml_unescape(&v)),
                },
                _ => CellValue::Empty,
            },
        };
        max_row = max_row.max(row + 1);
        max_col = max_col.max(col + 1);
        cells.insert(
            (row, col),
            Cell {
                row,
                col,
                formula,
                value,
            },
        );
        rest = &content[end_rel + 4..];
    }
    ParsedSheetXml {
        cells,
        max_row,
        max_col,
    }
}

pub(super) fn sheet_file_from_rels(entries: &[(String, Vec<u8>)], rid: &str) -> Option<String> {
    let rels = zip_entry(entries, "xl/_rels/workbook.xml.rels")?;
    let xml = String::from_utf8_lossy(rels);
    let mut rest = xml.as_ref();
    while let Some(a) = rest.find("<Relationship") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[..gt];
        if attr(tag, "Id").as_deref() == Some(rid) {
            let target = attr(tag, "Target")?;
            let cleaned = target.trim_start_matches('/');
            if cleaned.starts_with("xl/") {
                return Some(cleaned.to_string());
            }
            return Some(format!("xl/{cleaned}"));
        }
        rest = &after[gt + 1..];
    }
    None
}

/// Parse an XLSX workbook (sheet names, cells, formulas, cached values).
pub fn parse_xlsx_bytes(bytes: &[u8]) -> Result<Workbook, KitError> {
    let entries = zip_read_all(bytes)
        .ok_or_else(|| KitError::new(ERR_INVALID_DOCUMENT, "not a valid XLSX (ZIP) package"))?;
    let shared = shared_strings(&entries);
    let mut sheet_meta: Vec<(String, Option<String>)> = Vec::new();
    if let Some(wb) = zip_entry(&entries, "xl/workbook.xml") {
        let xml = String::from_utf8_lossy(wb).to_string();
        let mut rest = xml.as_str();
        while let Some(a) = find_tag_boundary(rest, 0, "<sheet") {
            let after = &rest[a..];
            let Some(gt) = after.find('>') else { break };
            let tag = &after[..gt];
            let name =
                attr(tag, "name").unwrap_or_else(|| format!("Sheet{}", sheet_meta.len() + 1));
            let rid = attr(tag, "r:id").or_else(|| attr(tag, "id"));
            sheet_meta.push((name, rid));
            rest = &after[gt + 1..];
        }
    }
    let mut sheet_files: Vec<(String, String)> = Vec::new();
    for (idx, (name, rid)) in sheet_meta.iter().enumerate() {
        if let Some(rid) = rid {
            if let Some(file) = sheet_file_from_rels(&entries, rid) {
                if zip_entry(&entries, &file).is_some() {
                    sheet_files.push((name.clone(), file));
                    continue;
                }
            }
        }
        let fallback = format!("xl/worksheets/sheet{}.xml", idx + 1);
        sheet_files.push((name.clone(), fallback));
    }
    if sheet_files.is_empty() {
        let mut names: Vec<String> = entries
            .iter()
            .filter(|(n, _)| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
            .map(|(n, _)| n.clone())
            .collect();
        names.sort();
        for (idx, n) in names.into_iter().enumerate() {
            sheet_files.push((format!("Sheet{}", idx + 1), n));
        }
    }
    if sheet_files.is_empty() {
        return Err(KitError::new(
            ERR_INVALID_DOCUMENT,
            "XLSX has no worksheets",
        ));
    }
    let mut sheets = Vec::new();
    for (name, file) in sheet_files {
        let xml = zip_entry(&entries, &file)
            .map(|d| String::from_utf8_lossy(d).to_string())
            .unwrap_or_default();
        let parsed = parse_sheet_xml(&xml, &shared);
        sheets.push(Sheet {
            name,
            cells: parsed.cells,
            max_row: parsed.max_row,
            max_col: parsed.max_col,
        });
    }
    Ok(Workbook { sheets })
}

pub(super) fn collect_at_text(fragment: &str) -> String {
    let mut out = String::new();
    let mut rest = fragment;
    while let Some(a) = rest.find("<a:t") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        if after.as_bytes().get(gt.wrapping_sub(1)) == Some(&b'/') {
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(end) = content.find("</a:t>") else {
            break;
        };
        out.push_str(&xml_unescape(&content[..end]));
        rest = &content[end + 6..];
    }
    out
}

/// Parse a PPTX deck (slides in numeric order, text paragraphs).
pub fn parse_pptx_bytes(bytes: &[u8]) -> Result<Deck, KitError> {
    let entries = zip_read_all(bytes)
        .ok_or_else(|| KitError::new(ERR_INVALID_DOCUMENT, "not a valid PPTX (ZIP) package"))?;
    let mut slide_files: Vec<(u64, String)> = entries
        .iter()
        .filter(|(n, _)| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
        .map(|(n, _)| {
            let num = n
                .trim_start_matches("ppt/slides/slide")
                .trim_end_matches(".xml")
                .parse::<u64>()
                .unwrap_or(u64::MAX);
            (num, n.clone())
        })
        .collect();
    if slide_files.is_empty() {
        return Err(KitError::new(ERR_INVALID_DOCUMENT, "PPTX has no slides"));
    }
    slide_files.sort();
    let mut slides = Vec::new();
    for (_, file) in slide_files {
        let xml = zip_entry(&entries, &file)
            .map(|d| String::from_utf8_lossy(d).to_string())
            .unwrap_or_default();
        let mut paras: Vec<String> = Vec::new();
        let mut rest = xml.as_str();
        while let Some(a) = rest.find("<a:p") {
            let after = &rest[a..];
            let next = after.as_bytes().get(4).copied();
            if !matches!(next, Some(b'>') | Some(b' ') | Some(b'/')) {
                rest = &after[4..];
                continue;
            }
            let Some(gt) = after.find('>') else { break };
            if after.as_bytes().get(gt.wrapping_sub(1)) == Some(&b'/') {
                rest = &after[gt + 1..];
                continue;
            }
            let content = &after[gt + 1..];
            let Some(end) = content.find("</a:p>") else {
                break;
            };
            let frag = &content[..end];
            let raw_text = collect_at_text(frag);
            let trimmed = raw_text.trim();
            let text = trimmed
                .strip_prefix("• ")
                .or_else(|| trimmed.strip_prefix("- "))
                .unwrap_or(trimmed)
                .trim()
                .to_string();
            if !text.is_empty() {
                paras.push(text);
            }
            rest = &content[end + 6..];
        }
        let mut slide = Slide::default();
        if !paras.is_empty() {
            slide.title = Some(paras.remove(0));
        }
        slide.lines = paras;
        slides.push(slide);
    }
    Ok(Deck { slides })
}

/// Parse a simple Markdown string into blocks.
pub fn parse_markdown(text: &str) -> ParsedDoc {
    let mut doc = ParsedDoc::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    let mut para: Vec<String> = Vec::new();
    let flush = |doc: &mut ParsedDoc, para: &mut Vec<String>| {
        if !para.is_empty() {
            doc.blocks.push(DocBlock::Paragraph {
                text: para.join(" "),
            });
            para.clear();
        }
    };
    let fence = "\u{60}\u{60}\u{60}";
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(&mut doc, &mut para);
            i += 1;
            continue;
        }
        if trimmed.starts_with(fence) {
            flush(&mut doc, &mut para);
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with(fence) {
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            doc.blocks.push(DocBlock::Paragraph {
                text: code.join("\n"),
            });
            continue;
        }
        if trimmed.starts_with('#') {
            flush(&mut doc, &mut para);
            let level = trimmed
                .chars()
                .take_while(|c| *c == '#')
                .count()
                .clamp(1, 6) as u8;
            let rest = trimmed[level as usize..].trim().to_string();
            doc.blocks.push(DocBlock::Heading { level, text: rest });
            i += 1;
            continue;
        }
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            flush(&mut doc, &mut para);
            doc.blocks.push(DocBlock::Bullet {
                text: trimmed[2..].trim().to_string(),
            });
            i += 1;
            continue;
        }
        if trimmed.starts_with('|') {
            flush(&mut doc, &mut para);
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('|') {
                let row_line = lines[i].trim();
                let cells: Vec<String> = row_line
                    .trim_matches('|')
                    .split('|')
                    .map(|c| c.trim().to_string())
                    .collect();
                let is_sep = cells.iter().all(|c| {
                    !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
                });
                if !is_sep {
                    rows.push(cells);
                }
                i += 1;
            }
            if !rows.is_empty() {
                doc.blocks.push(DocBlock::Table { rows });
            }
            continue;
        }
        para.push(trimmed.to_string());
        i += 1;
    }
    flush(&mut doc, &mut para);
    for b in &doc.blocks {
        if let DocBlock::Heading { level: 1, text } = b {
            doc.title = Some(text.clone());
            break;
        }
    }
    doc
}

/// Parse CSV text into a one-sheet workbook.
pub fn parse_csv(text: &str, delimiter: char) -> Workbook {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if matches!(chars.peek(), Some('"')) {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            in_quotes = true;
        } else if c == delimiter {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' {
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else if c == '\r' {
            // skip
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    let mut sheet = Sheet {
        name: "Sheet1".into(),
        ..Default::default()
    };
    for (r, row) in rows.iter().enumerate() {
        for (c, val) in row.iter().enumerate() {
            let trimmed = val.trim();
            if let Some(formula) = trimmed.strip_prefix('=') {
                sheet.set(
                    r,
                    c,
                    Cell {
                        row: r,
                        col: c,
                        formula: Some(formula.to_string()),
                        value: CellValue::Empty,
                    },
                );
            } else if let Ok(n) = trimmed.parse::<f64>() {
                if trimmed.is_empty() {
                    sheet.set(
                        r,
                        c,
                        Cell {
                            row: r,
                            col: c,
                            formula: None,
                            value: CellValue::Str(String::new()),
                        },
                    );
                } else {
                    sheet.set(
                        r,
                        c,
                        Cell {
                            row: r,
                            col: c,
                            formula: None,
                            value: CellValue::Num(n),
                        },
                    );
                }
            } else {
                sheet.set(
                    r,
                    c,
                    Cell {
                        row: r,
                        col: c,
                        formula: None,
                        value: CellValue::Str(val.clone()),
                    },
                );
            }
        }
    }
    Workbook {
        sheets: vec![sheet],
    }
}

/// Parse an input file into the common document model.
pub fn parse_model(filename: &str, bytes: &[u8]) -> Result<Model, KitError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(KitError::new(
            ERR_INPUT_TOO_LARGE,
            format!(
                "input is {} bytes, over the {MAX_INPUT_BYTES}-byte limit",
                bytes.len()
            ),
        ));
    }
    let ext = ext_of(filename);
    match ext.as_str() {
        "docx" | "docm" => Ok(Model::Doc(parse_docx_bytes(bytes)?)),
        "xlsx" | "xlsm" => Ok(Model::Workbook(parse_xlsx_bytes(bytes)?)),
        "pptx" | "pptm" => Ok(Model::Deck(parse_pptx_bytes(bytes)?)),
        "md" | "markdown" => {
            let text = document::decode_text(bytes);
            Ok(Model::Doc(parse_markdown(&text)))
        }
        "csv" | "tsv" => {
            let text = document::decode_text(bytes);
            Ok(Model::Workbook(parse_csv(
                &text,
                if ext == "tsv" { '\t' } else { ',' },
            )))
        }
        "html" | "htm" => {
            let text = document::decode_text(bytes);
            let stripped = html_to_text(&text);
            Ok(Model::Doc(parse_markdown(&stripped)))
        }
        "txt" | "log" | "rst" => Ok(Model::Doc(parse_markdown(&document::decode_text(bytes)))),
        "json" => Ok(Model::Text(document::decode_text(bytes))),
        "pdf" => {
            let extracted = document::extract_from_bytes(filename, bytes).ok_or_else(|| {
                KitError::new(ERR_INVALID_DOCUMENT, "cannot extract text from PDF")
            })?;
            Ok(Model::Text(extracted.text))
        }
        "odt" | "ods" | "odp" => {
            if let Some(entries) = zip_read_all(bytes) {
                if let Some(content) = zip_entry(&entries, "content.xml") {
                    let xml = String::from_utf8_lossy(content).to_string();
                    let marked = xml
                        .replace("</text:p>", "</text:p>\n")
                        .replace("</text:h>", "</text:h>\n")
                        .replace("</table:table-cell>", "</table:table-cell>\t")
                        .replace("</table:table-row>", "</table:table-row>\n");
                    let body = xml_text_of(&marked);
                    return Ok(Model::Doc(parse_markdown(&body)));
                }
            }
            Err(KitError::new(
                ERR_INVALID_DOCUMENT,
                format!("{filename}: invalid ODF package"),
            ))
        }
        "doc" | "xls" | "ppt" => {
            let target = legacy_target_ext(&ext);
            let converted = soffice_convert_bytes(filename, bytes, &target)?;
            let target_name = format!("converted.{target}");
            parse_model(&target_name, &converted)
        }
        _ => Ok(Model::Text(document::decode_text(bytes))),
    }
}

pub(super) fn legacy_target_ext(ext: &str) -> String {
    match ext {
        "doc" => "docx".into(),
        "xls" => "xlsx".into(),
        "ppt" => "pptx".into(),
        other => other.to_string(),
    }
}

/// Convert simple HTML to text with block newlines.
pub fn html_to_text(html: &str) -> String {
    let lower = html
        .replace("</p>", "</p>\n")
        .replace("</P>", "</p>\n")
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</h1>", "</h1>\n")
        .replace("</h2>", "</h2>\n")
        .replace("</h3>", "</h3>\n")
        .replace("</li>", "</li>\n")
        .replace("</tr>", "</tr>\n")
        .replace("</td>", "</td>\t")
        .replace("</th>", "</th>\t")
        .replace("&nbsp;", " ");
    let mut out = String::with_capacity(lower.len());
    let mut in_tag = false;
    let mut skip_depth = 0usize;
    let mut rest = lower.as_str();
    while !rest.is_empty() {
        if rest.starts_with("<script") || rest.starts_with("<style") {
            skip_depth += 1;
            if let Some(gt) = rest.find('>') {
                rest = &rest[gt + 1..];
                continue;
            }
        }
        if skip_depth > 0 {
            if rest.starts_with("</script>") || rest.starts_with("</style>") {
                skip_depth -= 1;
                rest = &rest[11.min(rest.len())..];
                continue;
            }
            if let Some(gt) = rest.find('>') {
                rest = &rest[gt + 1..];
                continue;
            }
            break;
        }
        let ch = rest.chars().next().unwrap();
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    xml_unescape(&out)
}

/// Local LibreOffice conversion for legacy/explicit-request paths.
pub fn soffice_convert_bytes(
    filename: &str,
    bytes: &[u8],
    target_ext: &str,
) -> Result<Vec<u8>, KitError> {
    let bin = find_soffice().ok_or_else(|| {
        KitError::new(
            ERR_UNAVAILABLE,
            "LibreOffice (soffice) is not installed; tell the user this conversion is unavailable, or retry later if the cause may be temporary",
        )
    })?;
    let dir = output_dir().join(format!("conv-{}-{}", std::process::id(), unique_counter()));
    std::fs::create_dir_all(&dir).map_err(|e| {
        KitError::new(
            ERR_CONVERSION_FAILED,
            format!("cannot create temp dir: {e}"),
        )
    })?;
    let input_path = dir.join(filename.replace(['/', '\\'], "_"));
    std::fs::write(&input_path, bytes).map_err(|e| {
        KitError::new(
            ERR_CONVERSION_FAILED,
            format!("cannot write temp input: {e}"),
        )
    })?;
    let status = std::process::Command::new(bin)
        .arg("--headless")
        .arg("--convert-to")
        .arg(target_ext)
        .arg("--outdir")
        .arg(&dir)
        .arg(&input_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            return Err(KitError::new(
                ERR_CONVERSION_FAILED,
                format!("LibreOffice conversion failed with status {s}"),
            ))
        }
        Err(e) => {
            return Err(KitError::new(
                ERR_UNAVAILABLE,
                format!("LibreOffice could not be started: {e}"),
            ))
        }
    }
    let stem = input_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let out_path = dir.join(format!("{stem}.{target_ext}"));
    let data = std::fs::read(&out_path).map_err(|e| {
        KitError::new(
            ERR_CONVERSION_FAILED,
            format!("converted output missing: {e}"),
        )
    })?;
    // Keep the temp dir; the caller copies/reads the returned bytes/path.
    Ok(data)
}

pub fn find_soffice() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CLOSE_SOFFICE") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    for name in ["soffice", "libreoffice"] {
        if let Some(p) = which(name) {
            return Some(p);
        }
    }
    None
}

pub fn find_pdftoppm() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CLOSE_PDFTOPPM") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    which("pdftoppm")
}

pub(super) fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in [
            dir.join(name),
            dir.join(format!("{name}.exe")),
            dir.join(format!("{name}.cmd")),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
