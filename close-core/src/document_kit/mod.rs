//! Document kit — read, create, convert, render and recalculate Office/common
//! documents without external services.
//!
//! Supported natively (pure Rust + flate2, platform neutral):
//!   * DOCX / XLSX / PPTX: structured read, generation (real OOXML ZIPs),
//!     conversion to text/markdown/html/csv, rendering to PNG previews,
//!     XLSX formula recalculation;
//!   * MD / TXT / HTML / CSV / JSON: read, create, convert;
//!   * PDF: text extraction via crate::document, simple text PDF generation,
//!     page rendering fallback from extracted text.
//! Local Office binaries (soffice / pdftoppm) are probed at runtime when the
//! caller explicitly selects that renderer or a legacy binary format
//! (doc/xls/ppt/odt/ods/odp) needs conversion; absence yields a typed
//! OFFICE_UNAVAILABLE error instead of a fake success.

use crate::document;

use serde_json::Value;

use std::collections::BTreeMap;

use std::io::Read;

use std::path::{Path, PathBuf};

/// Typed document-kit failures, mirroring reference OFFICE_TOOL_ERROR_CODES.
#[derive(Debug, Clone)]
pub struct KitError {
    pub code: &'static str,
    pub message: String,
}

pub const ERR_UNAVAILABLE: &str = "OFFICE_UNAVAILABLE";

pub const ERR_INVALID_REQUEST: &str = "OFFICE_INVALID_REQUEST";

pub const ERR_UNSUPPORTED_FORMAT: &str = "OFFICE_UNSUPPORTED_FORMAT";

pub const ERR_INVALID_DOCUMENT: &str = "OFFICE_INVALID_DOCUMENT";

pub const ERR_INPUT_TOO_LARGE: &str = "OFFICE_INPUT_TOO_LARGE";

pub const ERR_OUTPUT_TOO_LARGE: &str = "OFFICE_OUTPUT_TOO_LARGE";

pub const ERR_CONVERSION_FAILED: &str = "OFFICE_CONVERSION_FAILED";

pub const ERR_TIMEOUT: &str = "OFFICE_TIMEOUT";

/// Maximum input bytes for document operations (64 MiB, same as extraction).
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;

/// Hard ceiling for one decompressed ZIP entry (64 MiB): a few-KB DEFLATE
/// stream can otherwise expand to gigabytes and exhaust memory.
pub const MAX_ZIP_ENTRY_BYTES: usize = 64 * 1024 * 1024;

/// Hard ceiling for the sum of all decompressed entries in one archive.
pub const MAX_ZIP_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Default render DPI and bounds (reference defaults).
pub const DEFAULT_DPI: u32 = 144;

pub const MIN_DPI: u32 = 24;

pub const MAX_DPI: u32 = 600;

pub const MAX_RENDER_IMAGES: usize = 20;

/// Document family selected by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Text,
    Spreadsheet,
    Presentation,
    Pdf,
}

// ── Document model ──────────────────────────────────────────────────────────

/// One logical block of a text document.
#[derive(Debug, Clone, PartialEq)]
pub enum DocBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Bullet { text: String },
    Table { rows: Vec<Vec<String>> },
}

#[derive(Debug, Clone, Default)]
pub struct ParsedDoc {
    pub title: Option<String>,
    pub blocks: Vec<DocBlock>,
}

/// One spreadsheet cell.
#[derive(Debug, Clone, PartialEq)]
pub enum CellValue {
    Empty,
    Str(String),
    Num(f64),
    Bool(bool),
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub row: usize,
    pub col: usize,
    pub formula: Option<String>,
    pub value: CellValue,
}

#[derive(Debug, Clone, Default)]
pub struct Sheet {
    pub name: String,
    pub cells: BTreeMap<(usize, usize), Cell>,
    pub max_row: usize,
    pub max_col: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Workbook {
    pub sheets: Vec<Sheet>,
}

#[derive(Debug, Clone, Default)]
pub struct Slide {
    pub title: Option<String>,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Deck {
    pub slides: Vec<Slide>,
}

/// Parsed representation of any supported input.
#[derive(Debug, Clone)]
pub enum Model {
    Doc(ParsedDoc),
    Workbook(Workbook),
    Deck(Deck),
    Text(String),
}

struct ParsedSheetXml {
    cells: BTreeMap<(usize, usize), Cell>,
    max_row: usize,
    max_col: usize,
}

static OUT_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

// ── Generators (real OOXML packages) ────────────────────────────────────────

/// Result of a create / convert / recalculate operation.
#[derive(Debug, Clone)]
pub struct Generated {
    pub bytes: Vec<u8>,
    pub page_count: Option<usize>,
    pub missing_fonts: Vec<String>,
}

// ── Rendering (built-in PNG preview + optional LibreOffice/poppler) ─────────

#[derive(Debug, Clone, Default)]
pub struct RenderOptions {
    pub pages: Option<Vec<usize>>,
    pub sheet: Option<String>,
    pub range: Option<String>,
    pub dpi: u32,
    pub renderer: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RenderedImage {
    pub label: String,
    pub page: Option<usize>,
    pub sheet: Option<String>,
    pub range: Option<String>,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct RenderOutput {
    pub renderer: String,
    pub page_count: usize,
    pub dpi: u32,
    pub images: Vec<RenderedImage>,
    pub missing_fonts: Vec<String>,
}

#[derive(Debug, Clone)]
struct PageSpec {
    label: String,
    page: Option<usize>,
    sheet: Option<String>,
    range: Option<String>,
    lines: Vec<String>,
}

// ── Formula recalculation ───────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Eval {
    Num(f64),
    Str(String),
    Bool(bool),
    Empty,
    Range(Vec<Eval>),
}

struct EvalCtx<'a> {
    wb: &'a Workbook,
    cache: std::collections::HashMap<(usize, usize, usize), CellValue>,
    visiting: std::collections::HashSet<(usize, usize, usize)>,
}

struct FormulaParser {
    chars: Vec<char>,
    pos: usize,
    sheet: usize,
}

mod formula;
mod generate;
mod model;
mod parse;
mod render;
mod zip;

use formula::arg1;
use formula::eval_cell;
use formula::eval_function;
use formula::flatten_args;
use formula::format_ref;
use formula::parse_cell_ref;
pub use formula::recalculate_workbook;
use generate::blocks_from_spec;
use generate::cells_from_rows;
pub use generate::convert_model;
pub use generate::create_document;
use generate::csv_escape;
use generate::deck_from_spec;
pub use generate::deck_to_html;
pub use generate::deck_to_markdown;
pub use generate::deck_to_text;
pub use generate::doc_to_html;
pub use generate::doc_to_markdown;
pub use generate::doc_to_text;
pub use generate::docx_bytes;
use generate::docx_paragraph_xml;
use generate::json_rows_one;
pub use generate::model_to_html;
pub use generate::model_to_markdown;
pub use generate::model_to_text;
pub use generate::pptx_bytes;
use generate::pptx_text_shape;
pub use generate::sheet_grid;
pub use generate::sheet_to_csv;
pub use generate::simple_pdf_bytes;
use generate::workbook_from_spec;
pub use generate::workbook_to_csv;
pub use generate::workbook_to_html;
pub use generate::workbook_to_markdown;
pub use generate::wrap_line;
pub use generate::xlsx_bytes;
pub use model::ext_of;
pub use model::family_of_ext;
pub use model::format_number;
pub use model::is_text_format;
pub use parse::col_from_ref;
pub use parse::col_letters;
use parse::collect_at_text;
use parse::collect_wt_text;
pub use parse::find_pdftoppm;
pub use parse::find_soffice;
pub use parse::html_to_text;
use parse::legacy_target_ext;
pub use parse::parse_csv;
use parse::parse_doc_table;
pub use parse::parse_docx_bytes;
pub use parse::parse_markdown;
pub use parse::parse_model;
pub use parse::parse_pptx_bytes;
use parse::parse_sheet_xml;
pub use parse::parse_xlsx_bytes;
use parse::shared_strings;
use parse::sheet_file_from_rels;
pub use parse::soffice_convert_bytes;
use parse::which;
use render::collect_pngs;
use render::doc_render_lines;
use render::draw_char;
use render::glyph_columns;
use render::image_dimensions;
use render::page_specs_for;
use render::parse_a1_range;
use render::render_lines_to_png;
pub use render::render_model;
pub use render::render_pdf_with_poppler;
pub use render::render_with_libreoffice;
use render::sheet_page_spec;
use render::workbook_pages;
pub use zip::attr;
use zip::content_types;
use zip::crc32;
use zip::find_tag_boundary;
pub use zip::output_dir;
use zip::rels_xml;
pub use zip::unique_counter;
pub use zip::xml_escape;
pub use zip::xml_text_of;
pub use zip::xml_unescape;
use zip::zip_entry;
pub use zip::zip_read_all;
pub use zip::zip_write_store;

#[cfg(test)]
mod tests;
