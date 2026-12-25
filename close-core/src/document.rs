//! Document text extraction — turn user attachments (and arbitrary files) into
//! model-visible text without external services.
//!
//! Supported:
//!   * plain text / markup / source code / data (UTF-8, GBK fallback)
//!   * Office Open XML: `.docx` / `.xlsx` / `.pptx` (ZIP + DEFLATE + XML text)
//!   * `.pdf` (inflate content streams; extract `(...)Tj` / `[...]TJ` text)
//!   * `.rtf` (control-word stripping)
//!
//! The extractor never fails hard: unknown/binary formats return `None` and the
//! caller falls back to a path note. All output is size-capped.

use std::io::Read;
use std::path::Path;

/// Hard cap on extracted text (chars). Keeps a huge document from blowing up the
/// model context / the SQLite row.
pub const MAX_EXTRACT_CHARS: usize = 200_000;
/// Per-file byte cap for extraction (larger inputs are truncated/refused).
pub const MAX_EXTRACT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Extracted {
    /// Human-readable kind: "text" | "docx" | "xlsx" | "pptx" | "pdf" | "rtf".
    pub kind: &'static str,
    pub text: String,
    /// True when the text was cut at [`MAX_EXTRACT_CHARS`] / the byte cap.
    pub truncated: bool,
}

/// Extensions we treat as UTF-8/GBK text (read verbatim).
const TEXT_EXTS: &[&str] = &[
    "txt", "md", "markdown", "rst", "log", "csv", "tsv", "json", "jsonl", "ndjson",
    "xml", "yaml", "yml", "toml", "ini", "cfg", "conf", "env", "properties", "sql",
    "html", "htm", "css", "scss", "less", "svg", "tex",
    "rs", "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "java", "kt", "kts",
    "c", "h", "cpp", "hpp", "cc", "cxx", "cs", "go", "rb", "php", "swift", "scala",
    "lua", "pl", "pm", "r", "m", "mm", "dart", "ex", "exs", "erl", "hs", "clj",
    "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "vue", "svelte",
    "gradle", "cmake", "make", "mk", "dockerfile", "gitignore", "editorconfig",
    "diff", "patch", "rss", "atom", "graphql", "proto", "tf", "hcl",
];

/// Extensions handled by a structured extractor.
fn structured_kind(ext: &str) -> Option<&'static str> {
    match ext {
        "docx" => Some("docx"),
        "xlsx" | "xlsm" => Some("xlsx"),
        "pptx" => Some("pptx"),
        "pdf" => Some("pdf"),
        "rtf" => Some("rtf"),
        _ => None,
    }
}

/// Lower-cased extension of a file name or path ("" when none).
pub fn ext_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Best-effort MIME type from an extension (no bytes needed).
pub fn mime_from_ext(ext: &str) -> Option<String> {
    let m = match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        "txt" | "md" | "markdown" | "log" => "text/plain",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "json" | "jsonl" | "ndjson" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" | "xlsm" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "rtf" => "application/rtf",
        _ => return None,
    };
    Some(m.to_string())
}

/// Best-effort MIME from the file name, then from magic bytes.
pub fn mime_for(name: &str, bytes: &[u8]) -> Option<String> {
    if let Some(m) = mime_from_ext(&ext_of(name)) {
        return Some(m);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some("image/png".into());
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg".into());
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif".into());
    }
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp".into());
    }
    if bytes.starts_with(b"%PDF") {
        return Some("application/pdf".into());
    }
    None
}

/// True when we can extract text from this file name.
pub fn is_extractable(name: &str) -> bool {
    let ext = ext_of(name);
    structured_kind(&ext).is_some() || TEXT_EXTS.contains(&ext.as_str())
}

/// Extract text from a file on disk. Returns `None` for unsupported formats or
/// when the file cannot be read.
pub fn extract(path: &Path) -> Option<Extracted> {
    let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let bytes = std::fs::read(path).ok()?;
    extract_from_bytes(&name, &bytes)
}

/// Structured-only extraction: PDF / DOCX / XLSX / PPTX / RTF, never the plain
/// text path. Returns `None` for text-like or unknown files, so callers can run
/// their own text handling (line ranges, outline, …) without double-decoding.
pub fn extract_structured_bytes(filename: &str, bytes: &[u8]) -> Option<Extracted> {
    if bytes.is_empty() {
        return None;
    }
    let ext = ext_of(filename);
    if let Some(kind) = structured_kind(&ext) {
        if let Some(text) = extract_structured(kind, bytes) {
            return Some(finalize(kind, text));
        }
    }
    if let Some(kind) = sniff_kind(bytes) {
        if let Some(text) = extract_structured(kind, bytes) {
            return Some(finalize(kind, text));
        }
    }
    None
}

/// Extract text from in-memory bytes, dispatching on extension then magic bytes.
pub fn extract_from_bytes(filename: &str, bytes: &[u8]) -> Option<Extracted> {
    if bytes.is_empty() {
        return None;
    }
    let ext = ext_of(filename);
    // 1. Extension-driven structured formats.
    if let Some(kind) = structured_kind(&ext) {
        if let Some(text) = extract_structured(kind, bytes) {
            return Some(finalize(kind, text));
        }
        // fall through to magic sniffing (e.g. a .docx that is really a zip)
    }
    // 2. Magic-byte sniffing (a file with a wrong/missing extension).
    if let Some(kind) = sniff_kind(bytes) {
        if let Some(text) = extract_structured(kind, bytes) {
            return Some(finalize(kind, text));
        }
    }
    // 3. Text-like extensions → decode as text.
    if TEXT_EXTS.contains(&ext.as_str()) || looks_like_text(bytes) {
        let text = decode_text(bytes);
        return Some(finalize("text", text));
    }
    None
}

fn finalize(kind: &'static str, text: String) -> Extracted {
    let truncated = text.chars().count() > MAX_EXTRACT_CHARS;
    let text = if truncated {
        text.chars().take(MAX_EXTRACT_CHARS).collect()
    } else {
        text
    };
    Extracted { kind, text, truncated }
}

/// Magic-byte sniff → structured kind (for files whose extension lies).
fn sniff_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF") {
        return Some("pdf");
    }
    if bytes.starts_with(b"{\\rtf") {
        return Some("rtf");
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        // A zip — determine OOXML flavour from an entry name.
        let names = zip_entry_names(bytes);
        if names.iter().any(|n| n.starts_with("word/")) {
            return Some("docx");
        }
        if names.iter().any(|n| n.starts_with("xl/")) {
            return Some("xlsx");
        }
        if names.iter().any(|n| n.starts_with("ppt/")) {
            return Some("pptx");
        }
    }
    None
}

fn extract_structured(kind: &str, bytes: &[u8]) -> Option<String> {
    match kind {
        "docx" => extract_docx(bytes),
        "xlsx" => extract_xlsx(bytes),
        "pptx" => extract_pptx(bytes),
        "pdf" => extract_pdf(bytes),
        "rtf" => Some(strip_rtf(&decode_text(bytes))),
        _ => None,
    }
}

// ── plain text ────────────────────────────────────────────────────────────────

fn looks_like_text(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(4096)];
    if sample.contains(&0) {
        return false;
    }
    let printable = sample
        .iter()
        .filter(|&&b| b == 9 || b == 10 || b == 13 || (0x20..0x7f).contains(&b) || b >= 0x80)
        .count();
    printable * 100 / sample.len().max(1) > 90
}

pub fn decode_text(bytes: &[u8]) -> String {
    // Strip a UTF-8 BOM.
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // GBK fallback (very common for Chinese CSV/TXT/legacy docs).
            let (cow, _, _) = encoding_rs::GBK.decode(b);
            cow.into_owned()
        }
    }
}

// ── Office Open XML (ZIP) ─────────────────────────────────────────────────────

fn extract_docx(bytes: &[u8]) -> Option<String> {
    let entries = read_zip_entries(bytes, |n| {
        n == "word/document.xml" || n == "word/footnotes.xml" || n == "word/endnotes.xml"
    });
    if entries.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (name, data) in &entries {
        if name == "word/document.xml" {
            out.push_str(&xml_text(&decode_text(data)));
        } else {
            out.push('\n');
            out.push_str(&xml_text(&decode_text(data)));
        }
    }
    Some(out)
}

fn extract_pptx(bytes: &[u8]) -> Option<String> {
    let mut entries = read_zip_entries(bytes, |n| {
        n.starts_with("ppt/slides/slide") && n.ends_with(".xml")
    });
    if entries.is_empty() {
        return None;
    }
    // P2-47 same family as the xlsx sheets: slide10.xml must follow slide2.xml.
    entries.sort_by(|a, b| sheet_sort_key(&a.0).cmp(&sheet_sort_key(&b.0)));
    let mut out = String::new();
    for (i, (_name, data)) in entries.iter().enumerate() {
        out.push_str(&format!("\n--- Slide {} ---\n", i + 1));
        out.push_str(&xml_text(&decode_text(data)));
    }
    Some(out)
}

fn extract_xlsx(bytes: &[u8]) -> Option<String> {
    let shared = read_zip_entries(bytes, |n| n == "xl/sharedStrings.xml");
    let shared: Vec<String> = shared
        .iter()
        .flat_map(|(_, d)| xml_strings(&decode_text(d)))
        .collect();
    let mut sheets = read_zip_entries(bytes, |n| {
        n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml")
    });
    if sheets.is_empty() {
        return None;
    }
    // P2-47: worksheet entries are numbered, so sheet2.xml must come before
    // sheet10.xml. Plain lexicographic order put sheet10 (and sheet11, ...)
    // ahead of sheet2 — reordering the workbook's tabs.
    sheets.sort_by(|a, b| sheet_sort_key(&a.0).cmp(&sheet_sort_key(&b.0)));
    let mut out = String::new();
    for (name, data) in &sheets {
        out.push_str(&format!("\n--- {} ---\n", name.rsplit('/').next().unwrap_or("sheet")));
        out.push_str(&xlsx_sheet_text(&decode_text(data), &shared));
    }
    Some(out)
}

// ── XML text helpers ──────────────────────────────────────────────────────────

/// Extract human text from an OOXML part: keep text nodes, turn paragraph/row
/// boundaries into newlines, drop tags. Good enough for `<w:t>`, `<a:t>`, `<t>`.
fn xml_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 4);
    let mut in_tag = false;
    let mut tag = String::new();
    let mut last_was_block = false;
    for ch in xml.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                // Paragraph / row / line-break tags → newline.
                let t = tag.trim_start_matches('/');
                if t.starts_with("w:p")
                    || t.starts_with("a:p")
                    || t.starts_with("w:br")
                    || t.starts_with("w:tab")
                    || t.starts_with("a:br")
                {
                    if !last_was_block {
                        out.push('\n');
                        last_was_block = true;
                    }
                }
                tag.clear();
            } else {
                tag.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
        } else {
            out.push(ch);
            if !ch.is_whitespace() {
                last_was_block = false;
            }
        }
    }
    unescape_xml(&out).trim().to_string()
}

/// Extract one shared string per `<si>…</si>` item (sharedStrings.xml).
///
/// P1-29: counting every `<t>` produced one entry per rich-text RUN instead of
/// one per string, so any bold/colour run or phonetic hint (`<rPh>`) shifted
/// every later shared-string index and cells showed the wrong text. Each <si>
/// is now one entry; all its <t> runs are concatenated, and <rPh> phonetic
/// runs are ignored.
fn xml_strings(xml: &str) -> Vec<String> {
    fn strip_phonetic(s: &mut String) {
        loop {
            let Some(i) = s.find("<rPh") else { break };
            let Some(gt_rel) = s[i..].find('>') else { break };
            let self_closing = s[i..i + gt_rel].ends_with('/');
            let after = i + gt_rel + 1;
            let end = if self_closing {
                after
            } else {
                match s[after..].find("</rPh>") {
                    Some(e) => after + e + "</rPh>".len(),
                    None => s.len(),
                }
            };
            s.replace_range(i..end, "");
        }
    }
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(a) = rest.find("<si") {
        let after = &rest[a..];
        let Some(gt) = after.find('>') else { break };
        if after.as_bytes()[gt.saturating_sub(1)] == b'/' {
            // <si/> is an empty shared string and still consumes an index.
            out.push(String::new());
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(end) = content.find("</si>") else { break };
        let mut item = content[..end].to_string();
        strip_phonetic(&mut item);
        let mut text = String::new();
        let mut r = item.as_str();
        while let Some(t) = r.find("<t") {
            let ta = &r[t..];
            let Some(tgt) = ta.find('>') else { break };
            if ta.as_bytes()[tgt.saturating_sub(1)] == b'/' {
                r = &ta[tgt + 1..];
                continue;
            }
            let c = &ta[tgt + 1..];
            let Some(te) = c.find("</t>") else { break };
            text.push_str(&unescape_xml(&c[..te]));
            r = &c[te + 4..];
        }
        out.push(text);
        rest = &content[end + 5..];
    }
    out
}

/// Find the next real cell tag `<c …>` / `<c/>` in worksheet XML.
///
/// P1-28: a plain `find("<c")` also matched `<cols>` (column widths), so the
/// first "cell" was the <cols> element and the whole first row shifted.
fn find_cell_tag(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut pos = 0;
    while let Some(rel) = s[pos..].find("<c") {
        let abs = pos + rel;
        match bytes.get(abs + 2) {
            Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') => {
                return Some(abs)
            }
            _ => pos = abs + 2,
        }
    }
    None
}

/// Sort key for a worksheet entry: `xl/worksheets/sheet10.xml` -> (10, path).
/// Entries without a number sort after numbered ones, lexically.
fn sheet_sort_key(name: &str) -> (u64, String) {
    let file = name.rsplit('/').next().unwrap_or(name);
    let digits: String = file
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let n = digits.parse::<u64>().unwrap_or(u64::MAX);
    (n, name.to_string())
}

/// Best-effort cell text for an xlsx worksheet: shared-string indices (`t="s"`)
/// resolve through `shared`; inline/number cells are kept verbatim.
///
/// P2-47: every cell occupies its column (a self-closing `<c r="B1"/>` is an
/// empty cell and emits its tab like any other), and rows are separated by a
/// newline when their `</row>` closes. Before this an empty cell shifted every
/// later column left and the whole sheet came back as one tab-joined line.
fn xlsx_sheet_text(xml: &str, shared: &[String]) -> String {
    let mut rows: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut rest = xml;
    loop {
        let next_cell = find_cell_tag(rest);
        let upto = next_cell.unwrap_or(rest.len());
        // Close a row for every </row> that appears before the next cell.
        let mut scan = 0usize;
        while let Some(rel) = rest[..upto][scan..].find("</row>") {
            scan += rel + "</row>".len();
            rows.push(std::mem::take(&mut cur));
        }
        let Some(a) = next_cell else {
            if !cur.trim().is_empty() {
                rows.push(cur);
            }
            break;
        };
        rest = &rest[a..];
        let Some(gt) = rest.find('>') else { break };
        let open = &rest[..gt];
        let self_closing = open.ends_with('/');
        let is_shared = open.contains("t=\"s\"") || open.contains("t='s'");
        let is_inline = open.contains("t=\"inlineStr\"") || open.contains("t='inlineStr'");
        let content = &rest[gt + 1..];
        if self_closing {
            cur.push('\t');
            rest = content;
            continue;
        }
        let Some(vstart) = content.find("<v>") else {
            let end = content.find("</c>").map(|e| e + 4).unwrap_or(content.len());
            cur.push('\t');
            rest = &content[end..];
            continue;
        };
        let Some(vend_rel) = content[vstart + 3..].find("</v>") else { break };
        let vend = vstart + 3 + vend_rel;
        let raw = &content[vstart + 3..vend];
        let val = if is_shared {
            raw.trim().parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().unwrap_or_default()
        } else if is_inline {
            xml_text(raw)
        } else {
            raw.trim().to_string()
        };
        cur.push_str(&val);
        cur.push('\t');
        rest = &content[vend + 4..];
    }
    rows.iter()
        .map(|r| r.trim_end_matches('\t'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end_matches('\n')
        .to_string()
}

const ENTITIES: &[(&str, char)] = &[
    ("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&apos;", '\''),
    ("&#39;", '\''), ("&nbsp;", ' '),
];

fn unescape_xml(s: &str) -> String {
    let mut out = s.to_string();
    for (pat, rep) in ENTITIES {
        if out.contains(pat) {
            out = out.replace(pat, &rep.to_string());
        }
    }
    // Numeric entities &#NN; / &#xHH;
    if out.contains("&#") {
        out = replace_numeric_entities(&out);
    }
    out
}

fn replace_numeric_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let num = &after[..semi];
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            num.parse::<u32>().ok()
        };
        if let Some(c) = code.and_then(char::from_u32) {
            out.push(c);
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

// ── RTF ───────────────────────────────────────────────────────────────────────

fn strip_rtf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() / 2);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                // Control word: \word123[ space] ; control symbol: \x
                let mut word = String::new();
                while let Some(&n) = chars.peek() {
                    if n.is_ascii_alphabetic() {
                        word.push(n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if word.is_empty() {
                    // Escaped char or symbol.
                    if let Some(&n) = chars.peek() {
                        if n == '\'' {
                            chars.next();
                            let hex: String = chars.by_ref().take(2).collect();
                            if let Ok(b) = u8::from_str_radix(&hex, 16) {
                                out.push(b as char);
                            }
                        } else if n == '\\' || n == '{' || n == '}' {
                            out.push(n);
                            chars.next();
                        }
                    }
                } else if word == "par" || word == "line" {
                    out.push('\n');
                }
                // consume the optional trailing space / digits
                while let Some(&n) = chars.peek() {
                    if n.is_ascii_digit() {
                        chars.next();
                    } else if n == ' ' {
                        chars.next();
                        break;
                    } else {
                        break;
                    }
                }
            }
            '{' | '}' => {}
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

// ── PDF ───────────────────────────────────────────────────────────────────────

fn extract_pdf(bytes: &[u8]) -> Option<String> {
    // Walk each `stream … endstream`, inflate where possible, and pull text ops.
    let mut out = String::new();
    let mut i = 0usize;
    while let Some(s) = find(&bytes[i..], b"stream") {
        let s_abs = i + s + b"stream".len();
        // Skip a CR/LF right after the keyword.
        let mut start = s_abs;
        if start < bytes.len() && bytes[start] == b'\r' {
            start += 1;
        }
        if start < bytes.len() && bytes[start] == b'\n' {
            start += 1;
        }
        let Some(e) = find(&bytes[start..], b"endstream") else { break };
        let stream = &bytes[start..start + e];
        i = start + e + b"endstream".len();
        let decoded = inflate(stream).unwrap_or_else(|| stream.to_vec());
        let text = pdf_stream_text(&decode_latin1(&decoded));
        if !text.trim().is_empty() {
            out.push_str(&text);
            out.push('\n');
        }
    }
    // Uncompressed text can also sit outside streams.
    if out.trim().is_empty() {
        let t = pdf_stream_text(&decode_latin1(bytes));
        if !t.trim().is_empty() {
            out = t;
        }
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// Pull visible text from a decoded PDF content stream: handles `(text) Tj`,
/// `[(a) -10 (b)] TJ`, and `'` / `"` operators.
fn pdf_stream_text(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'(' => {
                let (text, next) = read_pdf_string(bytes, i);
                // Only keep it if a text-showing operator follows soon.
                let after = s[next..].trim_start();
                if after.starts_with("Tj")
                    || after.starts_with("TJ")
                    || after.starts_with('\'')
                    || after.starts_with('"')
                {
                    out.push_str(&text);
                }
                i = next;
            }
            b'T' if bytes.get(i + 1) == Some(&b'*') => {
                out.push('\n');
                i += 2;
            }
            b'T' if bytes.get(i + 1) == Some(&b'd') => {
                out.push('\n');
                i += 2;
            }
            _ => i += 1,
        }
    }
    out
}

fn read_pdf_string(bytes: &[u8], open: usize) -> (String, usize) {
    let mut out = String::new();
    let mut i = open + 1;
    let mut depth = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                let n = *bytes.get(i + 1).unwrap_or(&b'\\');
                let c = match n {
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'(' => '(',
                    b')' => ')',
                    b'\\' => '\\',
                    b'\n' => {
                        i += 2;
                        continue;
                    }
                    _ => n as char,
                };
                out.push(c);
                i += 2;
            }
            b'(' => {
                depth += 1;
                out.push('(');
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (out, i + 1);
                }
                out.push(')');
                i += 1;
            }
            _ => {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
    }
    (out, i)
}

// ── ZIP (OOXML) ───────────────────────────────────────────────────────────────

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Little-endian u16 at `o`, or 0 when the field is not there.
///
/// v3.0.6 (P1): these indexed the slice directly. A ZIP parser runs on
/// untrusted bytes, and a 1-3 byte file made `find_eocd` read `bytes[0..4]` and
/// PANIC -- a document that is merely malformed took the process down instead
/// of returning "not a document".
fn le16(b: &[u8], o: usize) -> usize {
    match (b.get(o), b.get(o + 1)) {
        (Some(a), Some(c)) => u16::from_le_bytes([*a, *c]) as usize,
        _ => 0,
    }
}
fn le32(b: &[u8], o: usize) -> usize {
    match (b.get(o), b.get(o + 1), b.get(o + 2), b.get(o + 3)) {
        (Some(a), Some(b2), Some(c), Some(d)) => {
            u32::from_le_bytes([*a, *b2, *c, *d]) as usize
        }
        _ => 0,
    }
}

/// Names of all entries in a ZIP archive (central directory). Used for sniffing.
fn zip_entry_names(bytes: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let Some(cd) = find_eocd(bytes) else { return names };
    let (mut p, count) = cd;
    for _ in 0..count {
        if p + 46 > bytes.len() || le32(bytes, p) != 0x0201_4b50 {
            break;
        }
        let fnlen = le16(bytes, p + 28);
        let extralen = le16(bytes, p + 30);
        let commentlen = le16(bytes, p + 32);
        let name_start = p + 46;
        if name_start + fnlen > bytes.len() {
            break;
        }
        names.push(decode_text(&bytes[name_start..name_start + fnlen]));
        p = name_start + fnlen + extralen + commentlen;
    }
    names
}

/// Return the (name, bytes) of every ZIP entry matching `want`, decompressed.
fn read_zip_entries(bytes: &[u8], want: impl Fn(&str) -> bool) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let Some((mut p, count)) = find_eocd(bytes) else { return out };
    for _ in 0..count {
        if p + 46 > bytes.len() || le32(bytes, p) != 0x0201_4b50 {
            break;
        }
        let method = le16(bytes, p + 10);
        let comp_size = le32(bytes, p + 20);
        let fnlen = le16(bytes, p + 28);
        let extralen = le16(bytes, p + 30);
        let commentlen = le16(bytes, p + 32);
        let local_off = le32(bytes, p + 42);
        let name_start = p + 46;
        if name_start + fnlen > bytes.len() {
            break;
        }
        let name = decode_text(&bytes[name_start..name_start + fnlen]);
        if want(&name) {
            if let Some(data) = read_local_entry(bytes, local_off, comp_size, method) {
                out.push((name, data));
            }
        }
        p = name_start + fnlen + extralen + commentlen;
    }
    out
}

fn find_eocd(bytes: &[u8]) -> Option<(usize, usize)> {
    // v3.0.6 (P1): the end-of-central-directory record is 22 bytes; a shorter
    // file cannot hold one, and the backward scan used to start at 0 and index
    // four bytes of a one-byte slice.
    if bytes.len() < 22 {
        return None;
    }
    // EOCD signature 0x06054b50, search backwards (comment may follow).
    let min = bytes.len().saturating_sub(66_000);
    let mut i = bytes.len() - 22;
    loop {
        if le32(bytes, i) == 0x0605_4b50 {
            let count = le16(bytes, i + 10);
            let cd_off = le32(bytes, i + 16);
            return Some((cd_off, count));
        }
        if i == min {
            return None;
        }
        i -= 1;
    }
}

fn read_local_entry(bytes: &[u8], off: usize, comp_size: usize, method: usize) -> Option<Vec<u8>> {
    if off + 30 > bytes.len() || le32(bytes, off) != 0x0403_4b50 {
        return None;
    }
    let fnlen = le16(bytes, off + 26);
    let extralen = le16(bytes, off + 28);
    let data_start = off + 30 + fnlen + extralen;
    let data_end = (data_start.saturating_add(comp_size)).min(bytes.len());
    // v3.0.6 (P1): a malformed local header can claim a file name longer than
    // the archive, which put data_start PAST the end -- the slice then panicked
    // ("range start index out of range"). The entry is simply unreadable.
    let raw = bytes.get(data_start..data_end)?;
    match method {
        0 => Some(raw.to_vec()),
        8 => inflate(raw),
        _ => None,
    }
}

/// Inflate a raw DEFLATE stream (as used inside ZIP entries and PDF flate
/// streams). Tolerant: returns `None` on failure.
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::read::DeflateDecoder;
    let mut out = Vec::new();
    let mut dec = DeflateDecoder::new(data);
    if dec.read_to_end(&mut out).is_ok() && !out.is_empty() {
        Some(out)
    } else {
        // Some streams are zlib-wrapped.
        let mut z = Vec::new();
        if flate2::read::ZlibDecoder::new(data).read_to_end(&mut z).is_ok() && !z.is_empty() {
            Some(z)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_text_and_detects_extractable() {
        let e = extract_from_bytes("notes.md", b"# Title\nhello world").unwrap();
        assert_eq!(e.kind, "text");
        assert!(e.text.contains("hello world"));
        assert!(is_extractable("a.csv"));
        assert!(is_extractable("main.rs"));
        assert!(!is_extractable("photo.png"));
        assert!(!is_extractable("archive.zip"));
    }

    #[test]
    fn gbk_text_falls_back() {
        // A CJK sample encoded in GBK.
        let gbk = [0xD6, 0xD0, 0xCE, 0xC4];
        let e = extract_from_bytes("legacy.csv", &gbk).unwrap();
        assert_eq!(e.text, "\u{4e2d}\u{6587}");
    }

    #[test]
    fn xml_text_keeps_text_and_paragraphs() {
        let x = "<w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p><w:r><w:t>World &amp; more</w:t></w:r></w:p>";
        let t = xml_text(x);
        assert!(t.contains("Hello"));
        assert!(t.contains("World & more"));
        assert!(t.contains('\n'));
    }

    #[test]
    fn sniff_rejects_binary_png() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 1, 2, 3];
        assert!(extract_from_bytes("x.bin", &png).is_none());
    }

    /// Build a minimal single-entry STORE zip (no CRC check needed by our reader).
    fn zip_store(name: &str, data: &[u8]) -> Vec<u8> {
        let n = name.as_bytes();
        let mut out = Vec::new();
        let u32b = |v: u32| v.to_le_bytes();
        let u16b = |v: u16| v.to_le_bytes();
        out.extend_from_slice(&u32b(0x0403_4b50));
        out.extend_from_slice(&u16b(20));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0)); // store
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u32b(0)); // crc
        out.extend_from_slice(&u32b(data.len() as u32));
        out.extend_from_slice(&u32b(data.len() as u32));
        out.extend_from_slice(&u16b(n.len() as u16));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(n);
        out.extend_from_slice(data);
        let cd_start = out.len();
        out.extend_from_slice(&u32b(0x0201_4b50));
        out.extend_from_slice(&u16b(20));
        out.extend_from_slice(&u16b(20));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u32b(0));
        out.extend_from_slice(&u32b(data.len() as u32));
        out.extend_from_slice(&u32b(data.len() as u32));
        out.extend_from_slice(&u16b(n.len() as u16));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u32b(0));
        out.extend_from_slice(&u32b(0)); // local offset
        out.extend_from_slice(n);
        let cd_end = out.len();
        out.extend_from_slice(&u32b(0x0605_4b50));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(0));
        out.extend_from_slice(&u16b(1));
        out.extend_from_slice(&u16b(1));
        out.extend_from_slice(&u32b((cd_end - cd_start) as u32));
        out.extend_from_slice(&u32b(cd_start as u32));
        out.extend_from_slice(&u16b(0));
        out
    }


    // ---- v3.0.6 P1: malformed archives must not panic ---------------------

    /// A 1-3 byte "docx" used to panic inside find_eocd (it indexed four bytes
    /// of a one-byte slice). A malformed document is not a crash.
    #[test]
    fn a_tiny_file_is_not_a_zip_and_does_not_panic() {
        for bytes in [vec![0u8], vec![0x50, 0x4b], vec![0x50, 0x4b, 0x03]] {
            // Whatever it decides, it must decide: no panic, and never "docx".
            if let Some(e) = extract_from_bytes("tiny.docx", &bytes) {
                assert_ne!(e.kind, "docx", "three bytes are not a docx: {e:?}");
            }
            assert!(zip_entry_names(&bytes).is_empty());
        }
    }

    /// A local header that claims a file name longer than the archive used to
    /// slice with start > end and panic.
    #[test]
    fn a_lying_local_header_is_rejected_not_a_panic() {
        let mut bytes = vec![0u8; 200];
        // Local header at 0, with fnlen = 200 (far past the end).
        put32(&mut bytes, 0, 0x0403_4b50);
        put16(&mut bytes, 26, 200);
        put16(&mut bytes, 28, 0);
        // Central directory at 100, one entry named "a" whose local offset is 0.
        put32(&mut bytes, 100, 0x0201_4b50);
        put16(&mut bytes, 110, 0); // method: stored
        put32(&mut bytes, 120, 8); // compressed size
        put16(&mut bytes, 128, 1); // fnlen
        put16(&mut bytes, 130, 0); // extralen
        put16(&mut bytes, 132, 0); // commentlen
        put32(&mut bytes, 142, 0); // local header offset
        bytes[146] = b'a';
        // End of central directory at 178.
        put32(&mut bytes, 178, 0x0605_4b50);
        put16(&mut bytes, 188, 1); // entries on this disk
        put16(&mut bytes, 190, 1); // total entries
        put32(&mut bytes, 194, 100); // central directory offset

        assert_eq!(zip_entry_names(&bytes), vec!["a".to_string()]);
        let entries = read_zip_entries(&bytes, |_| true);
        assert!(
            entries.is_empty(),
            "the entry is unreadable, not a crash: {entries:?}"
        );
    }

    fn put16(b: &mut [u8], o: usize, v: u16) {
        b[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[test]
    fn docx_zip_extracts_text() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Hello DOCX</w:t></w:r></w:p><w:p><w:r><w:t>Second &amp; line</w:t></w:r></w:p></w:body></w:document>"#;
        let zip = zip_store("word/document.xml", xml.as_bytes());
        let e = extract_from_bytes("report.docx", &zip).unwrap();
        assert_eq!(e.kind, "docx");
        assert!(e.text.contains("Hello DOCX"), "{}", e.text);
        assert!(e.text.contains("Second & line"), "{}", e.text);
        assert!(e.text.contains('\n'));
    }

    #[test]
    fn docx_without_extension_is_sniffed() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Sniffed</w:t></w:r></w:p></w:body></w:document>"#;
        let zip = zip_store("word/document.xml", xml.as_bytes());
        let e = extract_from_bytes("mystery.bin", &zip).unwrap();
        assert_eq!(e.kind, "docx");
        assert!(e.text.contains("Sniffed"));
    }

    #[test]
    fn pdf_extracts_text() {
        let pdf = b"%PDF-1.4\n1 0 obj<<>>endobj\nstream\nBT (Hello PDF) Tj ET\nendstream\ntrailer<<>>\n%%EOF\n";
        let e = extract_from_bytes("doc.pdf", pdf).unwrap();
        assert_eq!(e.kind, "pdf");
        assert!(e.text.contains("Hello PDF"), "{}", e.text);
    }

    #[test]
    fn rtf_strips_control_words() {
        let rtf = r"{\rtf1\ansi Hello \b world\b0.\par Second line}";
        let t = strip_rtf(rtf);
        assert!(t.contains("Hello"));
        assert!(t.contains("world"));
        assert!(t.contains("Second line"));
        assert!(!t.contains("rtf1"));
    }
}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;

    #[test]
    fn p1_28_cols_tag_does_not_steal_the_first_cell() {
        let xml = r#"<worksheet><cols><col min="1" max="2" width="20"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
        let shared = vec!["Alpha".to_string(), "Beta".to_string()];
        let text = xlsx_sheet_text(xml, &shared);
        assert_eq!(text, "Alpha\tBeta", "the <cols> element must not be parsed as a cell: {text:?}");
    }

    #[test]
    fn p1_29_rich_text_shared_strings_keep_one_index_per_si() {
        let xml = r#"<sst><si><t>First</t></si><si><r><t>Rich</t></r><r><t>Text</t></r></si><si><t>Third</t></si><si><rPh sb="0" eb="1"><t>phon</t></rPh><t>Fourth</t></si></sst>"#;
        let strings = xml_strings(xml);
        assert_eq!(
            strings,
            vec!["First".to_string(), "RichText".to_string(), "Third".to_string(), "Fourth".to_string()],
            "one shared string per <si>, runs concatenated, phonetic runs ignored"
        );
        let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1" t="s"><v>2</v></c><c r="C1" t="s"><v>3</v></c></row></sheetData></worksheet>"#;
        assert_eq!(xlsx_sheet_text(sheet, &strings), "RichText\tThird\tFourth");
    }
}


#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-47: a self-closing empty cell was skipped without a tab (columns
    /// shifted left) and row ends produced no separator.
    #[test]
    fn p2_47_empty_cells_keep_columns_and_rows_are_separated() {
        let xml = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"/><c r="C1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="s"><v>2</v></c></row></sheetData></worksheet>"#;
        let shared = vec!["Alpha".to_string(), "Gamma".to_string(), "Delta".to_string()];
        let text = xlsx_sheet_text(xml, &shared);
        assert_eq!(
            text, "Alpha\t\tGamma\nDelta",
            "the empty B1 must keep its column and row 2 starts on a new line: {text:?}"
        );
    }

    /// P2-47: sheet entries were sorted lexicographically, so sheet10 came
    /// before sheet2 and the workbook tabs were reordered.
    #[test]
    fn p2_47_sheets_sort_numerically() {
        fn zip_files(files: &[(&str, &[u8])]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut central = Vec::new();
            for (name, data) in files {
                let offset = out.len() as u32;
                let n = name.as_bytes();
                let u32b = |v: u32| v.to_le_bytes();
                let u16b = |v: u16| v.to_le_bytes();
                out.extend_from_slice(&u32b(0x0403_4b50));
                out.extend_from_slice(&u16b(20));
                out.extend_from_slice(&u16b(0));
                out.extend_from_slice(&u16b(0));
                out.extend_from_slice(&u16b(0));
                out.extend_from_slice(&u16b(0));
                out.extend_from_slice(&u32b(0));
                out.extend_from_slice(&u32b(data.len() as u32));
                out.extend_from_slice(&u32b(data.len() as u32));
                out.extend_from_slice(&u16b(n.len() as u16));
                out.extend_from_slice(&u16b(0));
                out.extend_from_slice(n);
                out.extend_from_slice(data);

                central.extend_from_slice(&u32b(0x0201_4b50));
                central.extend_from_slice(&u16b(20));
                central.extend_from_slice(&u16b(20));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u32b(0));
                central.extend_from_slice(&u32b(data.len() as u32));
                central.extend_from_slice(&u32b(data.len() as u32));
                central.extend_from_slice(&u16b(n.len() as u16));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u16b(0));
                central.extend_from_slice(&u32b(0));
                central.extend_from_slice(&u32b(offset));
                central.extend_from_slice(n);
            }
            let cd_off = out.len() as u32;
            let cd_size = central.len() as u32;
            out.extend_from_slice(&central);
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(files.len() as u16).to_le_bytes());
            out.extend_from_slice(&(files.len() as u16).to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }
        let shared = r#"<sst><si><t>Two</t></si><si><t>Ten</t></si></sst>"#.as_bytes();
        let sheet2 = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>"#.as_bytes();
        let sheet10 = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c></row></sheetData></worksheet>"#.as_bytes();
        // Deliberately list sheet10 first in the archive.
        let zip = zip_files(&[
            ("xl/sharedStrings.xml", shared),
            ("xl/worksheets/sheet10.xml", sheet10),
            ("xl/worksheets/sheet2.xml", sheet2),
        ]);
        let text = extract_xlsx(&zip).expect("xlsx extracted");
        let pos2 = text.find("--- sheet2.xml ---").expect("sheet2 present");
        let pos10 = text.find("--- sheet10.xml ---").expect("sheet10 present");
        assert!(pos2 < pos10, "sheet2 must come before sheet10:\n{text}");
        assert!(text.contains("--- sheet2.xml ---\nTwo"), "{text}");
        assert!(text.contains("--- sheet10.xml ---\nTen"), "{text}");

        // P2-47 same family: pptx slides were sorted lexicographically the
        // same way, so slide10 came before slide2.
        let slide2 = r#"<sld><t>SlideTwo</t></sld>"#.as_bytes();
        let slide10 = r#"<sld><t>SlideTen</t></sld>"#.as_bytes();
        let pptx = zip_files(&[
            ("ppt/slides/slide10.xml", slide10),
            ("ppt/slides/slide2.xml", slide2),
        ]);
        let slides = extract_pptx(&pptx).expect("pptx extracted");
        let p2 = slides.find("SlideTwo").expect("slide2 text");
        let p10 = slides.find("SlideTen").expect("slide10 text");
        assert!(p2 < p10, "slide2 must come before slide10:\n{slides}");
        assert!(slides.contains("--- Slide 1 ---\nSlideTwo"), "{slides}");
    }
}
