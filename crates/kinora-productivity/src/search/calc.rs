//! Calculator for quick search (port of the C++ recursive-descent `Parser`).
//!
//! Grammar: `+ - * × x / ÷ % ^`, parentheses, unary signs, `pi` / `π` / `e`, and the functions
//! `sqrt sin cos tan asin acos atan log ln abs round floor ceil exp`. `%` is modulo. A leading
//! `=` is allowed. Feed it [`normalise`](super::fuzzy::normalise)d text (Arabic digits → ASCII).

struct Parser {
    s: Vec<char>,
    i: usize,
    ok: bool,
}

impl Parser {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: char) -> bool {
        self.ws();
        if self.i < self.s.len() && self.s[self.i] == c {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> f64 {
        let mut v = self.term();
        loop {
            if self.eat('+') {
                v += self.term();
            } else if self.eat('-') {
                v -= self.term();
            } else {
                return v;
            }
        }
    }
    fn term(&mut self) -> f64 {
        let mut v = self.power();
        loop {
            if self.eat('*') || self.eat('×') || self.eat('x') {
                v *= self.power();
            } else if self.eat('/') || self.eat('÷') {
                v /= self.power();
            } else if self.eat('%') {
                v %= self.power();
            } else {
                return v;
            }
        }
    }
    fn power(&mut self) -> f64 {
        let b = self.unary();
        if self.eat('^') {
            return b.powf(self.power());
        }
        b
    }
    fn unary(&mut self) -> f64 {
        if self.eat('-') {
            return -self.unary();
        }
        if self.eat('+') {
            return self.unary();
        }
        self.primary()
    }
    fn fail(&mut self) -> f64 {
        self.ok = false;
        0.0
    }
    fn primary(&mut self) -> f64 {
        self.ws();
        if self.i >= self.s.len() {
            return self.fail();
        }
        if self.eat('(') {
            let v = self.expr();
            if !self.eat(')') {
                self.ok = false;
            }
            return v;
        }
        let c = self.s[self.i];
        if c.is_ascii_digit() || c == '.' {
            let st = self.i;
            while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == '.') {
                self.i += 1;
            }
            let s = &self.s;
            if self.i + 1 < s.len() && (s[self.i] == 'e' || s[self.i] == 'E') && (s[self.i + 1].is_ascii_digit() || s[self.i + 1] == '-' || s[self.i + 1] == '+') {
                self.i += 1;
                if self.s[self.i] == '-' || self.s[self.i] == '+' {
                    self.i += 1;
                }
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    self.i += 1;
                }
            }
            let num: String = self.s[st..self.i].iter().collect();
            return match num.parse::<f64>() {
                Ok(v) => v,
                Err(_) => self.fail(),
            };
        }
        if c.is_alphabetic() || c == 'π' {
            let st = self.i;
            while self.i < self.s.len() && (self.s[self.i].is_alphabetic() || self.s[self.i] == 'π') {
                self.i += 1;
            }
            let id: String = self.s[st..self.i].iter().collect::<String>().to_lowercase();
            if id == "pi" || id == "π" {
                return std::f64::consts::PI;
            }
            if id == "e" {
                return std::f64::consts::E;
            }
            if !self.eat('(') {
                return self.fail();
            }
            let a = self.expr();
            if !self.eat(')') {
                return self.fail();
            }
            return match id.as_str() {
                "sqrt" => a.sqrt(),
                "sin" => a.sin(),
                "cos" => a.cos(),
                "tan" => a.tan(),
                "asin" => a.asin(),
                "acos" => a.acos(),
                "atan" => a.atan(),
                "log" => a.log10(),
                "ln" => a.ln(),
                "abs" => a.abs(),
                "round" => a.round(),
                "floor" => a.floor(),
                "ceil" => a.ceil(),
                "exp" => a.exp(),
                _ => self.fail(),
            };
        }
        self.fail()
    }
}

/// Evaluate an expression; `None` when it does not parse or the result is not finite.
pub fn evaluate(expr: &str) -> Option<f64> {
    let e = expr.strip_prefix('=').unwrap_or(expr);
    let mut p = Parser { s: e.chars().collect(), i: 0, ok: true };
    let v = p.expr();
    p.ws();
    (p.ok && p.i == p.s.len() && v.is_finite()).then_some(v)
}

/// Does the query look like arithmetic (a digit plus an operator or a function name)?
pub fn looks_like_math(q: &str) -> bool {
    let digit = q.chars().any(|c| c.is_ascii_digit());
    if !digit {
        return false;
    }
    if q.chars().any(|c| "+-*/^%()×÷".contains(c)) {
        return true;
    }
    let l = q.to_lowercase();
    ["sqrt", "sin", "cos", "tan", "log", "ln(", "abs", "pi"].iter().any(|f| l.contains(f))
}

/// Format like C's `%.10g`, with whole numbers below 1e15 written without decimals.
pub fn format_number(v: f64) -> String {
    if v.abs() < 1e15 && (v - v.round()).abs() < 1e-9 {
        let r = format!("{:.0}", v.round());
        return if r == "-0" { "0".into() } else { r };
    }
    format_g(v, 10)
}

fn trim_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// `%.{prec}g`.
pub fn format_g(v: f64, prec: usize) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if !v.is_finite() {
        return v.to_string();
    }
    let sci = format!("{:.*e}", prec.saturating_sub(1), v); // like 1.234500000e5
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if exp < -4 || exp >= prec as i32 {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{}{:02}", trim_zeros(mant), sign, exp.abs())
    } else {
        let decimals = (prec as i32 - 1 - exp).max(0) as usize;
        trim_zeros(&format!("{:.*}", decimals, v)).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str) -> f64 {
        evaluate(s).unwrap_or_else(|| panic!("{s} did not evaluate"))
    }

    #[test]
    fn arithmetic() {
        assert_eq!(ev("1+2*3"), 7.0);
        assert_eq!(ev("(1+2)*3"), 9.0);
        assert_eq!(ev("2^3^2"), 512.0);
        assert_eq!(ev("-2^2"), 4.0); // unary minus binds tighter, like the C++ original
        assert_eq!(ev("-(2^2)"), -4.0);
        assert_eq!(ev("10 % 4"), 2.0);
        assert_eq!(ev("6 × 7"), 42.0);
        assert_eq!(ev("6x7"), 42.0);
        assert_eq!(ev("8 ÷ 2"), 4.0);
        assert_eq!(ev("=1.5e3 + .5"), 1500.5);
        assert_eq!(ev("sqrt(16) + abs(-2)"), 6.0);
        assert!((ev("2*pi") - std::f64::consts::TAU).abs() < 1e-12);
        assert!((ev("ln(e)") - 1.0).abs() < 1e-12);
        assert_eq!(ev("log(1000)"), 3.0);
    }

    #[test]
    fn rejects() {
        for s in ["", "1+", "(1", "foo(2)", "1..2", "1/0", "abc", "2 3"] {
            assert!(evaluate(s).is_none(), "{s} should fail");
        }
    }

    #[test]
    fn arabic_digits_via_normalise() {
        let q = super::super::fuzzy::normalise("١٢ × ٣");
        assert!(looks_like_math(&q));
        assert_eq!(ev(&q), 36.0);
    }

    #[test]
    fn math_detection() {
        assert!(looks_like_math("1+1"));
        assert!(looks_like_math("sqrt 2"));
        assert!(!looks_like_math("notepad"));
        assert!(!looks_like_math("+-"));
        assert!(!looks_like_math("2024"));
    }

    #[test]
    fn formatting() {
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(1.0 / 3.0), "0.3333333333");
        assert_eq!(format_number(1e20), "1e+20");
        assert_eq!(format_number(1.5e-7), "1.5e-07");
        assert_eq!(format_number(123456.789), "123456.789");
    }
}
