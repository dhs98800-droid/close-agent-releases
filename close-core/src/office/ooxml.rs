use super::*;

/// Lowercase extension without dot.
pub fn extension_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(pos) if pos > 0 => name[pos + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Family for an extension, if supported.
pub fn family_of_extension(ext: &str) -> Option<Family> {
    match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "doc" | "docx" | "odt" | "txt" | "md" | "markdown" | "rtf" | "html" | "htm" => {
            Some(Family::Text)
        }
        "xls" | "xlsx" | "ods" | "csv" | "tsv" => Some(Family::Spreadsheet),
        "ppt" | "pptx" | "odp" => Some(Family::Presentation),
        "pdf" => Some(Family::Pdf),
        _ => None,
    }
}

/// Conversions allowed for each input family (mirrors CONVERSION_OUTPUTS).
pub fn conversion_outputs(family: Family) -> &'static [&'static str] {
    match family {
        Family::Text => &["pdf", "docx", "odt", "txt", "md", "html"],
        Family::Spreadsheet => &["pdf", "xlsx", "ods", "csv", "md", "json"],
        Family::Presentation => &["pdf", "pptx", "odp", "txt", "md"],
        Family::Pdf => &[],
    }
}

// ------------------------------ ZIP writer ----------------------------------

pub(super) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Build a STORED (uncompressed) ZIP archive from (name, bytes) entries.
pub fn zip_store(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

pub(super) fn zip_u16(bytes: &[u8], off: usize) -> Option<usize> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]) as usize)
}

pub(super) fn zip_u32(bytes: &[u8], off: usize) -> Option<usize> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize)
}

/// Read every entry of a ZIP (STORED or DEFLATE) into name -> bytes.
///
/// Every offset/length pair is bounds-checked (P1 C2), and both per-entry and
/// total decompressed sizes are capped (P2-6). A malformed archive returns
/// `None` instead of panicking or silently truncating the central directory.
pub fn zip_read(bytes: &[u8]) -> Option<BTreeMap<String, Vec<u8>>> {
    if bytes.len() < 22 {
        return None;
    }
    let eocd = (0..=bytes.len() - 4)
        .rev()
        .find(|i| bytes.get(*i..*i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]))?;
    let count = zip_u16(bytes, eocd.checked_add(10)?)?;
    let central_off = zip_u32(bytes, eocd.checked_add(16)?)?;
    let mut out = BTreeMap::new();
    let mut pos = central_off;
    let mut total_out = 0usize;
    for _ in 0..count {
        if pos.checked_add(46)? > bytes.len() || bytes.get(pos..pos + 4) != Some(b"PK\x01\x02") {
            return None;
        }
        let method = zip_u16(bytes, pos + 10)?;
        let comp_size = zip_u32(bytes, pos + 20)?;
        let name_len = zip_u16(bytes, pos + 28)?;
        let extra_len = zip_u16(bytes, pos + 30)?;
        let comment_len = zip_u16(bytes, pos + 32)?;
        let local_off = zip_u32(bytes, pos + 42)?;
        let name_start = pos.checked_add(46)?;
        let name_end = name_start.checked_add(name_len)?;
        let name = String::from_utf8_lossy(bytes.get(name_start..name_end)?).to_string();
        pos = pos
            .checked_add(46)?
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
        if local_off.checked_add(30)? > bytes.len()
            || bytes.get(local_off..local_off + 4) != Some(b"PK\x03\x04")
        {
            continue;
        }
        let l_name = zip_u16(bytes, local_off + 26)?;
        let l_extra = zip_u16(bytes, local_off + 28)?;
        let data_start = local_off
            .checked_add(30)?
            .checked_add(l_name)?
            .checked_add(l_extra)?;
        let data_end = data_start.checked_add(comp_size)?;
        let raw = bytes.get(data_start..data_end)?;
        let remaining = MAX_ZIP_TOTAL_BYTES.checked_sub(total_out)?;
        let cap = MAX_ZIP_ENTRY_BYTES.min(remaining);
        let data = if method == 0 {
            if raw.len() > cap {
                return None;
            }
            raw.to_vec()
        } else if method == 8 {
            use flate2::read::DeflateDecoder;
            use std::io::Read;
            let mut decoder = DeflateDecoder::new(raw);
            let mut buf = Vec::new();
            decoder
                .by_ref()
                .take(cap as u64 + 1)
                .read_to_end(&mut buf)
                .ok()?;
            if buf.len() > cap {
                return None;
            }
            buf
        } else {
            continue;
        };
        total_out = total_out.checked_add(data.len())?;
        out.insert(name, data);
    }
    Some(out)
}

pub(super) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{27}' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

pub(super) fn xml_unescape(s: &str) -> String {
    let mut out = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    // Numeric entities.
    let mut result = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(pos) = rest.find("&#") {
        result.push_str(&rest[..pos]);
        let tail = &rest[pos + 2..];
        if let Some(end) = tail.find(';') {
            let num = &tail[..end];
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            if let Some(c) = code.and_then(char::from_u32) {
                result.push(c);
            }
            rest = &tail[end + 1..];
        } else {
            result.push_str("&#");
            rest = tail;
        }
    }
    result.push_str(rest);
    out = result;
    out
}

pub(super) fn strip_tags(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in xml.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    xml_unescape(&out)
}

pub(super) fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("1970-01-01T00:00:{}Z", secs % 60)
}

impl TextDoc {
    pub fn from_plain(text: &str) -> Self {
        let mut blocks = Vec::new();
        let mut paragraph: Vec<String> = Vec::new();
        let mut code: Vec<String> = Vec::new();
        let mut in_code = false;
        let flush_para = |blocks: &mut Vec<Block>, para: &mut Vec<String>| {
            if !para.is_empty() {
                blocks.push(Block::Paragraph(para.join("\n")));
                para.clear();
            }
        };
        for raw in text.lines() {
            let line = raw.trim_end();
            if line.trim_start().starts_with("```") {
                if in_code {
                    blocks.push(Block::Code(code.join("\n")));
                    code.clear();
                    in_code = false;
                } else {
                    flush_para(&mut blocks, &mut paragraph);
                    in_code = true;
                }
                continue;
            }
            if in_code {
                code.push(line.to_string());
                continue;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                flush_para(&mut blocks, &mut paragraph);
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("# ") {
                flush_para(&mut blocks, &mut paragraph);
                blocks.push(Block::Heading(1, rest.trim().to_string()));
            } else if let Some(rest) = trimmed.strip_prefix("## ") {
                flush_para(&mut blocks, &mut paragraph);
                blocks.push(Block::Heading(2, rest.trim().to_string()));
            } else if let Some(rest) = trimmed.strip_prefix("### ") {
                flush_para(&mut blocks, &mut paragraph);
                blocks.push(Block::Heading(3, rest.trim().to_string()));
            } else if let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            {
                flush_para(&mut blocks, &mut paragraph);
                blocks.push(Block::Bullet(rest.trim().to_string()));
            } else {
                paragraph.push(line.to_string());
            }
        }
        if in_code {
            blocks.push(Block::Code(code.join("\n")));
        }
        flush_para(&mut blocks, &mut paragraph);
        let title = blocks
            .iter()
            .find_map(|b| match b {
                Block::Heading(level, t) if *level == 1 => Some(t.clone()),
                _ => None,
            })
            .unwrap_or_default();
        Self { title, blocks }
    }

    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            match b {
                Block::Heading(_, t) => {
                    out.push_str(t);
                    out.push('\n');
                }
                Block::Paragraph(t) => {
                    out.push_str(t);
                    out.push('\n');
                }
                Block::Bullet(t) => {
                    out.push_str("- ");
                    out.push_str(t);
                    out.push('\n');
                }
                Block::Code(t) => {
                    out.push_str(t);
                    out.push('\n');
                }
            }
        }
        out.trim_end().to_string()
    }

    pub fn markdown(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            match b {
                Block::Heading(l, t) => {
                    out.push_str(&"#".repeat((*l).clamp(1, 6) as usize));
                    out.push(' ');
                    out.push_str(t);
                    out.push_str("\n\n");
                }
                Block::Paragraph(t) => {
                    out.push_str(t);
                    out.push_str("\n\n");
                }
                Block::Bullet(t) => {
                    out.push_str("- ");
                    out.push_str(t);
                    out.push('\n');
                }
                Block::Code(t) => {
                    out.push_str("```\n");
                    out.push_str(t);
                    out.push_str("\n```\n\n");
                }
            }
        }
        out.trim_end().to_string()
    }

    pub fn from_extracted(text: &str) -> Self {
        Self::from_plain(text)
    }
}

// ------------------------------ Writers -------------------------------------

/// Write a .docx package from a text document.
pub fn write_docx(doc: &TextDoc) -> Vec<u8> {
    let mut body = String::new();
    for b in &doc.blocks {
        match b {
            Block::Heading(level, text) => {
                body.push_str(&format!(
                    "<w:p><w:pPr><w:pStyle w:val=\"Heading{}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    (*level).clamp(1, 6),
                    xml_escape(text)
                ));
            }
            Block::Paragraph(text) => {
                for line in text.split('\n') {
                    body.push_str(&format!(
                        "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                        xml_escape(line)
                    ));
                }
            }
            Block::Bullet(text) => {
                body.push_str(&format!(
                    "<w:p><w:r><w:t xml:space=\"preserve\">\u{2022} {}</w:t></w:r></w:p>",
                    xml_escape(text)
                ));
            }
            Block::Code(text) => {
                for line in text.split('\n') {
                    body.push_str(&format!(
                        "<w:p><w:r><w:rPr><w:rFonts w:ascii=\"Courier New\" w:hAnsi=\"Courier New\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                        xml_escape(line)
                    ));
                }
            }
        }
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{}</w:body></w:document>",
        body
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:rPr><w:b/><w:sz w:val=\"32\"/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Heading2\"><w:name w:val=\"heading 2\"/><w:rPr><w:b/><w:sz w:val=\"28\"/></w:rPr></w:style></w:styles>";
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/></Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";
    let doc_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>";
    zip_store(&[
        (
            "[Content_Types].xml".into(),
            content_types.as_bytes().to_vec(),
        ),
        ("_rels/.rels".into(), rels.as_bytes().to_vec()),
        ("word/document.xml".into(), document.into_bytes()),
        ("word/styles.xml".into(), styles.as_bytes().to_vec()),
        (
            "word/_rels/document.xml.rels".into(),
            doc_rels.as_bytes().to_vec(),
        ),
    ])
}

/// Parse a .docx package back into a text document.
pub fn read_docx(bytes: &[u8]) -> Option<TextDoc> {
    let entries = zip_read(bytes)?;
    let doc = entries.get("word/document.xml")?;
    let xml = String::from_utf8_lossy(doc);
    let mut blocks = Vec::new();
    for chunk in xml.split("<w:p") {
        if !chunk.contains("</w:p>") {
            continue;
        }
        let text = xml_unescape(&strip_tags(chunk));
        if text.trim().is_empty() {
            continue;
        }
        let level = if chunk.contains("Heading1") || chunk.contains("heading 1") {
            1
        } else if chunk.contains("Heading2") {
            2
        } else if chunk.contains("Heading3") {
            3
        } else {
            0
        };
        let trimmed = text.trim().to_string();
        if trimmed.starts_with("\u{2022} ") {
            blocks.push(Block::Bullet(
                trimmed.trim_start_matches("\u{2022} ").to_string(),
            ));
        } else if level > 0 {
            blocks.push(Block::Heading(level, trimmed));
        } else {
            blocks.push(Block::Paragraph(trimmed));
        }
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

/// Write a .xlsx package from a workbook (inline strings, numeric detection).
pub fn write_xlsx(wb: &Workbook) -> Vec<u8> {
    let sheets = if wb.sheets.is_empty() {
        vec![Sheet {
            name: "Sheet1".into(),
            rows: Vec::new(),
        }]
    } else {
        wb.sheets.clone()
    };
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut ct = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    );
    let mut wb_sheets = String::new();
    let mut wb_rels = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
    for (idx, sheet) in sheets.iter().enumerate() {
        let n = idx + 1;
        ct.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
        let name = if sheet.name.trim().is_empty() {
            format!("Sheet{n}")
        } else {
            sheet.name.chars().take(31).collect()
        };
        wb_sheets.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{n}\" r:id=\"rId{n}\"/>",
            xml_escape(&name)
        ));
        wb_rels.push_str(&format!(
            "<Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>"
        ));
        let mut rows_xml = String::new();
        for (r, row) in sheet.rows.iter().enumerate() {
            rows_xml.push_str(&format!("<row r=\"{}\">", r + 1));
            for (c, cell) in row.iter().enumerate() {
                let col = col_name(c);
                let cell_ref = format!("{}{}", col, r + 1);
                if let Ok(num) = cell.trim().parse::<f64>() {
                    if cell.trim().parse::<i64>().is_ok() || cell.contains('.') {
                        rows_xml.push_str(&format!("<c r=\"{cell_ref}\"><v>{}</v></c>", num));
                        continue;
                    }
                }
                rows_xml.push_str(&format!(
                    "<c r=\"{cell_ref}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                    xml_escape(cell)
                ));
            }
            rows_xml.push_str("</row>");
        }
        let sheet_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows_xml}</sheetData></worksheet>"
        );
        entries.push((
            format!("xl/worksheets/sheet{n}.xml"),
            sheet_xml.into_bytes(),
        ));
    }
    ct.push_str("</Types>");
    wb_rels.push_str("</Relationships>");
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{wb_sheets}</sheets></workbook>"
    );
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>";
    entries.push(("[Content_Types].xml".into(), ct.into_bytes()));
    entries.push(("_rels/.rels".into(), rels.as_bytes().to_vec()));
    entries.push(("xl/workbook.xml".into(), workbook.into_bytes()));
    entries.push(("xl/_rels/workbook.xml.rels".into(), wb_rels.into_bytes()));
    zip_store(&entries)
}

pub(super) fn col_name(index: usize) -> String {
    let mut n = index + 1;
    let mut out = String::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.insert(0, (b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    out
}

/// Read an .xlsx package back into a workbook.
pub fn read_xlsx(bytes: &[u8]) -> Option<Workbook> {
    let entries = zip_read(bytes)?;
    let shared: Vec<String> = entries
        .get("xl/sharedStrings.xml")
        .map(|b| {
            let xml = String::from_utf8_lossy(b);
            xml.split("<si")
                .skip(1)
                .map(|chunk| {
                    let inner = chunk.find('>').map(|i| &chunk[i + 1..]).unwrap_or("");
                    xml_unescape(&strip_tags(inner))
                })
                .collect()
        })
        .unwrap_or_default();
    let wb_xml = String::from_utf8_lossy(entries.get("xl/workbook.xml")?).to_string();
    let mut names: Vec<String> = Vec::new();
    let mut rest = wb_xml.as_str();
    while let Some(pos) = rest.find("<sheet ") {
        let tail = &rest[pos + 7..];
        let end = tail.find('>').unwrap_or(tail.len());
        let tag = &tail[..end];
        if let Some(npos) = tag.find("name=\"") {
            let after = &tag[npos + 6..];
            if let Some(q) = after.find('"') {
                names.push(xml_unescape(&after[..q]));
            }
        }
        rest = &tail[end..];
    }
    let mut sheet_entries: Vec<(usize, String)> = entries
        .keys()
        .filter(|k| k.starts_with("xl/worksheets/sheet") && k.ends_with(".xml"))
        .filter_map(|k| {
            let num = k
                .trim_start_matches("xl/worksheets/sheet")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .ok()?;
            Some((num, k.clone()))
        })
        .collect();
    sheet_entries.sort_by_key(|(n, _)| *n);
    let mut sheets = Vec::new();
    for (idx, (_, key)) in sheet_entries.iter().enumerate() {
        let xml = String::from_utf8_lossy(&entries[key]).to_string();
        let rows = parse_sheet_xml(&xml, &shared);
        sheets.push(Sheet {
            name: names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("Sheet{}", idx + 1)),
            rows,
        });
    }
    Some(Workbook { sheets })
}

pub(super) fn attr_value(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let pos = tag.find(&needle)?;
    let after = &tag[pos + needle.len()..];
    let end = after.find('"')?;
    Some(xml_unescape(&after[..end]))
}

pub(super) fn parse_sheet_xml(xml: &str, shared: &[String]) -> Vec<Vec<String>> {
    let mut cells: Vec<(usize, usize, String)> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut rest = xml;
    while let Some(pos) = rest.find("<c ") {
        let tail = &rest[pos + 3..];
        let tag_end = match tail.find('>') {
            Some(e) => e,
            None => break,
        };
        let tag = &tail[..tag_end];
        let mut content = String::new();
        let mut next = tail.len();
        if !tag.ends_with('/') {
            let after = &tail[tag_end + 1..];
            let close = after.find("</c>").unwrap_or(after.len());
            let body = &after[..close];
            content = if let Some(pos) = body.find("<is>") {
                let t = &body[pos + 4..];
                let tend = t.find("</is>").unwrap_or(t.len());
                xml_unescape(&strip_tags(&t[..tend]))
            } else if let Some(pos) = body.find("<v>") {
                let t = &body[pos + 3..];
                let v = t.find("</v>").unwrap_or(t.len());
                let raw = xml_unescape(&t[..v]);
                if attr_value(tag, "t").as_deref() == Some("s") {
                    raw.parse::<usize>()
                        .ok()
                        .and_then(|i| shared.get(i).cloned())
                        .unwrap_or(raw)
                } else {
                    raw
                }
            } else {
                String::new()
            };
            next = tag_end + 1 + close + 4;
        }
        let r: usize = attr_value(tag, "r")
            .and_then(|r| {
                r.chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .ok()
            })
            .map(|n: usize| n.saturating_sub(1))
            .unwrap_or_else(|| cells.last().map(|(r, _, _)| *r).unwrap_or(0));
        let col_letters: String = attr_value(tag, "r")
            .unwrap_or_default()
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        let mut col = 0usize;
        for ch in col_letters.chars() {
            col = col * 26 + (ch.to_ascii_uppercase() as usize - 'A' as usize + 1);
        }
        let col = if col == 0 {
            cells.last().map(|(_, c, _)| *c + 1).unwrap_or(0)
        } else {
            col - 1
        };
        max_row = max_row.max(r);
        max_col = max_col.max(col);
        cells.push((r, col, content));
        rest = &tail[next.min(tail.len())..];
    }
    let mut rows: Vec<Vec<String>> = vec![Vec::new(); max_row + 1];
    for row in rows.iter_mut() {
        row.resize(max_col + 1, String::new());
    }
    for (r, c, v) in cells {
        if r < rows.len() && c < rows[r].len() {
            rows[r][c] = v;
        }
    }
    if rows.len() == 1 && rows[0].iter().all(|s| s.is_empty()) {
        rows.clear();
    }
    rows
}

/// Write a minimal .pptx package.
pub fn write_pptx(deck: &Deck) -> Vec<u8> {
    let slides = if deck.slides.is_empty() {
        vec![Slide {
            title: "Slide 1".into(),
            bullets: Vec::new(),
        }]
    } else {
        deck.slides.clone()
    };
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut ct = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>");
    let mut pres_rels = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
    let mut pres_slides = String::new();
    for (idx, slide) in slides.iter().enumerate() {
        let n = idx + 1;
        ct.push_str(&format!("<Override PartName=\"/ppt/slides/slide{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"));
        pres_rels.push_str(&format!("<Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{n}.xml\"/>"));
        pres_slides.push_str(&format!("<p:sldId id=\"{}\" r:id=\"rId{n}\"/>", 255 + n));
        let mut shapes = String::new();
        shapes.push_str(&format!(
            "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title\"/><p:cNvSpPr txBox=\"1\"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp>",
            xml_escape(&slide.title)
        ));
        let mut bullet_paras = String::new();
        for b in &slide.bullets {
            bullet_paras.push_str(&format!(
                "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
                xml_escape(b)
            ));
        }
        shapes.push_str(&format!(
            "<p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Body\"/><p:cNvSpPr txBox=\"1\"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{bullet_paras}</p:txBody></p:sp>"
        ));
        let slide_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"
        );
        entries.push((format!("ppt/slides/slide{n}.xml"), slide_xml.into_bytes()));
        let slide_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/></Relationships>";
        entries.push((
            format!("ppt/slides/_rels/slide{n}.xml.rels"),
            slide_rels.as_bytes().to_vec(),
        ));
    }
    ct.push_str("</Types>");
    pres_rels.push_str("</Relationships>");
    let presentation = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:presentation xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:sldIdLst>{pres_slides}</p:sldIdLst><p:sldSz cx=\"9144000\" cy=\"6858000\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/></p:presentation>"
    );
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"ppt/presentation.xml\"/></Relationships>";
    let layout = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"blank\"><p:cSld name=\"Blank\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>";
    let layout_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"../slideMasters/slideMaster1.xml\"/></Relationships>";
    let master = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sldMaster xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/><p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>";
    let master_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"../theme/theme1.xml\"/></Relationships>";
    let theme = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><a:theme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" name=\"Office\"><a:themeElements><a:clrScheme name=\"Office\"><a:dk1><a:sysClr val=\"windowText\" lastClr=\"000000\"/></a:dk1><a:lt1><a:sysClr val=\"window\" lastClr=\"FFFFFF\"/></a:lt1><a:dk2><a:srgbClr val=\"1F497D\"/></a:dk2><a:lt2><a:srgbClr val=\"EEECE1\"/></a:lt2><a:accent1><a:srgbClr val=\"4F81BD\"/></a:accent1><a:accent2><a:srgbClr val=\"C0504D\"/></a:accent2><a:accent3><a:srgbClr val=\"9BBB59\"/></a:accent3><a:accent4><a:srgbClr val=\"8064A2\"/></a:accent4><a:accent5><a:srgbClr val=\"4BACC6\"/></a:accent5><a:accent6><a:srgbClr val=\"F79646\"/></a:accent6><a:hlink><a:srgbClr val=\"0000FF\"/></a:hlink><a:folHlink><a:srgbClr val=\"800080\"/></a:folHlink></a:clrScheme><a:fontScheme name=\"Office\"><a:majorFont><a:latin typeface=\"Calibri\"/></a:majorFont><a:minorFont><a:latin typeface=\"Calibri\"/></a:minorFont></a:fontScheme><a:fmtScheme name=\"Office\"><a:fillStyleLst/><a:lnStyleLst/><a:effectStyleLst/><a:bgFillStyleLst/></a:fmtScheme></a:themeElements></a:theme>";
    entries.push(("[Content_Types].xml".into(), ct.into_bytes()));
    entries.push(("_rels/.rels".into(), root_rels.as_bytes().to_vec()));
    entries.push(("ppt/presentation.xml".into(), presentation.into_bytes()));
    entries.push((
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels.into_bytes(),
    ));
    entries.push((
        "ppt/slideLayouts/slideLayout1.xml".into(),
        layout.as_bytes().to_vec(),
    ));
    entries.push((
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels.as_bytes().to_vec(),
    ));
    entries.push((
        "ppt/slideMasters/slideMaster1.xml".into(),
        master.as_bytes().to_vec(),
    ));
    entries.push((
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels.as_bytes().to_vec(),
    ));
    entries.push(("ppt/theme/theme1.xml".into(), theme.as_bytes().to_vec()));
    zip_store(&entries)
}

/// Read a .pptx package back into a deck.
pub fn read_pptx(bytes: &[u8]) -> Option<Deck> {
    let entries = zip_read(bytes)?;
    let mut names: Vec<(usize, String)> = entries
        .keys()
        .filter(|k| k.starts_with("ppt/slides/slide") && k.ends_with(".xml"))
        .filter_map(|k| {
            let n = k
                .trim_start_matches("ppt/slides/slide")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .ok()?;
            Some((n, k.clone()))
        })
        .collect();
    names.sort_by_key(|(n, _)| *n);
    let mut slides = Vec::new();
    for (_, key) in names {
        let xml = String::from_utf8_lossy(&entries[&key]).to_string();
        let mut texts: Vec<String> = Vec::new();
        let mut rest = xml.as_str();
        while let Some(pos) = rest.find("<a:t>") {
            let after = &rest[pos + 5..];
            let end = after.find("</a:t>").unwrap_or(after.len());
            texts.push(xml_unescape(&after[..end]));
            rest = &after[end..];
        }
        let title = texts.first().cloned().unwrap_or_default();
        let bullets = texts.into_iter().skip(1).collect();
        slides.push(Slide { title, bullets });
    }
    Some(Deck { slides })
}
