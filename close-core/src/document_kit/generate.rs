use super::*;

pub(super) fn docx_paragraph_xml(text: &str, style: Option<&str>, bullet: bool) -> String {
    let mut ppr = String::from("<w:pPr>");
    if let Some(style) = style {
        ppr.push_str(&format!("<w:pStyle w:val=\"{}\" />", xml_escape(style)));
    }
    if bullet {
        ppr.push_str("<w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"1\"/></w:numPr>");
    }
    ppr.push_str("</w:pPr>");
    let mut runs = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            runs.push_str("<w:r><w:br/></w:r>");
        }
        runs.push_str(&format!(
            "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>",
            xml_escape(line)
        ));
    }
    format!("<w:p>{ppr}{runs}</w:p>")
}

/// Build a valid DOCX package for the parsed blocks.
pub fn docx_bytes(doc: &ParsedDoc) -> Vec<u8> {
    let mut body = String::new();
    let mut blocks: Vec<DocBlock> = doc.blocks.clone();
    if let Some(title) = &doc.title {
        if !blocks
            .iter()
            .any(|b| matches!(b, DocBlock::Heading { level: 1, text } if text == title))
        {
            blocks.insert(
                0,
                DocBlock::Heading {
                    level: 1,
                    text: title.clone(),
                },
            );
        }
    }
    for block in &blocks {
        match block {
            DocBlock::Heading { level, text } => {
                let style = format!("Heading{}", (*level).clamp(1, 6));
                body.push_str(&docx_paragraph_xml(text, Some(&style), false));
            }
            DocBlock::Paragraph { text } => body.push_str(&docx_paragraph_xml(text, None, false)),
            DocBlock::Bullet { text } => body.push_str(&docx_paragraph_xml(text, None, true)),
            DocBlock::Table { rows } => {
                body.push_str("<w:tbl><w:tblPr><w:tblBorders><w:top w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/><w:bottom w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/><w:left w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/><w:right w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/><w:insideH w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/><w:insideV w:val=\"single\" w:sz=\"4\" w:color=\"auto\"/></w:tblBorders></w:tblPr>");
                for row in rows {
                    body.push_str("<w:tr>");
                    for cell in row {
                        body.push_str("<w:tc>");
                        body.push_str(&docx_paragraph_xml(cell, None, false));
                        body.push_str("</w:tc>");
                    }
                    body.push_str("</w:tr>");
                }
                body.push_str("</w:tbl>");
            }
        }
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>",
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:outlineLvl w:val=\"0\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"32\"/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Heading2\"><w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:outlineLvl w:val=\"1\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"28\"/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Heading3\"><w:name w:val=\"heading 3\"/><w:basedOn w:val=\"Normal\"/><w:rPr><w:b/><w:sz w:val=\"24\"/></w:rPr></w:style></w:styles>";
    let entries = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types(&[
                ("word/document.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"),
                ("word/styles.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"),
            ])
            .into_bytes(),
        ),
        (
            "_rels/.rels".to_string(),
            rels_xml(&[("rId1", "officeDocument", "word/document.xml")]).into_bytes(),
        ),
        ("word/document.xml".to_string(), document.into_bytes()),
        ("word/styles.xml".to_string(), styles.as_bytes().to_vec()),
        (
            "word/_rels/document.xml.rels".to_string(),
            rels_xml(&[("rId1", "styles", "styles.xml")]).into_bytes(),
        ),
    ];
    zip_write_store(&entries)
}

/// Build a valid XLSX package (shared strings, numbers, booleans, formulas).
pub fn xlsx_bytes(workbook: &Workbook) -> Vec<u8> {
    // Shared string table in first-seen order.
    let mut shared_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut shared_list: Vec<String> = Vec::new();
    let mut sheet_string_indices: Vec<BTreeMap<(usize, usize), usize>> = Vec::new();
    for sheet in &workbook.sheets {
        let mut map = BTreeMap::new();
        for (pos, cell) in &sheet.cells {
            if cell.formula.is_none() {
                if let CellValue::Str(s) = &cell.value {
                    let idx = *shared_index.entry(s.clone()).or_insert_with(|| {
                        shared_list.push(s.clone());
                        shared_list.len() - 1
                    });
                    map.insert(*pos, idx);
                }
            } else if let Some(CellValue::Str(s)) = Some(&cell.value) {
                let idx = *shared_index.entry(s.clone()).or_insert_with(|| {
                    shared_list.push(s.clone());
                    shared_list.len() - 1
                });
                map.insert(*pos, idx);
            }
        }
        sheet_string_indices.push(map);
    }
    let mut shared_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"{}\" uniqueCount=\"{}\">",
        shared_list.len(),
        shared_list.len()
    );
    for s in &shared_list {
        shared_xml.push_str(&format!(
            "<si><t xml:space=\"preserve\">{}</t></si>",
            xml_escape(s)
        ));
    }
    shared_xml.push_str("</sst>");

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut overrides: Vec<(&str, &str)> = Vec::new();
    let mut sheet_names: Vec<String> = Vec::new();
    let mut rels: Vec<(String, String, String)> = Vec::new();
    for (si, sheet) in workbook.sheets.iter().enumerate() {
        let name = if sheet.name.trim().is_empty() {
            format!("Sheet{}", si + 1)
        } else {
            sheet.name.clone()
        };
        sheet_names.push(name.clone());
        let mut rows_xml = String::new();
        let rows: Vec<usize> = sheet
            .cells
            .keys()
            .map(|(r, _)| *r)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for row in rows {
            rows_xml.push_str(&format!("<row r=\"{}\">", row + 1));
            for col in 0..=sheet.max_col {
                let Some(cell) = sheet.get(row, col) else {
                    continue;
                };
                let r = format!("{}{}", col_letters(col), row + 1);
                match &cell.formula {
                    Some(formula) => {
                        let (type_attr, v_xml) = match &cell.value {
                            CellValue::Str(s) => (
                                " t=\"str\"".to_string(),
                                format!("<v>{}</v>", xml_escape(s)),
                            ),
                            CellValue::Num(n) => {
                                ("".to_string(), format!("<v>{}</v>", format_number(*n)))
                            }
                            CellValue::Bool(b) => (
                                " t=\"b\"".to_string(),
                                format!("<v>{}</v>", if *b { 1 } else { 0 }),
                            ),
                            CellValue::Empty => ("".to_string(), "<v></v>".to_string()),
                        };
                        rows_xml.push_str(&format!(
                            "<c r=\"{r}\"{type_attr}><f>{}</f>{v_xml}</c>",
                            xml_escape(formula)
                        ));
                    }
                    None => match &cell.value {
                        CellValue::Empty => {}
                        CellValue::Str(s) => {
                            let idx = shared_index.get(s).copied().unwrap_or(0);
                            rows_xml.push_str(&format!("<c r=\"{r}\" t=\"s\"><v>{idx}</v></c>"));
                        }
                        CellValue::Num(n) => {
                            rows_xml.push_str(&format!(
                                "<c r=\"{r}\"><v>{}</v></c>",
                                format_number(*n)
                            ));
                        }
                        CellValue::Bool(b) => {
                            rows_xml.push_str(&format!(
                                "<c r=\"{r}\" t=\"b\"><v>{}</v></c>",
                                if *b { 1 } else { 0 }
                            ));
                        }
                    },
                }
            }
            rows_xml.push_str("</row>");
        }
        let dimension = if sheet.max_row == 0 || sheet.max_col == 0 {
            "A1".to_string()
        } else {
            format!(
                "A1:{}{}",
                col_letters(sheet.max_col.saturating_sub(1)),
                sheet.max_row
            )
        };
        let sheet_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><dimension ref=\"{dimension}\"/><sheetData>{rows_xml}</sheetData></worksheet>"
        );
        let path = format!("xl/worksheets/sheet{}.xml", si + 1);
        entries.push((path.clone(), sheet_xml.into_bytes()));
        let ct = "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
        overrides.push((Box::leak(path.into_boxed_str()) as &str, ct));
        rels.push((
            format!("rId{}", si + 1),
            "worksheet".to_string(),
            format!("worksheets/sheet{}.xml", si + 1),
        ));
    }
    let shared_rid = rels.len() + 1;
    rels.push((
        format!("rId{shared_rid}"),
        "sharedStrings".to_string(),
        "sharedStrings.xml".to_string(),
    ));
    let mut workbook_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>",
    );
    for (i, name) in sheet_names.iter().enumerate() {
        workbook_xml.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            xml_escape(name),
            i + 1,
            i + 1
        ));
    }
    workbook_xml.push_str("</sheets></workbook>");
    let rel_kinds: Vec<(&str, &str, &str)> = rels
        .iter()
        .map(|(id, kind, target)| (id.as_str(), kind.as_str(), target.as_str()))
        .collect();
    let workbook_rels = rels_xml(&rel_kinds);
    let mut all_overrides = overrides;
    all_overrides.push((
        "xl/workbook.xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    ));
    all_overrides.push((
        "xl/sharedStrings.xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml",
    ));
    let mut all_entries: Vec<(String, Vec<u8>)> = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types(&all_overrides).into_bytes(),
        ),
        (
            "_rels/.rels".to_string(),
            rels_xml(&[("rId1", "officeDocument", "xl/workbook.xml")]).into_bytes(),
        ),
        ("xl/workbook.xml".to_string(), workbook_xml.into_bytes()),
        (
            "xl/_rels/workbook.xml.rels".to_string(),
            workbook_rels.into_bytes(),
        ),
        ("xl/sharedStrings.xml".to_string(), shared_xml.into_bytes()),
    ];
    all_entries.extend(entries);
    zip_write_store(&all_entries)
}

pub(super) fn pptx_text_shape(
    id: u32,
    name: &str,
    x: i64,
    y: i64,
    cx: i64,
    cy: i64,
    paras: &[String],
    size: u32,
) -> String {
    let mut body_paras = String::new();
    for p in paras {
        body_paras.push_str(&format!(
            "<a:p><a:r><a:rPr lang=\"en-US\" sz=\"{size}\"/><a:t>{}</a:t></a:r></a:p>",
            xml_escape(p)
        ));
    }
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"{}\"/><p:cNvSpPr txBox=\"1\"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap=\"square\"/><a:lstStyle/>{body_paras}</p:txBody></p:sp>",
        xml_escape(name)
    )
}

/// Build a valid PPTX package with one slide per Deck slide.
pub fn pptx_bytes(deck: &Deck) -> Vec<u8> {
    let slides: Vec<Slide> = if deck.slides.is_empty() {
        vec![Slide {
            title: Some("Slide".into()),
            lines: Vec::new(),
        }]
    } else {
        deck.slides.clone()
    };
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut overrides: Vec<(&str, &str)> = Vec::new();
    let mut presentation_rels: Vec<(String, &str, String)> = Vec::new();
    let mut presentation_sld_ids = String::new();
    for (i, slide) in slides.iter().enumerate() {
        let n = i + 1;
        let title = slide.title.clone().unwrap_or_else(|| format!("Slide {n}"));
        let title_shape =
            pptx_text_shape(2, "Title", 457200, 274320, 8229600, 1143000, &[title], 3200);
        let body_shape = if slide.lines.is_empty() {
            String::new()
        } else {
            let body: Vec<String> = slide.lines.iter().map(|l| format!("• {l}")).collect();
            pptx_text_shape(3, "Content", 457200, 1600200, 8229600, 4343400, &body, 2000)
        };
        let slide_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr>{title_shape}{body_shape}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
        );
        entries.push((format!("ppt/slides/slide{n}.xml"), slide_xml.into_bytes()));
        entries.push((
            format!("ppt/slides/_rels/slide{n}.xml.rels"),
            rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]).into_bytes(),
        ));
        let path = format!("ppt/slides/slide{n}.xml");
        overrides.push((
            Box::leak(path.into_boxed_str()) as &str,
            "application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
        ));
        presentation_rels.push((
            format!("rId{}", n + 1),
            "slide",
            format!("slides/slide{n}.xml"),
        ));
        presentation_sld_ids.push_str(&format!(
            "<p:sldId id=\"{}\" r:id=\"rId{}\"/>",
            255 + n,
            n + 1
        ));
    }
    let presentation = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:presentation xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId1\"/></p:sldMasterIdLst><p:sldIdLst>{presentation_sld_ids}</p:sldIdLst><p:sldSz cx=\"9144000\" cy=\"6858000\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/></p:presentation>",
    );
    let mut prow = vec![(
        "rId1".to_string(),
        "slideMaster",
        "slideMasters/slideMaster1.xml".to_string(),
    )];
    prow.extend(presentation_rels);
    let prow_refs: Vec<(&str, &str, &str)> = prow
        .iter()
        .map(|(id, k, t)| (id.as_str(), *k, t.as_str()))
        .collect();
    entries.push((
        "ppt/presentation.xml".to_string(),
        presentation.into_bytes(),
    ));
    entries.push((
        "ppt/_rels/presentation.xml.rels".to_string(),
        rels_xml(&prow_refs).into_bytes(),
    ));
    entries.push((
        "ppt/slideMasters/slideMaster1.xml".to_string(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldMaster xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/><p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>".as_bytes().to_vec(),
    ));
    entries.push((
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(),
        rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]).into_bytes(),
    ));
    entries.push((
        "ppt/slideLayouts/slideLayout1.xml".to_string(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"blank\"><p:cSld name=\"Blank\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>".as_bytes().to_vec(),
    ));
    entries.push((
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".to_string(),
        rels_xml(&[("rId1", "slideMaster", "../slideMasters/slideMaster1.xml")]).into_bytes(),
    ));
    overrides.push((
        "ppt/presentation.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
    ));
    overrides.push((
        "ppt/slideMasters/slideMaster1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
    ));
    overrides.push((
        "ppt/slideLayouts/slideLayout1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ));
    let mut all = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types(&overrides).into_bytes(),
        ),
        (
            "_rels/.rels".to_string(),
            rels_xml(&[("rId1", "officeDocument", "ppt/presentation.xml")]).into_bytes(),
        ),
    ];
    all.extend(entries);
    zip_write_store(&all)
}

// ── Text / Markdown / HTML / PDF projections ────────────────────────────────

pub fn doc_to_text(doc: &ParsedDoc) -> String {
    let mut lines: Vec<String> = Vec::new();
    for b in &doc.blocks {
        match b {
            DocBlock::Heading { text, .. } => lines.push(text.clone()),
            DocBlock::Paragraph { text } => {
                for l in text.split('\n') {
                    lines.push(l.to_string());
                }
            }
            DocBlock::Bullet { text } => lines.push(format!("- {text}")),
            DocBlock::Table { rows } => {
                for row in rows {
                    lines.push(row.join("\t"));
                }
            }
        }
    }
    lines.join("\n")
}

pub fn doc_to_markdown(doc: &ParsedDoc) -> String {
    let mut out = String::new();
    for b in &doc.blocks {
        match b {
            DocBlock::Heading { level, text } => {
                out.push_str(&"#".repeat((*level).clamp(1, 6) as usize));
                out.push(' ');
                out.push_str(text);
                out.push_str("\n\n");
            }
            DocBlock::Paragraph { text } => {
                out.push_str(text);
                out.push_str("\n\n");
            }
            DocBlock::Bullet { text } => {
                out.push_str("- ");
                out.push_str(text);
                out.push('\n');
            }
            DocBlock::Table { rows } => {
                for (i, row) in rows.iter().enumerate() {
                    out.push('|');
                    for cell in row {
                        out.push(' ');
                        out.push_str(&cell.replace('|', "\\|"));
                        out.push_str(" |");
                    }
                    out.push('\n');
                    if i == 0 {
                        out.push('|');
                        for _ in row {
                            out.push_str(" --- |");
                        }
                        out.push('\n');
                    }
                }
                out.push('\n');
            }
        }
    }
    out.trim_end().to_string() + "\n"
}

pub fn doc_to_html(doc: &ParsedDoc) -> String {
    let mut body = String::new();
    for b in &doc.blocks {
        match b {
            DocBlock::Heading { level, text } => {
                let l = (*level).clamp(1, 6);
                body.push_str(&format!("<h{l}>{}</h{l}>\n", xml_escape(text)));
            }
            DocBlock::Paragraph { text } => {
                body.push_str(&format!(
                    "<p>{}</p>\n",
                    xml_escape(text).replace('\n', "<br>")
                ));
            }
            DocBlock::Bullet { text } => {
                body.push_str(&format!("<li>{}</li>\n", xml_escape(text)));
            }
            DocBlock::Table { rows } => {
                body.push_str("<table>\n");
                for row in rows {
                    body.push_str("<tr>");
                    for cell in row {
                        body.push_str(&format!("<td>{}</td>", xml_escape(cell)));
                    }
                    body.push_str("</tr>\n");
                }
                body.push_str("</table>\n");
            }
        }
    }
    format!("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body>\n{body}</body></html>\n")
}

/// Grid rows of one sheet (row 0..max_row, col 0..max_col).
pub fn sheet_grid(sheet: &Sheet) -> Vec<Vec<String>> {
    let mut rows = Vec::with_capacity(sheet.max_row);
    for r in 0..sheet.max_row {
        let mut row = Vec::with_capacity(sheet.max_col);
        for c in 0..sheet.max_col {
            row.push(sheet.display((r, c)));
        }
        rows.push(row);
    }
    rows
}

pub(super) fn csv_escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn sheet_to_csv(sheet: &Sheet) -> String {
    sheet_grid(sheet)
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| csv_escape(cell))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn workbook_to_csv(workbook: &Workbook, sheet: Option<&str>) -> Result<String, KitError> {
    if sheet.is_none() && workbook.sheets.len() > 1 {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            format!(
                "sheet is required when the workbook has several sheets: {}",
                workbook
                    .sheets
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let s = workbook.sheet(sheet)?;
    Ok(sheet_to_csv(s))
}

pub fn workbook_to_markdown(workbook: &Workbook) -> String {
    let mut out = String::new();
    for (si, sheet) in workbook.sheets.iter().enumerate() {
        if si > 0 {
            out.push('\n');
        }
        out.push_str(&format!("## {}\n\n", sheet.name));
        let grid = sheet_grid(sheet);
        if grid.is_empty() {
            out.push_str("(empty)\n");
            continue;
        }
        for (ri, row) in grid.iter().enumerate() {
            out.push('|');
            for cell in row {
                out.push(' ');
                out.push_str(&cell.replace('|', "\\|").replace('\n', " "));
                out.push_str(" |");
            }
            out.push('\n');
            if ri == 0 {
                out.push('|');
                for _ in row {
                    out.push_str(" --- |");
                }
                out.push('\n');
            }
        }
    }
    out
}

pub fn workbook_to_html(workbook: &Workbook) -> String {
    let mut body = String::new();
    for sheet in &workbook.sheets {
        body.push_str(&format!("<h2>{}</h2>\n<table>\n", xml_escape(&sheet.name)));
        for row in sheet_grid(sheet) {
            body.push_str("<tr>");
            for cell in row {
                body.push_str(&format!("<td>{}</td>", xml_escape(&cell)));
            }
            body.push_str("</tr>\n");
        }
        body.push_str("</table>\n");
    }
    format!("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body>\n{body}</body></html>\n")
}

pub fn deck_to_text(deck: &Deck) -> String {
    let mut out = String::new();
    for (i, slide) in deck.slides.iter().enumerate() {
        out.push_str(&format!("--- Slide {} ---\n", i + 1));
        if let Some(t) = &slide.title {
            out.push_str(t);
            out.push('\n');
        }
        for line in &slide.lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub fn deck_to_markdown(deck: &Deck) -> String {
    let mut out = String::new();
    for slide in &deck.slides {
        out.push_str("# ");
        out.push_str(slide.title.as_deref().unwrap_or("Slide"));
        out.push_str("\n\n");
        for line in &slide.lines {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out.trim_end().to_string() + "\n"
}

pub fn deck_to_html(deck: &Deck) -> String {
    let mut body = String::new();
    for (i, slide) in deck.slides.iter().enumerate() {
        body.push_str(&format!(
            "<section class=\"slide\" id=\"slide-{}\">\n",
            i + 1
        ));
        body.push_str(&format!(
            "<h1>{}</h1>\n<ul>\n",
            xml_escape(slide.title.as_deref().unwrap_or("Slide"))
        ));
        for line in &slide.lines {
            body.push_str(&format!("<li>{}</li>\n", xml_escape(line)));
        }
        body.push_str("</ul>\n</section>\n");
    }
    format!("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body>\n{body}</body></html>\n")
}

pub fn model_to_text(model: &Model) -> String {
    match model {
        Model::Doc(d) => doc_to_text(d),
        Model::Workbook(w) => {
            let mut out = String::new();
            for sheet in &w.sheets {
                out.push_str(&format!("--- {} ---\n", sheet.name));
                for row in sheet_grid(sheet) {
                    out.push_str(&row.join("\t"));
                    out.push('\n');
                }
            }
            out.trim_end().to_string()
        }
        Model::Deck(d) => deck_to_text(d),
        Model::Text(t) => t.clone(),
    }
}

pub fn model_to_markdown(model: &Model) -> String {
    match model {
        Model::Doc(d) => doc_to_markdown(d),
        Model::Workbook(w) => workbook_to_markdown(w),
        Model::Deck(d) => deck_to_markdown(d),
        Model::Text(t) => t.clone(),
    }
}

pub fn model_to_html(model: &Model) -> String {
    match model {
        Model::Doc(d) => doc_to_html(d),
        Model::Workbook(w) => workbook_to_html(w),
        Model::Deck(d) => deck_to_html(d),
        Model::Text(t) => format!(
            "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body><pre>{}</pre></body></html>\n",
            xml_escape(t)
        ),
    }
}

/// Simple text PDF writer (PDF 1.4, Helvetica). Non-ASCII characters are
/// replaced with '?' and reported in missing_fonts so callers stay honest.
pub fn simple_pdf_bytes(lines: &[String]) -> (Vec<u8>, Vec<String>) {
    let mut used_non_ascii = false;
    let mut pages: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for line in lines {
        for chunk in wrap_line(line, 88) {
            current.push(chunk);
            if current.len() >= 52 {
                pages.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() || pages.is_empty() {
        pages.push(current);
    }
    let page_count = pages.len();
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: catalog, 2: pages, 3: font, then (content, page) pairs.
    let page_ids: Vec<usize> = (0..page_count).map(|i| 4 + i * 2 + 1).collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.push(format!("<< /Type /Pages /Kids [ {kids} ] /Count {page_count} >>").into_bytes());
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for (pi, page_lines) in pages.iter().enumerate() {
        let mut stream = String::from("BT /F1 11 Tf 42 800 Td 14 TL\n");
        for (li, line) in page_lines.iter().enumerate() {
            let mut ascii = String::new();
            for c in line.chars() {
                if c.is_ascii() && !c.is_control() {
                    ascii.push(c);
                } else {
                    used_non_ascii = true;
                    ascii.push('?');
                }
            }
            let escaped = ascii
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            if li == 0 {
                stream.push_str(&format!("({escaped}) Tj\n"));
            } else {
                stream.push_str(&format!("T* ({escaped}) Tj\n"));
            }
        }
        stream.push_str("ET");
        let content_id = 4 + pi * 2;
        let page_id = content_id + 1;
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            )
            .into_bytes(),
        );
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        ).into_bytes());
        let _ = page_id;
    }
    let mut pdf: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(obj);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    let missing = if used_non_ascii {
        vec!["Helvetica (non-ASCII characters replaced with ?)".to_string()]
    } else {
        Vec::new()
    };
    (pdf, missing)
}

pub fn wrap_line(line: &str, width: usize) -> Vec<String> {
    if line.chars().count() <= width {
        return vec![line.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in line.split_whitespace() {
        if cur.chars().count() + word.chars().count() + 1 > width && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(line.chars().take(width).collect());
    }
    out
}

// ── Create / convert entry points ───────────────────────────────────────────

pub(super) fn blocks_from_spec(spec: &Value) -> Result<ParsedDoc, KitError> {
    let mut doc = ParsedDoc::default();
    if let Some(arr) = spec.get("blocks").and_then(|v| v.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            if let Some(text) = item.as_str() {
                doc.blocks.push(DocBlock::Paragraph {
                    text: text.to_string(),
                });
                continue;
            }
            let Some(obj) = item.as_object() else {
                return Err(KitError::new(
                    ERR_INVALID_REQUEST,
                    format!("blocks[{i}] must be an object or string"),
                ));
            };
            let ty = obj
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("paragraph");
            match ty {
                "heading" => {
                    let text = obj
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let level = obj
                        .get("level")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1)
                        .clamp(1, 6) as u8;
                    doc.blocks.push(DocBlock::Heading { level, text });
                }
                "bullet" | "list" => {
                    let text = obj
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    doc.blocks.push(DocBlock::Bullet { text });
                }
                "table" => {
                    let rows: Vec<Vec<String>> = obj
                        .get("rows")
                        .and_then(|v| v.as_array())
                        .map(|rows| {
                            rows.iter()
                                .map(|row| {
                                    row.as_array()
                                        .map(|cells| {
                                            cells
                                                .iter()
                                                .map(|c| match c {
                                                    Value::String(s) => s.clone(),
                                                    other => other.to_string(),
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default()
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    doc.blocks.push(DocBlock::Table { rows });
                }
                _ => {
                    let text = obj
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    doc.blocks.push(DocBlock::Paragraph { text });
                }
            }
        }
    } else if let Some(text) = spec
        .get("markdown")
        .or_else(|| spec.get("content"))
        .or_else(|| spec.get("text"))
        .and_then(|v| v.as_str())
    {
        doc = parse_markdown(text);
    }
    if let Some(title) = spec.get("title").and_then(|v| v.as_str()) {
        if !title.trim().is_empty() {
            doc.title = Some(title.to_string());
            let has_h1 = doc
                .blocks
                .iter()
                .any(|b| matches!(b, DocBlock::Heading { level: 1, .. }));
            if !has_h1 {
                doc.blocks.insert(
                    0,
                    DocBlock::Heading {
                        level: 1,
                        text: title.to_string(),
                    },
                );
            }
        }
    }
    Ok(doc)
}

pub(super) fn cells_from_rows(rows: &Value) -> Vec<Vec<Cell>> {
    let mut out = Vec::new();
    let Some(arr) = rows.as_array() else {
        return out;
    };
    for (r, row) in arr.iter().enumerate() {
        let mut out_row = Vec::new();
        let Some(cells) = row.as_array() else {
            continue;
        };
        for (c, val) in cells.iter().enumerate() {
            let cell = match val {
                Value::Number(n) => Cell {
                    row: r,
                    col: c,
                    formula: None,
                    value: CellValue::Num(n.as_f64().unwrap_or(0.0)),
                },
                Value::Bool(b) => Cell {
                    row: r,
                    col: c,
                    formula: None,
                    value: CellValue::Bool(*b),
                },
                Value::String(s) => {
                    if let Some(f) = s.strip_prefix('=') {
                        Cell {
                            row: r,
                            col: c,
                            formula: Some(f.to_string()),
                            value: CellValue::Empty,
                        }
                    } else {
                        Cell {
                            row: r,
                            col: c,
                            formula: None,
                            value: CellValue::Str(s.clone()),
                        }
                    }
                }
                Value::Null => Cell {
                    row: r,
                    col: c,
                    formula: None,
                    value: CellValue::Empty,
                },
                other => Cell {
                    row: r,
                    col: c,
                    formula: None,
                    value: CellValue::Str(other.to_string()),
                },
            };
            out_row.push(cell);
        }
        out.push(out_row);
    }
    out
}

pub(super) fn workbook_from_spec(spec: &Value) -> Result<Workbook, KitError> {
    let mut sheets: Vec<Sheet> = Vec::new();
    if let Some(arr) = spec.get("sheets").and_then(|v| v.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Sheet{}", i + 1));
            let mut sheet = Sheet {
                name,
                ..Default::default()
            };
            if let Some(rows) = item.get("rows") {
                for (r, row) in cells_from_rows(rows).into_iter().enumerate() {
                    for cell in row {
                        let mut cell = cell;
                        cell.row = r;
                        sheet.set(r, cell.col, cell);
                    }
                }
            } else if let Some(cells) = item.get("cells").and_then(|v| v.as_array()) {
                for cell_val in cells {
                    let Some(obj) = cell_val.as_object() else {
                        continue;
                    };
                    let addr = obj.get("ref").and_then(|v| v.as_str()).unwrap_or("");
                    let col = col_from_ref(addr).unwrap_or(0);
                    let row = addr
                        .chars()
                        .skip_while(|c| c.is_ascii_alphabetic())
                        .collect::<String>()
                        .parse::<usize>()
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or(0);
                    let raw = obj.get("value").cloned().unwrap_or(Value::Null);
                    let parsed = cells_from_rows(&json_rows_one(row, col, &raw));
                    if let Some(c) = parsed.into_iter().next().and_then(|r| r.into_iter().next()) {
                        sheet.set(row, col, c);
                    }
                }
            }
            sheets.push(sheet);
        }
    } else if let Some(rows) = spec.get("rows") {
        let mut sheet = Sheet {
            name: "Sheet1".into(),
            ..Default::default()
        };
        for (r, row) in cells_from_rows(rows).into_iter().enumerate() {
            for cell in row {
                sheet.set(r, cell.col, cell);
            }
        }
        sheets.push(sheet);
    } else if let Some(content) = spec
        .get("content")
        .or_else(|| spec.get("csv"))
        .and_then(|v| v.as_str())
    {
        let wb = parse_csv(content, ',');
        sheets.extend(wb.sheets);
    }
    if sheets.is_empty() {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            "xlsx requires 'sheets' or 'rows' (or CSV 'content')",
        ));
    }
    Ok(Workbook { sheets })
}

pub(super) fn json_rows_one(row: usize, col: usize, value: &Value) -> Value {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    for r in 0..=row {
        let mut cols = Vec::new();
        for c in 0..=col {
            if r == row && c == col {
                cols.push(value.clone());
            } else {
                cols.push(Value::Null);
            }
        }
        rows.push(cols);
    }
    Value::Array(rows.into_iter().map(Value::Array).collect())
}

pub(super) fn deck_from_spec(spec: &Value) -> Result<Deck, KitError> {
    let mut deck = Deck::default();
    if let Some(arr) = spec.get("slides").and_then(|v| v.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            if let Some(text) = item.as_str() {
                deck.slides.push(Slide {
                    title: Some(format!("Slide {}", i + 1)),
                    lines: vec![text.to_string()],
                });
                continue;
            }
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let mut lines = Vec::new();
            if let Some(bullets) = item.get("bullets").and_then(|v| v.as_array()) {
                for b in bullets {
                    if let Some(s) = b.as_str() {
                        lines.push(s.to_string());
                    }
                }
            }
            if let Some(extra) = item.get("lines").and_then(|v| v.as_array()) {
                for b in extra {
                    if let Some(s) = b.as_str() {
                        lines.push(s.to_string());
                    }
                }
            }
            deck.slides.push(Slide { title, lines });
        }
    } else if let Some(content) = spec
        .get("content")
        .or_else(|| spec.get("markdown"))
        .and_then(|v| v.as_str())
    {
        let mut current: Option<Slide> = None;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(title) = trimmed.strip_prefix("# ") {
                if let Some(s) = current.take() {
                    deck.slides.push(s);
                }
                current = Some(Slide {
                    title: Some(title.trim().to_string()),
                    lines: Vec::new(),
                });
            } else if let Some(bullet) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            {
                let slide = current.get_or_insert_with(Slide::default);
                slide.lines.push(bullet.trim().to_string());
            } else {
                let slide = current.get_or_insert_with(Slide::default);
                if slide.title.is_none() {
                    slide.title = Some(trimmed.to_string());
                } else {
                    slide.lines.push(trimmed.to_string());
                }
            }
        }
        if let Some(s) = current {
            deck.slides.push(s);
        }
    }
    if deck.slides.is_empty() {
        return Err(KitError::new(
            ERR_INVALID_REQUEST,
            "pptx requires 'slides' or markdown 'content'",
        ));
    }
    Ok(deck)
}

/// Create a new document from a JSON spec. Returns bytes + metadata.
pub fn create_document(format: &str, spec: &Value) -> Result<Generated, KitError> {
    let fmt = format.trim().trim_start_matches('.').to_ascii_lowercase();
    let missing_fonts = Vec::new();
    match fmt.as_str() {
        "docx" => {
            let doc = blocks_from_spec(spec)?;
            let page_count = Some((doc.blocks.len() / 32).max(1));
            Ok(Generated { bytes: docx_bytes(&doc), page_count, missing_fonts })
        }
        "xlsx" => {
            let wb = workbook_from_spec(spec)?;
            let page_count = Some(wb.sheets.len().max(1));
            Ok(Generated { bytes: xlsx_bytes(&wb), page_count, missing_fonts })
        }
        "pptx" => {
            let deck = deck_from_spec(spec)?;
            let page_count = Some(deck.slides.len().max(1));
            Ok(Generated { bytes: pptx_bytes(&deck), page_count, missing_fonts })
        }
        "md" | "markdown" => {
            let doc = blocks_from_spec(spec)?;
            Ok(Generated { bytes: doc_to_markdown(&doc).into_bytes(), page_count: None, missing_fonts })
        }
        "txt" => {
            let content = spec
                .get("content")
                .or_else(|| spec.get("text"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| doc_to_text(&blocks_from_spec(spec).unwrap_or_default()));
            Ok(Generated { bytes: content.into_bytes(), page_count: None, missing_fonts })
        }
        "html" | "htm" => {
            let doc = blocks_from_spec(spec)?;
            Ok(Generated { bytes: doc_to_html(&doc).into_bytes(), page_count: None, missing_fonts })
        }
        "csv" => {
            let text = if let Some(content) = spec.get("content").and_then(|v| v.as_str()) {
                content.to_string()
            } else {
                let wb = workbook_from_spec(spec)?;
                sheet_to_csv(wb.sheets.first().unwrap())
            };
            Ok(Generated { bytes: text.into_bytes(), page_count: None, missing_fonts })
        }
        "json" => {
            let text = if let Some(content) = spec.get("content").and_then(|v| v.as_str()) {
                content.to_string()
            } else {
                let mut clone = spec.clone();
                if let Some(obj) = clone.as_object_mut() {
                    obj.remove("format");
                    obj.remove("path");
                }
                serde_json::to_string_pretty(&clone).unwrap_or_else(|_| "{}".to_string())
            };
            Ok(Generated { bytes: text.into_bytes(), page_count: None, missing_fonts })
        }
        "pdf" => {
            let text = if let Some(content) = spec.get("content").or_else(|| spec.get("text")).and_then(|v| v.as_str()) {
                content.to_string()
            } else {
                doc_to_text(&blocks_from_spec(spec)?)
            };
            let lines: Vec<String> = text.lines().map(|l| l.trim_end().to_string()).collect();
            let (bytes, fonts) = simple_pdf_bytes(&lines);
            let pages = bytes
                .windows(7)
                .filter(|w| w == b"/Count ")
                .count();
            let _ = pages;
            Ok(Generated { bytes, page_count: Some((lines.len() / 52).max(1)), missing_fonts: fonts })
        }
        other => Err(KitError::new(
            ERR_UNSUPPORTED_FORMAT,
            format!("cannot create format {other:?}; supported: docx, xlsx, pptx, pdf, md, html, txt, csv, json"),
        )),
    }
}

/// Convert a parsed model to a target format (no external binaries).
pub fn convert_model(
    model: &Model,
    format: &str,
    sheet: Option<&str>,
) -> Result<Generated, KitError> {
    let fmt = format.trim().trim_start_matches('.').to_ascii_lowercase();
    let missing_fonts = Vec::new();
    match fmt.as_str() {
        "txt" => Ok(Generated {
            bytes: model_to_text(model).into_bytes(),
            page_count: None,
            missing_fonts,
        }),
        "md" | "markdown" => Ok(Generated {
            bytes: model_to_markdown(model).into_bytes(),
            page_count: None,
            missing_fonts,
        }),
        "html" | "htm" => Ok(Generated {
            bytes: model_to_html(model).into_bytes(),
            page_count: None,
            missing_fonts,
        }),
        "json" => {
            let value = match model {
                Model::Doc(d) => {
                    serde_json::json!({ "blocks": d.blocks.len(), "text": doc_to_text(d) })
                }
                Model::Workbook(w) => serde_json::json!({
                    "sheets": w.sheets.iter().map(|s| serde_json::json!({
                        "name": s.name,
                        "rows": sheet_grid(s)
                    })).collect::<Vec<_>>()
                }),
                Model::Deck(d) => serde_json::json!({
                    "slides": d.slides.iter().map(|s| serde_json::json!({
                        "title": s.title,
                        "lines": s.lines
                    })).collect::<Vec<_>>()
                }),
                Model::Text(t) => serde_json::json!({ "text": t }),
            };
            Ok(Generated {
                bytes: serde_json::to_string_pretty(&value)
                    .unwrap_or_default()
                    .into_bytes(),
                page_count: None,
                missing_fonts,
            })
        }
        "csv" => match model {
            Model::Workbook(wb) => Ok(Generated {
                bytes: workbook_to_csv(wb, sheet)?.into_bytes(),
                page_count: None,
                missing_fonts,
            }),
            _ => Err(KitError::new(
                ERR_INVALID_REQUEST,
                "csv conversion requires a spreadsheet input (xls, xlsx, ods, csv)",
            )),
        },
        "docx" => {
            let doc = match model {
                Model::Doc(d) => d.clone(),
                other => parse_markdown(&model_to_markdown(other)),
            };
            let page_count = Some((doc.blocks.len() / 32).max(1));
            Ok(Generated {
                bytes: docx_bytes(&doc),
                page_count,
                missing_fonts,
            })
        }
        "xlsx" => match model {
            Model::Workbook(wb) => Ok(Generated {
                bytes: xlsx_bytes(wb),
                page_count: Some(wb.sheets.len().max(1)),
                missing_fonts,
            }),
            _ => Err(KitError::new(
                ERR_INVALID_REQUEST,
                "xlsx conversion requires a spreadsheet input (xls, xlsx, ods, csv)",
            )),
        },
        "pptx" => {
            let deck = match model {
                Model::Deck(d) => d.clone(),
                other => {
                    let spec = serde_json::json!({ "content": model_to_markdown(other) });
                    deck_from_spec(&spec)?
                }
            };
            let page_count = Some(deck.slides.len().max(1));
            Ok(Generated {
                bytes: pptx_bytes(&deck),
                page_count,
                missing_fonts,
            })
        }
        "pdf" => {
            let text = model_to_text(model);
            let lines: Vec<String> = text.lines().map(|l| l.trim_end().to_string()).collect();
            let (bytes, fonts) = simple_pdf_bytes(&lines);
            Ok(Generated {
                bytes,
                page_count: Some((lines.len() / 52).max(1)),
                missing_fonts: fonts,
            })
        }
        "odt" | "ods" | "odp" => {
            let hint = match model.family() {
                Family::Text if fmt != "odt" => {
                    "use docx, pdf, md, html or txt (or install LibreOffice)"
                }
                Family::Spreadsheet if fmt != "ods" => {
                    "use xlsx, pdf, csv or html (or install LibreOffice)"
                }
                Family::Presentation if fmt != "odp" => {
                    "use pptx, pdf, md or html (or install LibreOffice)"
                }
                _ => "install LibreOffice (soffice) to convert to OpenDocument formats",
            };
            Err(KitError::new(
                ERR_UNSUPPORTED_FORMAT,
                format!("cannot convert to {fmt}: {hint}"),
            ))
        }
        other => Err(KitError::new(
            ERR_UNSUPPORTED_FORMAT,
            format!("unsupported output format {other:?}"),
        )),
    }
}
