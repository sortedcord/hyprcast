//! Inline calculator: `2^10`, `sqrt(2)*pi`, `= 15 % 4`. Activating copies the result.

use anyhow::Result;
use hyprbeam_proto::Item;
use nucleo_matcher::pattern::Pattern;
use nucleo_matcher::Matcher;

use crate::launch;

/// Always above fuzzy matches.
const SCORE: f32 = 1.0e6;

pub struct Calc;

impl crate::Provider for Calc {
    fn name(&self) -> &'static str {
        "calc"
    }

    fn query(&self, text: &str, _: &Pattern, _: &mut Matcher, out: &mut Vec<Item>) {
        let (forced, expr) = match text.strip_prefix('=') {
            Some(rest) => (true, rest.trim()),
            None => (false, text),
        };
        // Cheap reject before parsing: plain words and lone numbers aren't calculations.
        if expr.is_empty() || !expr.bytes().any(|b| b.is_ascii_digit()) && !forced {
            return;
        }
        let Ok(v) = eval(expr) else { return };
        if !forced && expr.parse::<f64>().is_ok() {
            return;
        }
        let result = format_num(v);
        out.push(Item {
            id: format!("calc:{result}"),
            provider: "calc".into(),
            title: result,
            subtitle: Some(format!("= {expr}  ·  copy to clipboard")),
            icon: Some("accessories-calculator".into()),
            score: SCORE,
            ..Default::default()
        });
    }

    fn activate(&self, key: &str, _: Option<&str>) -> Result<()> {
        launch::spawn_detached(&["wl-copy".into(), "--".into(), key.into()], None)
    }

    fn tracks_frecency(&self) -> bool {
        false
    }
}

pub fn format_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    if v.abs() >= 1e15 || v.abs() < 1e-6 {
        return format!("{v:e}");
    }
    let s = format!("{v:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[derive(Debug, PartialEq)]
pub struct Error;

/// Recursive-descent evaluator over f64.
pub fn eval(s: &str) -> Result<f64, Error> {
    let mut p = Parser {
        s: s.as_bytes(),
        i: 0,
    };
    let v = p.expr()?;
    p.ws();
    if p.i != p.s.len() || !v.is_finite() {
        return Err(Error);
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expr(&mut self) -> Result<f64, Error> {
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

    fn term(&mut self) -> Result<f64, Error> {
        let mut v = self.unary()?;
        loop {
            match self.peek() {
                Some(b'*') if self.s.get(self.i + 1) != Some(&b'*') => {
                    self.i += 1;
                    v *= self.unary()?;
                }
                Some(b'x' | b'X')
                    if !self.s.get(self.i + 1).is_some_and(u8::is_ascii_alphabetic) =>
                {
                    self.i += 1;
                    v *= self.unary()?;
                }
                Some(b'/') => {
                    self.i += 1;
                    v /= self.unary()?;
                }
                Some(b'%') => {
                    self.i += 1;
                    v %= self.unary()?;
                }
                // Implicit multiplication: `2pi`, `3(4+1)`.
                Some(c) if c == b'(' || c.is_ascii_alphabetic() => v *= self.unary()?,
                _ => return Ok(v),
            }
        }
    }

    fn unary(&mut self) -> Result<f64, Error> {
        if self.eat(b'-') {
            return Ok(-self.unary()?);
        }
        if self.eat(b'+') {
            return self.unary();
        }
        self.power()
    }

    fn power(&mut self) -> Result<f64, Error> {
        let base = self.atom()?;
        if self.eat(b'^') {
            return Ok(base.powf(self.unary()?));
        }
        if self.peek() == Some(b'*') && self.s.get(self.i + 1) == Some(&b'*') {
            self.i += 2;
            return Ok(base.powf(self.unary()?));
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<f64, Error> {
        match self.peek().ok_or(Error)? {
            b'(' => {
                self.i += 1;
                let v = self.expr()?;
                if !self.eat(b')') {
                    return Err(Error);
                }
                Ok(v)
            }
            c if c.is_ascii_digit() || c == b'.' => {
                let start = self.i;
                while self
                    .s
                    .get(self.i)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'.' || *c == b'_')
                {
                    self.i += 1;
                }
                // Exponent: 1e3, 2.5E-4
                if self.s.get(self.i).is_some_and(|c| *c == b'e' || *c == b'E') {
                    let save = self.i;
                    self.i += 1;
                    if self.s.get(self.i).is_some_and(|c| *c == b'+' || *c == b'-') {
                        self.i += 1;
                    }
                    if self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
                        while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
                            self.i += 1;
                        }
                    } else {
                        self.i = save;
                    }
                }
                let lit: String = std::str::from_utf8(&self.s[start..self.i])
                    .map_err(|_| Error)?
                    .replace('_', "");
                lit.parse().map_err(|_| Error)
            }
            c if c.is_ascii_alphabetic() => {
                let start = self.i;
                while self.s.get(self.i).is_some_and(u8::is_ascii_alphanumeric) {
                    self.i += 1;
                }
                let name = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| Error)?;
                match name {
                    "pi" => return Ok(std::f64::consts::PI),
                    "tau" => return Ok(std::f64::consts::TAU),
                    "e" => return Ok(std::f64::consts::E),
                    _ => {}
                }
                let f: fn(f64) -> f64 = match name {
                    "sqrt" => f64::sqrt,
                    "cbrt" => f64::cbrt,
                    "abs" => f64::abs,
                    "ln" => f64::ln,
                    "log" => f64::log10,
                    "log2" => f64::log2,
                    "exp" => f64::exp,
                    "sin" => f64::sin,
                    "cos" => f64::cos,
                    "tan" => f64::tan,
                    "asin" => f64::asin,
                    "acos" => f64::acos,
                    "atan" => f64::atan,
                    "floor" => f64::floor,
                    "ceil" => f64::ceil,
                    "round" => f64::round,
                    _ => return Err(Error),
                };
                Ok(f(self.power()?))
            }
            _ => Err(Error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        assert_eq!(eval("1 + 2 * 3"), Ok(7.0));
        assert_eq!(eval("(1 + 2) * 3"), Ok(9.0));
        assert_eq!(eval("2^3^2"), Ok(512.0));
        assert_eq!(eval("2**10"), Ok(1024.0));
        assert_eq!(eval("-2^2"), Ok(-4.0));
        assert_eq!(eval("10 % 4"), Ok(2.0));
        assert_eq!(eval("3x4"), Ok(12.0));
        assert_eq!(eval("2pi"), Ok(std::f64::consts::TAU));
        assert_eq!(eval("sqrt(16) + 1e2"), Ok(104.0));
        assert_eq!(eval("1_000 * 2"), Ok(2000.0));
        assert!(eval("1 +").is_err());
        assert!(eval("firefox").is_err());
        assert!(eval("1/0").is_err());
    }

    #[test]
    fn formatting() {
        assert_eq!(format_num(4.0), "4");
        assert_eq!(format_num(0.1 + 0.2), "0.3");
        assert_eq!(format_num(1.0 / 3.0), "0.3333333333");
    }
}
