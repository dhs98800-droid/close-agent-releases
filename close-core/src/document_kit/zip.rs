use super::*;

// ── ZIP helpers (STORE write / STORE+DEFLATE read) ──────────────────────────

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[i as usize] = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Read all entries of a ZIP archive (method 0 STORE or 8 DEFLATE).
pub fn zip_read_all(bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    // Locate EOCD (signature 0x06054b50) scanning backwards up to 64 KiB comment.
    // Every candidate index is proven to have four readable bytes before any
    // indexing (P1: the old loop read bytes[i+1..=i+3] out of bounds for short
    // inputs and for any >=8-byte input ending in 'P').
    let min = bytes.len().saturating_sub(65_557);
    let mut eocd = None;
    if bytes.len() >= 4 {
        let mut i = bytes.len() - 4;
        loop {
            if bytes.get(i..i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]) {
                eocd = Some(i);
                break;
            }
            if i == min {
                break;
            }
            i -= 1;
        }
    }
    let eocd = eocd?;
    let rd16 = |o: usize| -> Option<u16> {
        Some(u16::from_le_bytes([*bytes.get(o)?, *bytes.get(o + 1)?]))
    };
    let rd32 = |o: usize| -> Option<u32> {
        Some(u32::from_le_bytes([
            *bytes.get(o)?,
            *bytes.get(o + 1)?,
            *bytes.get(o + 2)?,
            *bytes.get(o + 3)?,
        ]))
    };
    let count = rd16(eocd + 10)? as usize;
    let mut off = rd32(eocd + 16)? as usize;
    let mut total_out = 0usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        if off.checked_add(46)? > bytes.len() || rd32(off)? != 0x0201_4b50 {
            return None;
        }
        let method = rd16(off + 10)?;
        let comp_size = rd32(off + 20)? as usize;
        let name_len = rd16(off + 28)? as usize;
        let extra_len = rd16(off + 30)? as usize;
        let comment_len = rd16(off + 32)? as usize;
        let local_off = rd32(off + 42)? as usize;
        let name_start = off.checked_add(46)?;
        let name_end = name_start.checked_add(name_len)?;
        let name = String::from_utf8_lossy(bytes.get(name_start..name_end)?).to_string();
        if local_off.checked_add(30)? > bytes.len() || rd32(local_off)? != 0x0403_4b50 {
            return None;
        }
        let l_name = rd16(local_off + 26)? as usize;
        let l_extra = rd16(local_off + 28)? as usize;
        let data_start = local_off
            .checked_add(30)?
            .checked_add(l_name)?
            .checked_add(l_extra)?;
        let data_end = data_start.checked_add(comp_size)?;
        let comp = bytes.get(data_start..data_end)?;
        let remaining_total = MAX_ZIP_TOTAL_BYTES.checked_sub(total_out)?;
        let cap = MAX_ZIP_ENTRY_BYTES.min(remaining_total);
        let data = match method {
            0 => {
                if comp.len() > cap {
                    return None;
                }
                comp.to_vec()
            }
            8 => {
                // Bounded inflate (P2-6): read at most cap+1 bytes so an
                // oversized stream is detected instead of exhausting memory.
                let mut decoder = flate2::read::DeflateDecoder::new(comp);
                let mut entry = Vec::new();
                decoder
                    .by_ref()
                    .take(cap as u64 + 1)
                    .read_to_end(&mut entry)
                    .ok()?;
                if entry.len() > cap {
                    return None;
                }
                entry
            }
            _ => return None,
        };
        total_out = total_out.checked_add(data.len())?;
        out.push((name, data));
        off = off
            .checked_add(46)?
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
    }
    Some(out)
}

/// Write a STORE-method ZIP archive (valid OOXML/ODF package, no compressor).
pub fn zip_write_store(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let dos_time: u16 = 0;
    let dos_date: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method STORE
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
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
        central.extend_from_slice(&dos_time.to_le_bytes());
        central.extend_from_slice(&dos_date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let central_off = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// ── XML helpers ─────────────────────────────────────────────────────────────

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn xml_unescape(s: &str) -> String {
    let mut out = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    if out.contains("&#") {
        let mut replaced = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find("&#") {
            replaced.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            if let Some(semi) = after.find(';') {
                let num = &after[..semi];
                let code = if let Some(h) = num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    num.parse::<u32>().ok()
                };
                if let Some(c) = code.and_then(char::from_u32) {
                    replaced.push(c);
                }
                rest = &after[semi + 1..];
            } else {
                replaced.push_str(&rest[i..]);
                rest = "";
                break;
            }
        }
        replaced.push_str(rest);
        out = replaced;
    }
    out
}

/// Extract attribute value from a tag head such as r="A1" t="s".
pub fn attr(tag: &str, key: &str) -> Option<String> {
    let patterns = [format!("{key}=\""), format!("{key}='")];
    for pat in &patterns {
        if let Some(pos) = tag.find(pat) {
            let quote = if pat.ends_with('"') { '"' } else { '\'' };
            let rest = &tag[pos + pat.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(xml_unescape(&rest[..end]));
            }
        }
    }
    None
}

// ── Parsers ─────────────────────────────────────────────────────────────────

pub(super) fn zip_entry<'a>(entries: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, d)| d.as_slice())
}

pub(super) fn find_tag_boundary(xml: &str, start: usize, tag: &str) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut pos = start;
    while let Some(rel) = xml[pos..].find(tag) {
        let abs = pos + rel;
        let next = bytes.get(abs + tag.len()).copied();
        if matches!(
            next,
            Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
        ) {
            return Some(abs);
        }
        pos = abs + tag.len();
    }
    None
}

/// Persistent output store for generated/converted/rendered files.
pub fn output_dir() -> PathBuf {
    let dir = crate::journal::data_root().join("document-output");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn unique_counter() -> u64 {
    OUT_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn content_types(overrides: &[(&str, &str)]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n<Default Extension=\"xml\" ContentType=\"application/xml\"/>\n",
    );
    for (part, ctype) in overrides {
        out.push_str(&format!(
            "<Override PartName=\"/{part}\" ContentType=\"{ctype}\"/>\n"
        ));
    }
    out.push_str("</Types>");
    out
}

pub(super) fn rels_xml(items: &[(&str, &str, &str)]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n",
    );
    for (id, kind, target) in items {
        out.push_str(&format!(
            "<Relationship Id=\"{id}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}\" Target=\"{target}\"/>\n"
        ));
    }
    out.push_str("</Relationships>");
    out
}

pub fn xml_text_of(fragment: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in fragment.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    xml_unescape(&out)
}
