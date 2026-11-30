//! Reads what Daikon printed back into structured invariants Goliath can translate.
//!
//! Daikon's text output is a list of program points (`pkg.module.fun():::EXIT`) each followed by invariant lines.
//! Only the shapes Goliath can turn into specs are parsed: comparisons between linear expressions
//! (`v.balance - orig(amount) - orig(v.balance) == 0`, `v.owner == orig(sender)`, `return0.balance == 0`).
//! Everything else is kept as [`Parsed::Skipped`] with the reason, so the report can say what was left out.

use std::collections::BTreeMap;

/// Which program point an invariant was observed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Point {
    Enter,
    Exit,
    Abort,
}

/// A variable in an invariant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Term {
    /// The traced name: `amount`, `v.balance`, `return0`, `return0.owner`, `sender`.
    pub name: String,
    /// `orig(...)`: the value when the call began.
    pub orig: bool,
}

/// One side of a comparison: `sum(coef * term) + constant`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Linear {
    pub terms: Vec<(i128, Term)>,
    pub constant: i128,
    /// A string literal side (an address constant), which can only be compared for equality.
    pub string: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invariant {
    pub lhs: Linear,
    pub cmp: Cmp,
    pub rhs: Linear,
    /// Daikon's text, for the report.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Ok(Invariant),
    Skipped { text: String, reason: String },
}

/// The invariants Daikon reported for one function, by program point.
#[derive(Clone, Debug, Default)]
pub struct FunctionInvariants {
    pub points: BTreeMap<Point, Vec<Parsed>>,
}

/// Functions by `(module path with ::, function)`, e.g. `("toy_vault::vault", "withdraw")`.
pub type Report = BTreeMap<(String, String), FunctionInvariants>;

/// Parses Daikon's printed output (`daikon.Daikon` or `daikon.PrintInvariants`).
pub fn parse_daikon_output(text: &str) -> Report {
    let mut report = Report::new();
    let mut current: Option<((String, String), Point)> = None;
    let mut after_rule = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.starts_with("=====") {
            after_rule = true;
            current = None;
            continue;
        }
        if after_rule {
            after_rule = false;
            current = parse_ppt_name(line);
            if let Some((key, _)) = &current {
                report.entry(key.clone()).or_default();
            }
            continue;
        }
        let Some((key, point)) = &current else { continue };
        if line.is_empty() || line.starts_with("Exiting Daikon") {
            continue;
        }
        report.get_mut(key).unwrap().points.entry(*point).or_default().push(parse_invariant(line));
    }
    report
}

/// `toy_vault.vault.withdraw():::EXIT` → `(("toy_vault::vault", "withdraw"), Exit)`.
fn parse_ppt_name(line: &str) -> Option<((String, String), Point)> {
    let (head, kind) = line.split_once(":::")?;
    let point = match kind {
        "ENTER" => Point::Enter,
        k if k.starts_with("EXIT") => Point::Exit,
        "ABORT" => Point::Abort,
        _ => return None,
    };
    let head = head.strip_suffix("()")?;
    let (module, function) = head.rsplit_once('.')?;
    Some(((module.replace('.', "::"), function.to_string()), point))
}

/// Parses one invariant line, or says why it was skipped.
pub fn parse_invariant(text: &str) -> Parsed {
    let skip = |reason: &str| Parsed::Skipped { text: text.to_string(), reason: reason.to_string() };
    if text.contains(" one of ") {
        return skip("a set of observed values (a property of the samples, not the code)");
    }
    if text.contains("abort_code") {
        return skip("about abort codes (abort conditions come in a later stage)");
    }
    let ops = [(" == ", Cmp::Eq), (" != ", Cmp::Ne), (" <= ", Cmp::Le), (" >= ", Cmp::Ge), (" < ", Cmp::Lt), (" > ", Cmp::Gt)];
    let mut found = None;
    for (op, cmp) in ops {
        if let Some(i) = text.find(op) {
            if found.is_some() {
                return skip("more than one comparison");
            }
            found = Some((i, op.len(), cmp));
        }
    }
    let Some((i, len, cmp)) = found else { return skip("not a comparison") };
    let (Some(lhs), Some(rhs)) = (parse_linear(&text[..i]), parse_linear(&text[i + len..])) else {
        return skip("an expression shape Goliath doesn't translate yet");
    };
    if (lhs.string.is_some() || rhs.string.is_some()) && !matches!(cmp, Cmp::Eq | Cmp::Ne) {
        return skip("an ordering on strings");
    }
    Parsed::Ok(Invariant { lhs, cmp, rhs, text: text.to_string() })
}

/// `a - 2 * orig(b) + 3`, a single term, an integer, or a string literal.
fn parse_linear(s: &str) -> Option<Linear> {
    let s = s.trim();
    if s.starts_with('"') {
        let inner = s.strip_prefix('"')?.strip_suffix('"')?;
        return Some(Linear { string: Some(inner.to_string()), ..Default::default() });
    }
    let mut out = Linear::default();
    // Split into signed pieces on top-level " + " / " - ".
    let mut pieces: Vec<(i128, &str)> = Vec::new();
    let mut sign = 1i128;
    let mut rest = s;
    if let Some(r) = rest.strip_prefix('-') {
        sign = -1;
        rest = r.trim_start();
    }
    loop {
        let next = [rest.find(" + "), rest.find(" - ")].into_iter().flatten().min();
        match next {
            Some(j) => {
                pieces.push((sign, rest[..j].trim()));
                sign = if rest[j..].starts_with(" + ") { 1 } else { -1 };
                rest = &rest[j + 3..];
            }
            None => {
                pieces.push((sign, rest.trim()));
                break;
            }
        }
    }
    for (sign, piece) in pieces {
        if let Ok(n) = piece.parse::<i128>() {
            out.constant += sign * n;
            continue;
        }
        let (coef, term) = match piece.split_once(" * ") {
            Some((c, t)) => (c.trim().parse::<i128>().ok()?, t.trim()),
            None => (1, piece),
        };
        out.terms.push((sign * coef, parse_term(term)?));
    }
    Some(out)
}

fn parse_term(s: &str) -> Option<Term> {
    let (name, orig) = match s.strip_prefix("orig(").and_then(|r| r.strip_suffix(')')) {
        Some(inner) => (inner, true),
        None => (s, false),
    };
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    ok.then(|| Term { name: name.to_string(), orig })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
===========================================================================
toy_vault.vault.deposit():::EXIT
v.owner == orig(v.owner)
v.owner one of { \"0xa11ce\", \"0xb0b\" }
v.balance - orig(amount) - orig(v.balance) == 0
===========================================================================
toy_vault.vault.withdraw():::ABORT
abort_code one of { 2, 3 }
Exiting Daikon.
";

    #[test]
    fn reads_points_and_keeps_skips_with_reasons() {
        let r = parse_daikon_output(SAMPLE);
        let dep = &r[&("toy_vault::vault".to_string(), "deposit".to_string())];
        let exit = &dep.points[&Point::Exit];
        assert_eq!(exit.len(), 3);
        assert!(matches!(&exit[0], Parsed::Ok(i) if i.cmp == Cmp::Eq));
        assert!(matches!(&exit[1], Parsed::Skipped { reason, .. } if reason.contains("set of observed values")));
        let w = &r[&("toy_vault::vault".to_string(), "withdraw".to_string())];
        assert!(matches!(&w.points[&Point::Abort][0], Parsed::Skipped { .. }));
    }

    #[test]
    fn parses_a_linear_equation() {
        let Parsed::Ok(i) = parse_invariant("v.balance - orig(amount) - orig(v.balance) == 0") else { panic!() };
        assert_eq!(i.lhs.terms.len(), 3);
        assert_eq!(i.lhs.terms[0], (1, Term { name: "v.balance".into(), orig: false }));
        assert_eq!(i.lhs.terms[1], (-1, Term { name: "amount".into(), orig: true }));
        assert_eq!(i.lhs.terms[2], (-1, Term { name: "v.balance".into(), orig: true }));
        assert_eq!(i.rhs.constant, 0);
    }

    #[test]
    fn parses_coefficients_and_constants() {
        let Parsed::Ok(i) = parse_invariant("x - 2 * y + 3 <= orig(z)") else { panic!() };
        assert_eq!(i.lhs.terms[1].0, -2);
        assert_eq!(i.lhs.constant, 3);
        assert_eq!(i.cmp, Cmp::Le);
        assert!(i.rhs.terms[0].1.orig);
    }

    #[test]
    fn skips_what_it_cannot_translate() {
        assert!(matches!(parse_invariant("size(v.items[]) == 3"), Parsed::Skipped { .. }));
        assert!(matches!(parse_invariant("v.owner < \"0xab\""), Parsed::Skipped { .. }));
    }
}
