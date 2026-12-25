use super::*;

fn doc() -> TextDoc {
    TextDoc::from_plain(
        "# Title\n\nHello office world.\n\n- first\n- second\n\n```\ncode line\n```\n",
    )
}

#[test]
fn zip_round_trips_stored_entries_and_crc() {
    let data = zip_store(&[
        ("a.txt".into(), b"hello".to_vec()),
        ("dir/b.bin".into(), vec![1, 2, 3]),
    ]);
    assert!(data.starts_with(b"PK\x03\x04"));
    let entries = zip_read(&data).unwrap();
    assert_eq!(entries.get("a.txt").unwrap(), b"hello");
    assert_eq!(entries.get("dir/b.bin").unwrap(), &vec![1, 2, 3]);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn docx_writes_valid_parts_and_reads_back() {
    let bytes = write_docx(&doc());
    let entries = zip_read(&bytes).unwrap();
    assert!(entries.contains_key("word/document.xml"));
    assert!(entries.contains_key("[Content_Types].xml"));
    let xml = String::from_utf8(entries["word/document.xml"].clone()).unwrap();
    assert!(xml.contains("Title"));
    assert!(xml.contains("Hello office world."));
    let parsed = read_docx(&bytes).unwrap();
    let text = parsed.plain_text();
    assert!(text.contains("Title"), "{text}");
    assert!(text.contains("- first"), "{text}");
    // Round trip through document::extract_from_bytes too.
    let extracted = crate::document::extract_from_bytes("out.docx", &bytes).unwrap();
    assert!(
        extracted.text.contains("Hello office world."),
        "{}",
        extracted.text
    );
}

#[test]
fn xlsx_writes_reads_and_csv_round_trip() {
    let wb = Workbook {
        sheets: vec![Sheet {
            name: "Data".into(),
            rows: vec![
                vec!["name".into(), "qty".into(), "note".into()],
                vec!["apple".into(), "12".into(), "red, sweet".into()],
                vec!["banana".into(), "3.5".into(), "\"quoted\"".into()],
            ],
        }],
    };
    let bytes = write_xlsx(&wb);
    let back = read_xlsx(&bytes).unwrap();
    assert_eq!(back.sheets[0].name, "Data");
    assert_eq!(back.sheets[0].rows, wb.sheets[0].rows);
    let csv = to_csv(&back.sheets[0].rows);
    assert!(csv.contains("\"red, sweet\""));
    let reparsed = parse_csv(&csv, ',');
    assert_eq!(reparsed, wb.sheets[0].rows);
    let md = to_markdown_table(&wb.sheets[0].rows);
    assert!(md.starts_with("| name | qty | note |"));
}

#[test]
fn pptx_and_odp_write_and_read_back() {
    let deck = Deck {
        slides: vec![
            Slide {
                title: "One".into(),
                bullets: vec!["a".into(), "b".into()],
            },
            Slide {
                title: "Two".into(),
                bullets: vec![],
            },
        ],
    };
    let pptx = write_pptx(&deck);
    let entries = zip_read(&pptx).unwrap();
    assert!(entries.contains_key("ppt/presentation.xml"));
    assert!(entries.contains_key("ppt/slides/slide2.xml"));
    let back = read_pptx(&pptx).unwrap();
    assert_eq!(back.slides.len(), 2);
    assert_eq!(back.slides[0].title, "One");
    assert_eq!(back.slides[0].bullets, vec!["a", "b"]);

    let odp = write_odp(&deck);
    let back = read_odp(&odp).unwrap();
    assert_eq!(back.slides.len(), 2);
    assert_eq!(back.slides[1].title, "Two");
}

#[test]
fn odt_and_ods_round_trip() {
    let odt = write_odt(&doc());
    let entries = zip_read(&odt).unwrap();
    assert_eq!(
        entries["mimetype"],
        b"application/vnd.oasis.opendocument.text"
    );
    let back = read_odt(&odt).unwrap();
    assert!(back.plain_text().contains("Hello office world."));
    let wb = Workbook {
        sheets: vec![Sheet {
            name: "S".into(),
            rows: vec![vec!["a".into(), "b".into()]],
        }],
    };
    let ods = write_ods(&wb);
    let back = read_ods(&ods).unwrap();
    assert_eq!(back.sheets[0].name, "S");
    assert_eq!(
        back.sheets[0].rows,
        vec![vec!["a".to_string(), "b".to_string()]]
    );
}

#[test]
fn pdf_contains_text_and_pages() {
    let pdf = write_pdf("Hello PDF\nLine two");
    assert!(pdf.starts_with(b"%PDF-1.4"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("Hello PDF"));
    assert!(text.contains("startxref"));
    let big: String = (1..=130)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let pdf = write_pdf(&big);
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/Count 3"), "130 lines at 55/page = 3 pages");
    assert!(text.contains("/Type /Catalog"));
}

#[test]
fn convert_validates_family_and_round_trips_markdown_docx_pdf() {
    let md = b"# Report\n\nBody text here.\n";
    let (txt, info) = convert_bytes("report.md", md, "txt").unwrap();
    assert_eq!(info.format, "txt");
    assert!(String::from_utf8(txt).unwrap().contains("Report"));
    let (docx, _) = convert_bytes("report.md", md, "docx").unwrap();
    let (back, _) = convert_bytes("out.docx", &docx, "txt").unwrap();
    assert!(String::from_utf8(back).unwrap().contains("Body text here."));
    let (pdf, info) = convert_bytes("report.md", md, "pdf").unwrap();
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert_eq!(info.page_count, 1);
    let (odt, _) = convert_bytes("report.md", md, "odt").unwrap();
    let (txt2, _) = convert_bytes("out.odt", &odt, "txt").unwrap();
    assert!(String::from_utf8(txt2).unwrap().contains("Report"));

    // Unsupported pairs name the accepted outputs.
    let err = convert_bytes("a.xlsx", &write_xlsx(&Workbook::default()), "docx").unwrap_err();
    assert!(err.message.contains("xlsx"), "{}", err.message);
    let err = convert_bytes("a.pdf", b"%PDF", "txt").unwrap_err();
    assert_eq!(err.code, "unsupported-format");
    let err = convert_bytes("a.txt", b"x", "bogus").unwrap_err();
    assert_eq!(err.code, "unsupported-format");
}

#[test]
fn csv_xlsx_ods_and_recalculate_round_trip() {
    let csv = b"name,qty\napple,2\nbanana,5\n";
    let (xlsx, _) = convert_bytes("data.csv", csv, "xlsx").unwrap();
    let (back_csv, _) = convert_bytes("data.xlsx", &xlsx, "csv").unwrap();
    assert_eq!(
        String::from_utf8(back_csv).unwrap(),
        "name,qty\napple,2\nbanana,5"
    );
    let (ods, _) = convert_bytes("data.csv", csv, "ods").unwrap();
    let (back_csv, _) = convert_bytes("data.ods", &ods, "csv").unwrap();
    assert_eq!(
        String::from_utf8(back_csv).unwrap(),
        "name,qty\napple,2\nbanana,5"
    );
    let (recal, info) = recalculate_bytes("data.xlsx", &xlsx, "xlsx").unwrap();
    assert_eq!(info.format, "xlsx");
    let (back_csv, _) = convert_bytes("recal.xlsx", &recal, "csv").unwrap();
    assert!(String::from_utf8(back_csv).unwrap().contains("banana,5"));
    assert!(recalculate_bytes("data.txt", b"x", "xlsx").is_err());
    assert!(recalculate_bytes("data.xlsx", &xlsx, "ods").is_ok());
    assert!(recalculate_bytes("data.xlsx", &xlsx, "pdf").is_err());
}

#[test]
fn render_args_follow_reference_rules_and_preview_pages() {
    let xlsx = write_xlsx(&Workbook {
        sheets: vec![Sheet {
            name: "Data".into(),
            rows: vec![vec!["a".into(), "b".into()], vec!["1".into(), "2".into()]],
        }],
    });
    let ok = RenderArgs {
        input: "b.xlsx".into(),
        sheet: Some("Data".into()),
        range: Some("A1:B2".into()),
        dpi: Some(144),
        ..Default::default()
    };
    let res = render_document("b.xlsx", &xlsx, &ok).unwrap();
    assert_eq!(res.renderer, "close-preview");
    assert_eq!(res.pages.len(), 1);
    assert!(res.pages[0].text.contains("a,b"));
    assert!(res.pages[0].html.contains("<td>1</td>"));

    let pages_on_sheet = RenderArgs {
        input: "b.xlsx".into(),
        pages: Some(vec![1]),
        ..Default::default()
    };
    assert!(validate_render_args(&pages_on_sheet).is_err());
    let range_no_sheet = RenderArgs {
        input: "b.xlsx".into(),
        range: Some("A1:B2".into()),
        ..Default::default()
    };
    assert!(validate_render_args(&range_no_sheet).is_err());
    let bad_dpi = RenderArgs {
        input: "b.xlsx".into(),
        dpi: Some(10),
        ..Default::default()
    };
    assert!(validate_render_args(&bad_dpi).is_err());
    let poppler_non_pdf = RenderArgs {
        input: "b.xlsx".into(),
        renderer: Some("poppler".into()),
        ..Default::default()
    };
    assert!(validate_render_args(&poppler_non_pdf).is_err());
    let missing_sheet = RenderArgs {
        input: "b.xlsx".into(),
        sheet: Some("Nope".into()),
        ..Default::default()
    };
    assert!(render_document("b.xlsx", &xlsx, &missing_sheet).is_err());
    let doc_args = RenderArgs {
        input: "d.docx".into(),
        pages: Some(vec![1]),
        ..Default::default()
    };
    let docx = write_docx(&doc());
    let res = render_document("d.docx", &docx, &doc_args).unwrap();
    assert_eq!(res.pages[0].page, Some(1));
    assert!(res.pages[0].html.contains("Title"));
    let mut dup_pages = doc_args.clone();
    dup_pages.pages = Some(vec![1, 1]);
    assert!(validate_render_args(&dup_pages).is_err());
    let mut beyond = doc_args.clone();
    beyond.pages = Some(vec![99]);
    assert!(render_document("d.docx", &docx, &beyond).is_err());
    let ext_renderer = RenderArgs {
        input: "d.docx".into(),
        renderer: Some("libreoffice".into()),
        ..Default::default()
    };
    assert_eq!(
        render_document("d.docx", &docx, &ext_renderer)
            .unwrap_err()
            .code,
        "unavailable"
    );
}

#[test]
fn zip_read_rejects_malicious_name_len_without_panicking() {
    // P1 regression (security audit C2): a central-directory record whose
    // name_len is 0xFFFF in a 60-byte buffer used to index past the end
    // of the slice when reading the entry name.
    let mut z = vec![0u8; 60];
    z[0..4].copy_from_slice(b"PK\x01\x02");
    z[28..30].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let eocd_at = 38usize;
    z[eocd_at..eocd_at + 4].copy_from_slice(b"PK\x05\x06");
    z[eocd_at + 10..eocd_at + 12].copy_from_slice(&1u16.to_le_bytes());
    z[eocd_at + 16..eocd_at + 20].copy_from_slice(&0u32.to_le_bytes());
    let res = std::panic::catch_unwind(|| zip_read(&z));
    assert!(res.is_ok(), "malicious central directory name_len panicked");
    let parsed = res.unwrap();
    assert!(
        parsed.as_ref().map(|m| m.is_empty()).unwrap_or(true),
        "malformed zip must not yield entries"
    );

    // Other truncated / lying-length shapes must also be rejected cleanly.
    for len in [0usize, 1, 4, 21, 22, 23, 45, 59] {
        let input = vec![0x41u8; len];
        let res = std::panic::catch_unwind(|| zip_read(&input));
        assert!(res.is_ok(), "zip_read panicked on {len} zero bytes");
    }
}

fn deflate_bomb_zip(name: &str, plain_bytes: usize) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    let chunk = vec![0u8; 1024 * 1024];
    let mut left = plain_bytes;
    while left > 0 {
        let n = left.min(chunk.len());
        enc.write_all(&chunk[..n]).unwrap();
        left -= n;
    }
    let comp = enc.finish().unwrap();
    let nb = name.as_bytes();
    let mut out = Vec::new();
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(plain_bytes as u32).to_le_bytes());
    out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(nb);
    out.extend_from_slice(&comp);
    let central_off = out.len() as u32;
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(plain_bytes as u32).to_le_bytes());
    out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(nb);
    let central_size = out.len() as u32 - central_off;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn zip_read_rejects_decompression_bomb() {
    let bomb = deflate_bomb_zip("word/document.xml", MAX_ZIP_ENTRY_BYTES + 1024 * 1024);
    assert!(
        bomb.len() < 1024 * 1024,
        "compressed bomb should be tiny: {}",
        bomb.len()
    );
    let res = std::panic::catch_unwind(|| zip_read(&bomb));
    assert!(res.is_ok(), "zip bomb must not panic");
    assert!(
        res.unwrap().is_none(),
        "entry over MAX_ZIP_ENTRY_BYTES must be rejected"
    );
    let ok = zip_store(&[("a.txt".into(), b"hello".to_vec())]);
    assert_eq!(zip_read(&ok).unwrap()["a.txt"], b"hello");
}

#[test]
fn extension_and_family_helpers() {
    assert_eq!(extension_of("a/b/Report.DOCX"), "docx");
    assert_eq!(extension_of("noext"), "");
    assert_eq!(family_of_extension("xlsx"), Some(Family::Spreadsheet));
    assert_eq!(family_of_extension("PDF"), Some(Family::Pdf));
    assert_eq!(family_of_extension("exe"), None);
    assert!(conversion_outputs(Family::Text).contains(&"docx"));
    assert!(conversion_outputs(Family::Pdf).is_empty());
}
