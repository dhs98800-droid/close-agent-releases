//! Office documents: create, extract, convert, render-preview and recalculate.
//!
//! Parity target: Agent Runtime packages/skill/skill-office (bundled office
//! skill), packages/document/tool-document (formats.ts family/output rules and
//! argument validation) and packages/document/office-kit (convert / render /
//! recalculate operations).
//!
//! The implementation is self-contained and platform-neutral: OOXML packages
//! (docx, xlsx, pptx) and OpenDocument packages (odt, ods, odp) are written as
//! STORED ZIP archives with valid XML parts, PDF 1.4 is written directly, and
//! text extraction reads the same packages back. No external converter is
//! required; when LibreOffice or Poppler is installed an optional external
//! backend is still reported as unavailable through the preview renderer.

use std::collections::BTreeMap;

use std::io::Write;

use std::path::Path;

use serde::{Deserialize, Serialize};

use serde_json::{json, Value};

/// Document family selected by the input extension (mirrors formats.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Text,
    Spreadsheet,
    Presentation,
    Pdf,
}

/// Output formats accepted by convert/recalculate (mirrors OUTPUT_FORMATS).
pub const OUTPUT_FORMATS: [&str; 9] = [
    "pdf", "docx", "odt", "txt", "xlsx", "ods", "csv", "pptx", "odp",
];

/// Output formats accepted by recalculate.
pub const RECALCULATION_FORMATS: [&str; 2] = ["xlsx", "ods"];

/// Structured Office error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficeError {
    pub code: String,
    pub message: String,
}

/// Hard ceiling for one decompressed ZIP entry (64 MiB, P2-6).
pub const MAX_ZIP_ENTRY_BYTES: usize = 64 * 1024 * 1024;

/// Hard ceiling for all decompressed entries in one archive (64 MiB, P2-6).
pub const MAX_ZIP_TOTAL_BYTES: usize = 64 * 1024 * 1024;

// ------------------------------ Models --------------------------------------

/// A simple block in a text document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(u8, String),
    Paragraph(String),
    Bullet(String),
    Code(String),
}

/// A parsed text document model.
#[derive(Debug, Clone, Default)]
pub struct TextDoc {
    pub title: String,
    pub blocks: Vec<Block>,
}

/// One worksheet with string cells (numbers stay strings for round-trip).
#[derive(Debug, Clone, Default)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct Workbook {
    pub sheets: Vec<Sheet>,
}

/// One slide.
#[derive(Debug, Clone, Default)]
pub struct Slide {
    pub title: String,
    pub bullets: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Deck {
    pub slides: Vec<Slide>,
}

/// Normalized input document.
#[derive(Debug, Clone)]
pub enum ReadDocument {
    Text(TextDoc),
    Workbook(Workbook),
    Presentation(Deck),
}

/// Result of one conversion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Converted {
    pub format: String,
    pub bytes: usize,
    pub page_count: usize,
}

// ------------------------------- Render -------------------------------------

/// Arguments for document_render (mirrors formats.ts OfficeRenderArgs).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RenderArgs {
    pub input: String,
    #[serde(default)]
    pub pages: Option<Vec<usize>>,
    #[serde(default)]
    pub sheet: Option<String>,
    #[serde(default)]
    pub range: Option<String>,
    #[serde(default)]
    pub dpi: Option<u32>,
    #[serde(default)]
    pub renderer: Option<String>,
}

/// One rendered preview page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    pub html: String,
    pub text: String,
}

/// Result of render.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderResult {
    pub renderer: String,
    pub page_count: usize,
    pub pages: Vec<RenderedPage>,
    pub missing_fonts: Vec<String>,
}

mod convert;
mod odf;
mod ooxml;

use convert::apply_range;
pub use convert::convert_bytes;
use convert::csv_to_workbook;
pub use convert::recalculate_bytes;
pub use convert::render_document;
pub use convert::save_converted;
use convert::table_html;
use convert::text_to_deck;
pub use convert::validate_render_args;
use odf::csv_escape;
use odf::odf_package;
pub use odf::parse_csv;
use odf::pdf_escape;
pub use odf::read_family;
pub use odf::read_odp;
pub use odf::read_ods;
pub use odf::read_odt;
use odf::text_from_extracted;
pub use odf::to_csv;
pub use odf::to_markdown_table;
pub use odf::write_odp;
pub use odf::write_ods;
pub use odf::write_odt;
pub use odf::write_pdf;
use ooxml::attr_value;
use ooxml::col_name;
pub use ooxml::conversion_outputs;
use ooxml::crc32;
pub use ooxml::extension_of;
pub use ooxml::family_of_extension;
use ooxml::now_iso;
use ooxml::parse_sheet_xml;
pub use ooxml::read_docx;
pub use ooxml::read_pptx;
pub use ooxml::read_xlsx;
use ooxml::strip_tags;
pub use ooxml::write_docx;
pub use ooxml::write_pptx;
pub use ooxml::write_xlsx;
use ooxml::xml_escape;
use ooxml::xml_unescape;
pub use ooxml::zip_read;
pub use ooxml::zip_store;
use ooxml::zip_u16;
use ooxml::zip_u32;

#[cfg(test)]
mod tests;
