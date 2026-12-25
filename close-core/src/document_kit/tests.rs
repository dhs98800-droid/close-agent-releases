use super::*;
use serde_json::json;

#[test]
fn zip_store_roundtrip() {
    let entries = vec![
        ("a.txt".to_string(), b"hello".to_vec()),
        ("dir/b.xml".to_string(), b"<x/>".to_vec()),
    ];
    let zip = zip_write_store(&entries);
    let read = zip_read_all(&zip).expect("zip parses");
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].0, "a.txt");
    assert_eq!(read[0].1, b"hello");
    assert_eq!(read[1].0, "dir/b.xml");
}

#[test]
fn docx_create_parse_and_convert_roundtrip() {
    let spec = json!({
        "title": "Quarterly Report",
        "blocks": [
            { "type": "heading", "level": 2, "text": "Summary" },
            { "type": "paragraph", "text": "Revenue grew 12%." },
            { "type": "bullet", "text": "EMEA strong" },
            { "type": "table", "rows": [["Region","Revenue"],["EMEA","100"],["APAC","80"]] }
        ]
    });
    let gen = create_document("docx", &spec).expect("create docx");
    assert!(gen.bytes.starts_with(b"PK\x03\x04"), "must be a real zip");
    let model = parse_model("report.docx", &gen.bytes).expect("parse docx");
    let Model::Doc(doc) = &model else {
        panic!("expected doc model")
    };
    assert_eq!(doc.title.as_deref(), Some("Quarterly Report"));
    assert!(doc
        .blocks
        .iter()
        .any(|b| matches!(b, DocBlock::Paragraph { text } if text.contains("Revenue grew"))));
    assert!(doc
        .blocks
        .iter()
        .any(|b| matches!(b, DocBlock::Table { rows } if rows.len() == 3)));
    let md = convert_model(&model, "md", None).expect("to md");
    let md_text = String::from_utf8(md.bytes).unwrap();
    assert!(md_text.contains("# Quarterly Report"), "{md_text}");
    assert!(md_text.contains("- EMEA strong"), "{md_text}");
    let html = convert_model(&model, "html", None).expect("to html");
    assert!(String::from_utf8(html.bytes).unwrap().contains("<table>"));
    let txt = convert_model(&model, "txt", None).expect("to txt");
    assert!(String::from_utf8(txt.bytes)
        .unwrap()
        .contains("Revenue grew 12%."));
}

#[test]
fn xlsx_create_parse_recalculate_and_convert() {
    let spec = json!({
        "sheets": [
            { "name": "Numbers", "rows": [
                ["Item", "Qty", "Price", "Total"],
                ["Apples", 3, 2.5, "=B2*C2"],
                ["Pears", 4, 1.5, "=B3*C3"],
                ["Sum", null, null, "=SUM(D2:D3)"]
            ]},
            { "name": "Flags", "rows": [["Status"], ["=IF(D4>10,1,0)"]] }
        ]
    });
    let gen = create_document("xlsx", &spec).expect("create xlsx");
    let model = parse_model("book.xlsx", &gen.bytes).expect("parse xlsx");
    let Model::Workbook(wb) = &model else {
        panic!("expected workbook")
    };
    assert_eq!(wb.sheets.len(), 2);
    let s = &wb.sheets[0];
    assert_eq!(s.display((0, 0)), "Item");
    assert_eq!(s.display((1, 1)), "3");
    // Recalculate: D2 = B2*C2 = 7.5, D3 = 6, D4 = 13.5
    let recalculated = recalculate_workbook(wb).expect("recalculate");
    let rs = &recalculated.sheets[0];
    assert_eq!(rs.display((1, 3)), "7.5");
    assert_eq!(rs.display((2, 3)), "6");
    assert_eq!(rs.display((3, 3)), "13.5");
    let bytes2 = xlsx_bytes(&recalculated);
    let model2 = parse_model("recalc.xlsx", &bytes2).expect("parse recalculated");
    let Model::Workbook(wb2) = &model2 else {
        panic!("expected workbook")
    };
    assert_eq!(wb2.sheets[0].display((3, 3)), "13.5");
    // CSV for one sheet requires sheet when multiple.
    let err = convert_model(&model, "csv", None).expect_err("sheet required");
    assert!(format!("{err}").contains("sheet is required"), "{err}");
    let csv = convert_model(&model, "csv", Some("Numbers")).expect("csv");
    let text = String::from_utf8(csv.bytes).unwrap();
    assert!(text.starts_with("Item,Qty,Price,Total"), "{text}");
    // Markdown and html.
    let md = convert_model(&model, "md", None).expect("md");
    assert!(String::from_utf8(md.bytes).unwrap().contains("## Numbers"));
    let html = convert_model(&model, "html", None).expect("html");
    assert!(String::from_utf8(html.bytes).unwrap().contains("<table>"));
}

#[test]
fn pptx_create_parse_and_convert() {
    let spec = json!({
        "slides": [
            { "title": "Intro", "bullets": ["First point", "Second point"] },
            { "title": "Plan", "bullets": ["Ship v1"] }
        ]
    });
    let gen = create_document("pptx", &spec).expect("create pptx");
    let model = parse_model("deck.pptx", &gen.bytes).expect("parse pptx");
    let Model::Deck(deck) = &model else {
        panic!("expected deck")
    };
    assert_eq!(deck.slides.len(), 2);
    assert_eq!(deck.slides[0].title.as_deref(), Some("Intro"));
    assert!(deck.slides[0].lines.contains(&"First point".to_string()));
    let md = convert_model(&model, "md", None).expect("md");
    let md_text = String::from_utf8(md.bytes).unwrap();
    assert!(
        md_text.contains("# Intro") && md_text.contains("- Second point"),
        "{md_text}"
    );
    let txt = convert_model(&model, "txt", None).expect("txt");
    assert!(String::from_utf8(txt.bytes)
        .unwrap()
        .contains("--- Slide 1 ---"));
}

#[test]
fn markdown_csv_and_pdf_paths_work() {
    let md = "# Title\n\nHello **world**\n\n- one\n- two\n";
    let model = parse_model("doc.md", md.as_bytes()).expect("parse md");
    let kind = convert_model(&model, "txt", None).expect("txt");
    let text = String::from_utf8(kind.bytes).unwrap();
    assert!(text.contains("Hello **world**"), "{text}");
    let pdf = convert_model(&model, "pdf", None).expect("pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-1.4"), "pdf magic");
    let extracted = document::extract_from_bytes("out.pdf", &pdf.bytes)
        .map(|e| e.text)
        .unwrap_or_default();
    assert!(
        extracted.contains("Title"),
        "pdf text extraction: {extracted:?}"
    );
    let csv_model = parse_model("data.csv", b"name,qty\napple,3\npear,4\n").expect("parse csv");
    let Model::Workbook(wb) = csv_model else {
        panic!("workbook")
    };
    assert_eq!(wb.sheets[0].display((1, 0)), "apple");
    assert_eq!(wb.sheets[0].display((1, 1)), "3");
}

#[test]
fn render_model_produces_png_pages_with_expected_selection() {
    let spec = json!({
        "title": "Render Me",
        "blocks": [
            { "type": "heading", "level": 1, "text": "Render Me" },
            { "type": "paragraph", "text": "Alpha beta gamma" }
        ]
    });
    let doc = parse_model("r.docx", &create_document("docx", &spec).unwrap().bytes).unwrap();
    let out = render_model(
        &doc,
        &RenderOptions {
            dpi: 144,
            ..Default::default()
        },
    )
    .expect("render doc");
    assert_eq!(out.renderer, "builtin");
    assert_eq!(out.images.len(), 1);
    let img = &out.images[0];
    assert!(
        img.bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "png magic"
    );
    let decoded = image::load_from_memory(&img.bytes).expect("png decodes");
    assert_eq!(decoded.width(), img.width);
    assert_eq!(decoded.height(), img.height);
    // Non-white pixel exists (the text was drawn).
    let non_white = decoded.to_rgba8().pixels().any(|p| p.0[0] < 128);
    assert!(non_white, "rendered page must contain glyph pixels");
    // Spreadsheet render with sheet + range.
    let xlsx = create_document("xlsx", &json!({"rows":[["A","B"],["1",2]]})).unwrap();
    let wb = parse_model("x.xlsx", &xlsx.bytes).unwrap();
    let out = render_model(
        &wb,
        &RenderOptions {
            sheet: Some("Sheet1".into()),
            range: Some("A1:B2".into()),
            dpi: 96,
            ..Default::default()
        },
    )
    .expect("render sheet");
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].sheet.as_deref(), Some("Sheet1"));
    assert_eq!(out.images[0].range.as_deref(), Some("A1:B2"));
    let err = render_model(
        &doc,
        &RenderOptions {
            pages: Some(vec![5]),
            dpi: 96,
            ..Default::default()
        },
    )
    .expect_err("out of range page");
    assert!(format!("{err}").contains("out of range"), "{err}");
    let err = render_model(
        &wb,
        &RenderOptions {
            range: Some("A1:B2".into()),
            dpi: 96,
            ..Default::default()
        },
    )
    .expect_err("range requires sheet");
    assert!(format!("{err}").contains("range requires sheet"), "{err}");
}

#[test]
fn zip_read_all_never_panics_on_short_malformed_or_reverse_eocd_scan_input() {
    // P1 regression (security audit C1): reverse EOCD scan used to read
    // bytes[i+1..i+3] without proving i+3 < len, so any >=8-byte input
    // ending in 'P' (and every 5..7-byte input) panicked.
    for input in [
        b"helloP".as_slice(),
        b"".as_slice(),
        b"PK".as_slice(),
        b"12345".as_slice(),
        b"123456".as_slice(),
        b"1234567".as_slice(),
        b"12345678".as_slice(),
        b"xxxxP".as_slice(),
        b"\x50\x4b\x05\x06".as_slice(),
    ] {
        let res = std::panic::catch_unwind(|| zip_read_all(input));
        assert!(res.is_ok(), "zip_read_all panicked for {input:?}");
        assert!(
            res.unwrap().is_none(),
            "malformed zip {input:?} must not parse"
        );
    }
    // EOCD present but central directory truncated: must return None, not panic.
    let mut bad = vec![0u8; 22];
    bad[0..4].copy_from_slice(b"PK\x05\x06");
    bad[10..12].copy_from_slice(&1u16.to_le_bytes());
    bad[16..20].copy_from_slice(&9999u32.to_le_bytes());
    let res = std::panic::catch_unwind(|| zip_read_all(&bad));
    assert!(res.is_ok(), "truncated central directory panicked");
    assert!(res.unwrap().is_none());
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
fn zip_read_all_rejects_decompression_bomb() {
    let bomb = deflate_bomb_zip("word/document.xml", MAX_ZIP_ENTRY_BYTES + 1024 * 1024);
    assert!(
        bomb.len() < 1024 * 1024,
        "compressed bomb should be tiny: {}",
        bomb.len()
    );
    let res = std::panic::catch_unwind(|| zip_read_all(&bomb));
    assert!(res.is_ok(), "zip bomb must not panic");
    assert!(
        res.unwrap().is_none(),
        "entry over MAX_ZIP_ENTRY_BYTES must be rejected"
    );
    // A normal small archive written by this module still round-trips.
    let ok = zip_write_store(&[("a.txt".into(), b"hello".to_vec())]);
    assert_eq!(zip_read_all(&ok).unwrap()[0].1, b"hello");
}

#[test]
fn formula_errors_do_not_panic() {
    let wb = Workbook {
        sheets: vec![Sheet {
            name: "S".into(),
            cells: BTreeMap::from([
                (
                    (0, 0),
                    Cell {
                        row: 0,
                        col: 0,
                        formula: Some("A2+1".into()),
                        value: CellValue::Empty,
                    },
                ),
                (
                    (1, 0),
                    Cell {
                        row: 1,
                        col: 0,
                        formula: Some("A1+1".into()),
                        value: CellValue::Empty,
                    },
                ),
            ]),
            max_row: 2,
            max_col: 1,
        }],
    };
    let out = recalculate_workbook(&wb).expect("recalc returns");
    let top = out.sheets[0].display((0, 0));
    assert!(top.starts_with("#ERR") || top.starts_with("#"), "{top}");
}
