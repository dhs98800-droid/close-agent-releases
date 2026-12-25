use super::*;

impl Eval {
    pub(super) fn scalar(self) -> Eval {
        match self {
            Eval::Range(mut values) => values.drain(..).next().unwrap_or(Eval::Empty),
            other => other,
        }
    }
    pub(super) fn to_num(&self) -> f64 {
        match self {
            Eval::Num(n) => *n,
            Eval::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Eval::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0),
            Eval::Empty => 0.0,
            Eval::Range(_) => 0.0,
        }
    }
    pub(super) fn to_str(&self) -> String {
        match self {
            Eval::Num(n) => format_number(*n),
            Eval::Bool(b) => {
                if *b {
                    "TRUE".into()
                } else {
                    "FALSE".into()
                }
            }
            Eval::Str(s) => s.clone(),
            Eval::Empty => String::new(),
            Eval::Range(_) => String::new(),
        }
    }
    pub(super) fn to_bool(&self) -> bool {
        match self {
            Eval::Num(n) => *n != 0.0,
            Eval::Bool(b) => *b,
            Eval::Str(s) => !s.is_empty(),
            Eval::Empty => false,
            Eval::Range(_) => false,
        }
    }
    pub(super) fn from_cell(v: CellValue) -> Eval {
        match v {
            CellValue::Num(n) => Eval::Num(n),
            CellValue::Str(s) => Eval::Str(s),
            CellValue::Bool(b) => Eval::Bool(b),
            CellValue::Empty => Eval::Empty,
        }
    }
    pub(super) fn to_cell(&self) -> CellValue {
        match self {
            Eval::Num(n) => CellValue::Num(*n),
            Eval::Str(s) => CellValue::Str(s.clone()),
            Eval::Bool(b) => CellValue::Bool(*b),
            Eval::Empty => CellValue::Empty,
            Eval::Range(_) => CellValue::Empty,
        }
    }
}

pub(super) fn parse_cell_ref(s: &str) -> Option<(usize, usize)> {
    let s = s.trim().trim_start_matches('$');
    let letters: String = s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let digits: String = s.chars().skip(letters.len()).collect();
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let col = col_from_ref(&letters)?;
    let row: usize = digits.parse::<usize>().ok()?;
    if row == 0 {
        return None;
    }
    Some((row - 1, col))
}

pub(super) fn eval_cell(
    ctx: &mut EvalCtx,
    sheet: usize,
    row: usize,
    col: usize,
) -> Result<CellValue, String> {
    let key = (sheet, row, col);
    if let Some(v) = ctx.cache.get(&key) {
        return Ok(v.clone());
    }
    let Some(cell) = ctx.wb.sheets.get(sheet).and_then(|s| s.get(row, col)) else {
        return Ok(CellValue::Empty);
    };
    let Some(formula) = &cell.formula else {
        return Ok(cell.value.clone());
    };
    if !ctx.visiting.insert(key) {
        return Err(format!("circular reference at {}", format_ref(row, col)));
    }
    let mut parser = FormulaParser {
        chars: formula.chars().collect(),
        pos: 0,
        sheet,
    };
    let result = parser.parse_expr(ctx).map(|v| v.scalar().to_cell());
    ctx.visiting.remove(&key);
    let value = result?;
    ctx.cache.insert(key, value.clone());
    Ok(value)
}

pub(super) fn format_ref(row: usize, col: usize) -> String {
    format!("{}{}", col_letters(col), row + 1)
}

impl FormulaParser {
    pub(super) fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    pub(super) fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    pub(super) fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += 1;
        }
    }
    pub(super) fn parse_expr(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        self.parse_compare(ctx)
    }
    pub(super) fn parse_compare(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        let mut left = self.parse_concat(ctx)?;
        loop {
            self.skip_ws();
            let op = if self.chars[self.pos..].starts_with(&['<', '=']) {
                self.pos += 2;
                "<="
            } else if self.chars[self.pos..].starts_with(&['>', '=']) {
                self.pos += 2;
                ">="
            } else if self.chars[self.pos..].starts_with(&['<', '>']) {
                self.pos += 2;
                "<>"
            } else {
                match self.peek() {
                    Some('=') => {
                        self.pos += 1;
                        "="
                    }
                    Some('<') => {
                        self.pos += 1;
                        "<"
                    }
                    Some('>') => {
                        self.pos += 1;
                        ">"
                    }
                    _ => break,
                }
            };
            let right = self.parse_concat(ctx)?;
            let a = left.scalar();
            let b = right.scalar();
            let ord = match (&a, &b) {
                (Eval::Num(x), Eval::Num(y)) => {
                    x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
                }
                _ => a.to_str().cmp(&b.to_str()),
            };
            left = Eval::Bool(match op {
                "=" => ord == std::cmp::Ordering::Equal,
                "<>" => ord != std::cmp::Ordering::Equal,
                "<" => ord == std::cmp::Ordering::Less,
                "<=" => ord != std::cmp::Ordering::Greater,
                ">" => ord == std::cmp::Ordering::Greater,
                ">=" => ord != std::cmp::Ordering::Less,
                _ => false,
            });
        }
        Ok(left)
    }
    pub(super) fn parse_concat(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        let mut left = self.parse_add(ctx)?;
        loop {
            self.skip_ws();
            if self.peek() == Some('&') {
                self.pos += 1;
                let right = self.parse_add(ctx)?;
                left = Eval::Str(format!("{}{}", left.to_str(), right.to_str()));
            } else {
                break;
            }
        }
        Ok(left)
    }
    pub(super) fn parse_add(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        let mut left = self.parse_mul(ctx)?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    let right = self.parse_mul(ctx)?;
                    left = Eval::Num(left.to_num() + right.to_num());
                }
                Some('-') => {
                    self.pos += 1;
                    let right = self.parse_mul(ctx)?;
                    left = Eval::Num(left.to_num() - right.to_num());
                }
                _ => break,
            }
        }
        Ok(left)
    }
    pub(super) fn parse_mul(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        let mut left = self.parse_pow(ctx)?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    let right = self.parse_pow(ctx)?;
                    left = Eval::Num(left.to_num() * right.to_num());
                }
                Some('/') => {
                    self.pos += 1;
                    let right = self.parse_pow(ctx)?;
                    let denom = right.to_num();
                    if denom == 0.0 {
                        return Err("#DIV/0!".to_string());
                    }
                    left = Eval::Num(left.to_num() / denom);
                }
                _ => break,
            }
        }
        Ok(left)
    }
    pub(super) fn parse_pow(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        let base = self.parse_unary(ctx)?;
        self.skip_ws();
        if self.peek() == Some('^') {
            self.pos += 1;
            let exp = self.parse_pow(ctx)?;
            return Ok(Eval::Num(base.to_num().powf(exp.to_num())));
        }
        Ok(base)
    }
    pub(super) fn parse_unary(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        self.skip_ws();
        match self.peek() {
            Some('-') => {
                self.pos += 1;
                let v = self.parse_unary(ctx)?;
                Ok(Eval::Num(-v.to_num()))
            }
            Some('+') => {
                self.pos += 1;
                self.parse_unary(ctx)
            }
            _ => self.parse_primary(ctx),
        }
    }
    pub(super) fn read_ident(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$' {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        s
    }
    pub(super) fn parse_primary(&mut self, ctx: &mut EvalCtx) -> Result<Eval, String> {
        self.skip_ws();
        let Some(c) = self.peek() else {
            return Err("unexpected end of formula".to_string());
        };
        if c == '(' {
            self.pos += 1;
            let v = self.parse_expr(ctx)?;
            self.skip_ws();
            if self.peek() != Some(')') {
                return Err("missing closing parenthesis".to_string());
            }
            self.pos += 1;
            return Ok(v);
        }
        if c == '"' {
            self.pos += 1;
            let mut s = String::new();
            while let Some(ch) = self.bump() {
                if ch == '"' {
                    if self.peek() == Some('"') {
                        s.push('"');
                        self.pos += 1;
                    } else {
                        return Ok(Eval::Str(s));
                    }
                } else {
                    s.push(ch);
                }
            }
            return Err("unterminated string literal".to_string());
        }
        if c.is_ascii_digit() || c == '.' {
            let mut num = String::new();
            let mut seen_exp = false;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() || ch == '.' {
                    num.push(ch);
                    self.pos += 1;
                } else if (ch == 'e' || ch == 'E') && !seen_exp {
                    seen_exp = true;
                    num.push(ch);
                    self.pos += 1;
                    if matches!(self.peek(), Some('+') | Some('-')) {
                        num.push(self.bump().unwrap());
                    }
                } else {
                    break;
                }
            }
            let n = num
                .parse::<f64>()
                .map_err(|_| format!("invalid number {num:?}"))?;
            return Ok(Eval::Num(n));
        }
        if c == '$' || c.is_ascii_alphabetic() || c == '_' {
            let ident = self.read_ident();
            self.skip_ws();
            if self.peek() == Some('(') {
                self.pos += 1;
                let mut args = Vec::new();
                self.skip_ws();
                if self.peek() == Some(')') {
                    self.pos += 1;
                } else {
                    loop {
                        let arg = self.parse_expr(ctx)?;
                        args.push(arg);
                        self.skip_ws();
                        match self.peek() {
                            Some(',') => {
                                self.pos += 1;
                            }
                            Some(')') => {
                                self.pos += 1;
                                break;
                            }
                            _ => return Err(format!("expected ',' or ')' in call to {ident}")),
                        }
                    }
                }
                return eval_function(&ident, args);
            }
            // Range A1:B2
            if self.peek() == Some(':') {
                if parse_cell_ref(&ident).is_some() {
                    self.pos += 1;
                    self.skip_ws();
                    let second = self.read_ident();
                    let (r1, c1) = parse_cell_ref(&ident)
                        .ok_or_else(|| format!("invalid cell reference {ident:?}"))?;
                    let (r2, c2) = parse_cell_ref(&second)
                        .ok_or_else(|| format!("invalid range endpoint {second:?}"))?;
                    let (rb, re) = if r1 <= r2 { (r1, r2) } else { (r2, r1) };
                    let (cb, ce) = if c1 <= c2 { (c1, c2) } else { (c2, c1) };
                    if (re - rb + 1) * (ce - cb + 1) > 20_000 {
                        return Err("range too large".to_string());
                    }
                    let mut values = Vec::new();
                    for r in rb..=re {
                        for col in cb..=ce {
                            let v = eval_cell(ctx, self.sheet, r, col)?;
                            values.push(Eval::from_cell(v));
                        }
                    }
                    return Ok(Eval::Range(values));
                }
            }
            let upper = ident.to_ascii_uppercase();
            if upper == "TRUE" {
                return Ok(Eval::Bool(true));
            }
            if upper == "FALSE" {
                return Ok(Eval::Bool(false));
            }
            if let Some((row, col)) = parse_cell_ref(&ident) {
                let v = eval_cell(ctx, self.sheet, row, col)?;
                return Ok(Eval::from_cell(v));
            }
            return Err(format!("unknown name {ident:?}"));
        }
        Err(format!("unexpected character {c:?} in formula"))
    }
}

pub(super) fn flatten_args(args: Vec<Eval>) -> Vec<Eval> {
    let mut out = Vec::new();
    for arg in args {
        match arg {
            Eval::Range(values) => out.extend(values.into_iter().map(|v| v.scalar())),
            other => out.push(other.scalar()),
        }
    }
    out
}

pub(super) fn eval_function(name: &str, args: Vec<Eval>) -> Result<Eval, String> {
    let fname = name.to_ascii_uppercase();
    match fname.as_str() {
        "SUM" | "AVERAGE" | "MIN" | "MAX" | "COUNT" | "COUNTA" => {
            let flat = flatten_args(args);
            match fname.as_str() {
                "SUM" => Ok(Eval::Num(flat.iter().map(|v| v.to_num()).sum())),
                "AVERAGE" => {
                    let nums: Vec<f64> = flat
                        .iter()
                        .filter(|v| !matches!(v, Eval::Empty))
                        .map(|v| v.to_num())
                        .collect();
                    if nums.is_empty() {
                        Err("#DIV/0!".to_string())
                    } else {
                        Ok(Eval::Num(nums.iter().sum::<f64>() / nums.len() as f64))
                    }
                }
                "MIN" => Ok(Eval::Num(
                    flat.iter()
                        .map(|v| v.to_num())
                        .fold(f64::INFINITY, f64::min),
                )),
                "MAX" => Ok(Eval::Num(
                    flat.iter()
                        .map(|v| v.to_num())
                        .fold(f64::NEG_INFINITY, f64::max),
                )),
                "COUNT" => Ok(Eval::Num(
                    flat.iter().filter(|v| matches!(v, Eval::Num(_))).count() as f64,
                )),
                "COUNTA" => Ok(Eval::Num(
                    flat.iter().filter(|v| !matches!(v, Eval::Empty)).count() as f64,
                )),
                _ => unreachable!(),
            }
        }
        "IF" => {
            let mut args = args.into_iter();
            let cond = args.next().ok_or("IF requires 3 arguments")?.scalar();
            let yes = args.next().ok_or("IF requires 3 arguments")?.scalar();
            let no = args.next().map(|v| v.scalar()).unwrap_or(Eval::Empty);
            Ok(if cond.to_bool() { yes } else { no })
        }
        "ABS" => Ok(Eval::Num(arg1(&args)?.to_num().abs())),
        "INT" => Ok(Eval::Num(arg1(&args)?.to_num().floor())),
        "SQRT" => {
            let n = arg1(&args)?.to_num();
            if n < 0.0 {
                Err("#NUM!".to_string())
            } else {
                Ok(Eval::Num(n.sqrt()))
            }
        }
        "ROUND" => {
            let n = args
                .first()
                .ok_or("ROUND requires 2 arguments")?
                .clone()
                .scalar()
                .to_num();
            let digits = args
                .get(1)
                .map(|v| v.clone().scalar().to_num())
                .unwrap_or(0.0) as i32;
            let factor = 10f64.powi(digits);
            Ok(Eval::Num((n * factor).round() / factor))
        }
        "LEN" => Ok(Eval::Num(arg1(&args)?.to_str().chars().count() as f64)),
        "UPPER" => Ok(Eval::Str(arg1(&args)?.to_str().to_uppercase())),
        "LOWER" => Ok(Eval::Str(arg1(&args)?.to_str().to_lowercase())),
        "CONCAT" | "CONCATENATE" => {
            let flat = flatten_args(args);
            Ok(Eval::Str(
                flat.iter().map(|v| v.to_str()).collect::<String>(),
            ))
        }
        "AND" => {
            let flat = flatten_args(args);
            Ok(Eval::Bool(flat.iter().all(|v| v.to_bool())))
        }
        "OR" => {
            let flat = flatten_args(args);
            Ok(Eval::Bool(flat.iter().any(|v| v.to_bool())))
        }
        _ => Err(format!("unsupported function {name}")),
    }
}

pub(super) fn arg1(args: &[Eval]) -> Result<Eval, String> {
    args.first()
        .map(|v| v.clone().scalar())
        .ok_or_else(|| "function requires an argument".to_string())
}

/// Evaluate every formula in the workbook and return a copy with cached values
/// filled (the formulas themselves are preserved).
pub fn recalculate_workbook(wb: &Workbook) -> Result<Workbook, KitError> {
    let mut new_wb = wb.clone();
    let mut ctx = EvalCtx {
        wb,
        cache: std::collections::HashMap::new(),
        visiting: std::collections::HashSet::new(),
    };
    for si in 0..wb.sheets.len() {
        let coords: Vec<(usize, usize)> = wb.sheets[si]
            .cells
            .iter()
            .filter(|(_, c)| c.formula.is_some())
            .map(|(k, _)| *k)
            .collect();
        for (r, c) in coords {
            let value = match eval_cell(&mut ctx, si, r, c) {
                Ok(v) => v,
                Err(e) => CellValue::Str(format!("#ERR: {e}")),
            };
            if let Some(cell) = new_wb.sheets[si].cells.get_mut(&(r, c)) {
                cell.value = value;
            }
        }
    }
    Ok(new_wb)
}
