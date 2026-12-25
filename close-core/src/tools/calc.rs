//! `calc` - safe arithmetic evaluation (no Python, no `eval`).
//!
//! Supports + - * / % ^, parentheses, unary minus, constants `pi`/`e`, and a
//! small function set (sqrt, abs, round, floor, ceil, sin/cos/tan, log/ln,
//! min/max). It exists so simple calculations never require `python_exec`.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct CalcTool;

impl Tool for CalcTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "calc".into(),
            description: "Evaluate a mathematical expression safely (no Python needed). \
                Supports + - * / % ^, parentheses, pi/e, and sqrt/abs/round/floor/ceil/\
                sin/cos/tan/log/ln/min/max. Use this for arithmetic, percentages, \
                unit conversions expressed as a formula, etc."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["expression"],
                serde_json::json!({
                    "expression": {
                        "type": "string",
                        "description": "Expression, e.g. \"(1200 * 1.13) / 3\" or \"sqrt(2) * pi\""
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let expr = args.get("expression").and_then(|v| v.as_str()).unwrap_or("");
        if expr.trim().is_empty() {
            return Err(anyhow::anyhow!("calc: 'expression' must be non-empty"));
        }
        let value = eval(expr)?;
        if !value.is_finite() {
            return Err(anyhow::anyhow!("calc: result is not finite ({value})"));
        }
        Ok(format!("{} = {}", expr.trim(), format_number(value)))
    }
}

fn format_number(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.12}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    // v3.0.8: `{:.12}` is a ROUNDING, not a representation. A non-zero value
    // whose magnitude is below 5e-13 rounded to "0" (or "-0") and was printed
    // as zero — a mathematically wrong answer, stated plainly ("1e-13 = 0").
    // When the rounded text no longer carries a non-zero value, fall back to
    // Rust's shortest round-trip form, which is exact for every finite f64.
    let still_nonzero = s.parse::<f64>().map(|back| back != 0.0).unwrap_or(false);
    if still_nonzero {
        s.to_string()
    } else {
        format!("{v}")
    }
}

fn eval(expr: &str) -> anyhow::Result<f64> {
    let mut p = Parser { bytes: expr.as_bytes(), pos: 0 };
    let v = p.expr()?;
    p.ws();
    if p.pos != p.bytes.len() {
        return Err(anyhow::anyhow!(
            "calc: unexpected '{}' at position {}",
            &expr[p.pos..],
            p.pos
        ));
    }
    Ok(v)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.bytes.get(self.pos).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> anyhow::Result<f64> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Ok(v);
            }
        }
    }
    fn term(&mut self) -> anyhow::Result<f64> {
        let mut v = self.unary()?;
        loop {
            if self.eat(b'*') {
                v *= self.unary()?;
            } else if self.eat(b'/') {
                let d = self.unary()?;
                if d == 0.0 {
                    return Err(anyhow::anyhow!("calc: division by zero"));
                }
                v /= d;
            } else if self.eat(b'%') {
                let d = self.unary()?;
                if d == 0.0 {
                    return Err(anyhow::anyhow!("calc: modulo by zero"));
                }
                v %= d;
            } else {
                return Ok(v);
            }
        }
    }
    fn unary(&mut self) -> anyhow::Result<f64> {
        if self.eat(b'-') {
            return Ok(-self.unary()?);
        }
        if self.eat(b'+') {
            return self.unary();
        }
        self.power()
    }
    fn power(&mut self) -> anyhow::Result<f64> {
        let base = self.primary()?;
        if self.eat(b'^') {
            // Right-associative: 2^3^2 = 2^(3^2).
            let exp = self.unary()?;
            return Ok(base.powf(exp));
        }
        Ok(base)
    }
    fn primary(&mut self) -> anyhow::Result<f64> {
        if self.eat(b'(') {
            let v = self.expr()?;
            if !self.eat(b')') {
                return Err(anyhow::anyhow!("calc: missing closing ')'"));
            }
            return Ok(v);
        }
        let start = self.pos;
        // P2-79: the comment always promised ".5", but '.' was not a scanner
        // character, so a leading-dot number errored. Consume the dot when a
        // digit follows it.
        if self.pos + 1 < self.bytes.len()
            && self.bytes[self.pos] == b'.'
            && self.bytes[self.pos + 1].is_ascii_digit()
        {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(anyhow::anyhow!("calc: expected a number or identifier at {}", self.pos));
        }
        let name = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("").to_lowercase();

        // Number starting with a digit or '.', e.g. 12, 12.5, .5.
        if name.as_bytes()[0].is_ascii_digit() || name.as_bytes()[0] == b'.' {
            let mut end = start;
            while end < self.bytes.len()
                && (self.bytes[end].is_ascii_digit()
                    || self.bytes[end] == b'.'
                    || self.bytes[end] == b'e'
                    || self.bytes[end] == b'E'
                    || ((self.bytes[end] == b'+' || self.bytes[end] == b'-')
                        && end > start
                        && (self.bytes[end - 1] == b'e' || self.bytes[end - 1] == b'E')))
            {
                end += 1;
            }
            if end != self.pos {
                // Re-scan exponent notation as part of the number.
                self.pos = end;
            }
            let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
            return text
                .parse::<f64>()
                .map_err(|_| anyhow::anyhow!("calc: invalid number '{text}'"));
        }

        if name == "pi" {
            return Ok(std::f64::consts::PI);
        }
        if name == "e" {
            return Ok(std::f64::consts::E);
        }

        if !self.eat(b'(') {
            return Err(anyhow::anyhow!("calc: unknown identifier '{name}'"));
        }
        let mut args = Vec::new();
        if !self.eat(b')') {
            loop {
                args.push(self.expr()?);
                if self.eat(b')') {
                    break;
                }
                if !self.eat(b',') {
                    return Err(anyhow::anyhow!("calc: expected ',' or ')' in {name}(...)"));
                }
            }
        }
        apply_fn(&name, &args)
    }
}

fn apply_fn(name: &str, args: &[f64]) -> anyhow::Result<f64> {
    let one = |f: fn(f64) -> f64| -> anyhow::Result<f64> {
        if args.len() != 1 {
            return Err(anyhow::anyhow!("calc: {name}() takes exactly 1 argument"));
        }
        Ok(f(args[0]))
    };
    match name {
        "sqrt" => one(f64::sqrt),
        "abs" => one(f64::abs),
        "round" => one(f64::round),
        "floor" => one(f64::floor),
        "ceil" => one(f64::ceil),
        "sin" => one(f64::sin),
        "cos" => one(f64::cos),
        "tan" => one(f64::tan),
        "log" => one(f64::log10),
        "ln" => one(f64::ln),
        "min" => {
            if args.is_empty() { return Err(anyhow::anyhow!("calc: min() needs arguments")); }
            // P2-80: f64::min/max ignore NaN (min(NaN,5)==5). Propagate NaN so
            // the top-level "non-finite result is an error" rule still holds.
            if args.iter().any(|a| a.is_nan()) { return Ok(f64::NAN); }
            Ok(args.iter().copied().fold(f64::INFINITY, f64::min))
        }
        "max" => {
            if args.is_empty() { return Err(anyhow::anyhow!("calc: max() needs arguments")); }
            if args.iter().any(|a| a.is_nan()) { return Ok(f64::NAN); }
            Ok(args.iter().copied().fold(f64::NEG_INFINITY, f64::max))
        }
        _ => Err(anyhow::anyhow!("calc: unknown function '{name}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(eval("2 + 3 * 4").unwrap(), 14.0);
        assert_eq!(eval("(2 + 3) * 4").unwrap(), 20.0);
        assert_eq!(eval("2 ^ 3 ^ 2").unwrap(), 512.0);
        assert_eq!(eval("-3 + 5").unwrap(), 2.0);
    }

    #[test]
    fn functions_and_constants() {
        assert!((eval("sqrt(9)").unwrap() - 3.0).abs() < 1e-9);
        assert!((eval("max(1, 7, 3)").unwrap() - 7.0).abs() < 1e-9);
        assert!((eval("round(2.6)").unwrap() - 3.0).abs() < 1e-9);
        assert!((eval("pi").unwrap() - std::f64::consts::PI).abs() < 1e-9);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(eval("1 / 0").is_err());
        assert!(eval("nope(1)").is_err());
        assert!(eval("(1 + 2").is_err());
        assert!(eval("1 +").is_err());
    }

    #[test]
    fn formats_integers_without_decimals() {
        assert_eq!(format_number(42.0), "42");
        assert_eq!(format_number(1.5), "1.5");
    }

    /// v3.0.8: a non-zero result must never be printed as "0". The fixed
    /// 12-decimal format rounded anything below 5e-13 away, so `1e-13`
    /// answered "1e-13 = 0" — a mathematically wrong result, stated plainly.
    #[test]
    fn a_tiny_nonzero_result_is_not_reported_as_zero() {
        for (expr, sign) in [("1e-13", 1.0f64), ("-1e-13", -1.0f64)] {
            let v = eval(expr).unwrap_or_else(|e| panic!("{expr} must evaluate: {e}"));
            assert!(v * sign > 0.0 && v.abs() < 1e-12, "fixture: {expr} = {v}");
            let shown = format_number(v);
            let back: f64 = shown
                .parse()
                .unwrap_or_else(|_| panic!("{shown:?} is not a number"));
            assert!(
                back * sign > 0.0,
                "{expr} is non-zero ({v}) but was formatted as {shown:?}"
            );
            assert!(
                (back - v).abs() <= v.abs() * 1e-9,
                "{expr}: formatted {shown:?} does not represent {v}"
            );
        }
        let out = CalcTool
            .run(serde_json::json!({ "expression": "1e-13" }))
            .unwrap();
        assert!(!out.ends_with(" = 0"), "the tool must not answer zero: {out}");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-79: a leading-dot number (.5) was documented but rejected.
    #[test]
    fn p2_79_leading_dot_numbers_parse() {
        assert_eq!(eval(".5 * 2").unwrap(), 1.0);
        assert_eq!(eval("2 * .25").unwrap(), 0.5);
    }

    /// P2-80: f64::min/max swallow NaN, so min(sqrt(-1), 5) returned 5 even
    /// though the tool promises a non-finite result is an error.
    #[test]
    fn p2_80_nan_propagates_through_min_and_max() {
        assert!(eval("min(sqrt(-1), 5)").unwrap().is_nan());
        assert!(eval("max(sqrt(-1), 5)").unwrap().is_nan());
        let err = CalcTool
            .run(serde_json::json!({"expression": "min(sqrt(-1), 5)"}))
            .expect_err("a non-finite result must fail");
        assert!(err.to_string().contains("not finite"), "{err}");
    }
}
