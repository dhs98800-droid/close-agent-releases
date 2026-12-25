use super::*;

impl KitError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for KitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for KitError {}

impl Family {
    pub fn as_str(self) -> &'static str {
        match self {
            Family::Text => "text",
            Family::Spreadsheet => "spreadsheet",
            Family::Presentation => "presentation",
            Family::Pdf => "pdf",
        }
    }
}

/// Family from a file extension (doc/docx/odt, xls/xlsx/ods, ppt/pptx/odp, pdf).
pub fn family_of_ext(ext: &str) -> Option<Family> {
    match ext.to_ascii_lowercase().as_str() {
        "doc" | "docx" | "odt" => Some(Family::Text),
        "xls" | "xlsx" | "ods" => Some(Family::Spreadsheet),
        "ppt" | "pptx" | "odp" => Some(Family::Presentation),
        "pdf" => Some(Family::Pdf),
        _ => None,
    }
}

/// Extension of a path/name, lowercased, without the dot.
pub fn ext_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Text-ish formats the kit also reads/creates/converts between.
pub fn is_text_format(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "html" | "htm" | "csv" | "json"
    )
}

impl Sheet {
    pub fn set(&mut self, row: usize, col: usize, cell: Cell) {
        self.max_row = self.max_row.max(row);
        self.max_col = self.max_col.max(col);
        self.cells.insert((row, col), cell);
    }
    pub fn get(&self, row: usize, col: usize) -> Option<&Cell> {
        self.cells.get(&(row, col))
    }
    pub fn display(&self, (row, col): (usize, usize)) -> String {
        match self.get(row, col) {
            Some(c) => match &c.value {
                CellValue::Empty => c.formula.clone().unwrap_or_default(),
                CellValue::Str(s) => s.clone(),
                CellValue::Num(n) => format_number(*n),
                CellValue::Bool(b) => {
                    if *b {
                        "TRUE".into()
                    } else {
                        "FALSE".into()
                    }
                }
            },
            None => String::new(),
        }
    }
}

pub fn format_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

impl Workbook {
    pub fn sheet(&self, name: Option<&str>) -> Result<&Sheet, KitError> {
        match name {
            Some(n) => self.sheets.iter().find(|s| s.name == n).ok_or_else(|| {
                KitError::new(
                    ERR_INVALID_REQUEST,
                    format!(
                        "unknown worksheet {n:?}; sheets: {}",
                        self.sheets
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            }),
            None => self
                .sheets
                .first()
                .ok_or_else(|| KitError::new(ERR_INVALID_DOCUMENT, "workbook has no worksheets")),
        }
    }
}

impl Model {
    pub fn family(&self) -> Family {
        match self {
            Model::Doc(_) => Family::Text,
            Model::Workbook(_) => Family::Spreadsheet,
            Model::Deck(_) => Family::Presentation,
            Model::Text(_) => Family::Text,
        }
    }
}
