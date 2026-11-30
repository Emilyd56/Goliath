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
        // `sum(a,b)` (a recorded pairwise sum) and `orig(sum(a,b))` stand for two terms.
        let (inner, orig) = match term.strip_prefix("orig(").and_then(|r| r.strip_suffix(')')) {
            Some(i) if i.starts_with("sum(") => (i, true),
            _ => (term, false),
        };
        if let Some(args) = inner.strip_prefix("sum(").and_then(|r| r.strip_suffix(')')) {
            let (a, b) = args.split_once(',')?;
            for name in [a, b] {
                let mut t = parse_term(name.trim())?;
                t.orig |= orig;
                out.terms.push((sign * coef, t));
            }
            continue;
        }
        out.terms.push((sign * coef, parse_term(term)?));
    }
    Some(out)
}

impl Invariant {
    /// True for every unsigned value of its variables, so it says nothing about the code: `v.balance >= 0`,
    /// `amount <= sum(amount,v.balance)`, `x == x`. Decided on `lhs - rhs` with like terms combined.
    pub fn trivially_true(&self) -> bool {
        if self.lhs.string.is_some() || self.rhs.string.is_some() {
            return false;
        }
        let mut diff: BTreeMap<Term, i128> = BTreeMap::new();
        for (c, t) in &self.lhs.terms {
            *diff.entry(t.clone()).or_default() += c;
        }
        for (c, t) in &self.rhs.terms {
            *diff.entry(t.clone()).or_default() -= c;
        }
        let coefs: Vec<i128> = diff.values().copied().filter(|c| *c != 0).collect();
        let k = self.lhs.constant - self.rhs.constant;
        let (all_le0, all_ge0) = (coefs.iter().all(|c| *c <= 0), coefs.iter().all(|c| *c >= 0));
        match self.cmp {
            Cmp::Eq => coefs.is_empty() && k == 0,
            Cmp::Ne => coefs.is_empty() && k != 0,
            Cmp::Le => all_le0 && k <= 0,
            Cmp::Lt => all_le0 && k < 0,
            Cmp::Ge => all_ge0 && k >= 0,
            Cmp::Gt => all_ge0 && k > 0,
        }
    }

    /// A canonical form, so restatements of one fact compare equal: like terms combined over `lhs - rhs` (recorded
    /// sums already expanded), `>`/`>=` flipped to `<`/`<=`, and an equation's sign fixed by its first term. Address
    /// comparisons keep their text.
    pub fn canonical(&self) -> String {
        if self.lhs.string.is_some() || self.rhs.string.is_some() {
            return self.text.clone();
        }
        let mut diff: BTreeMap<Term, i128> = BTreeMap::new();
        for (c, t) in &self.lhs.terms {
            *diff.entry(t.clone()).or_default() += c;
        }
        for (c, t) in &self.rhs.terms {
            *diff.entry(t.clone()).or_default() -= c;
        }
        let mut k = self.lhs.constant - self.rhs.constant;
        let mut terms: Vec<(Term, i128)> = diff.into_iter().filter(|(_, c)| *c != 0).collect();
        let mut cmp = self.cmp;
        if matches!(cmp, Cmp::Gt | Cmp::Ge) {
            cmp = if cmp == Cmp::Gt { Cmp::Lt } else { Cmp::Le };
            terms.iter_mut().for_each(|(_, c)| *c = -*c);
            k = -k;
        }
        if matches!(cmp, Cmp::Eq | Cmp::Ne) && terms.first().is_some_and(|(_, c)| *c < 0) {
            terms.iter_mut().for_each(|(_, c)| *c = -*c);
            k = -k;
        }
        let body: Vec<String> = terms.iter().map(|(t, c)| format!("{c}*{}{}", if t.orig { "orig:" } else { "" }, t.name)).collect();
        format!("{} {:?} {}", body.join(" + "), cmp, -k)
    }

    /// `a < b` → `a <= b`, `a > b` → `a >= b`: the version that survives when the fuzzer never hit the boundary.
    pub fn weakened(&self) -> Option<Invariant> {
        let cmp = match self.cmp {
            Cmp::Lt => Cmp::Le,
            Cmp::Gt => Cmp::Ge,
            _ => return None,
        };
        let text = self.text.replacen(" < ", " <= ", 1).replacen(" > ", " >= ", 1);
        Some(Invariant { cmp, text, ..self.clone() })
    }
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
    fn expands_recorded_sums() {
        let Parsed::Ok(i) = parse_invariant("v.cap >= sum(amount,v.balance)") else { panic!() };
        assert_eq!(i.rhs.terms, vec![(1, Term { name: "amount".into(), orig: false }), (1, Term { name: "v.balance".into(), orig: false })]);
        let Parsed::Ok(j) = parse_invariant("v.balance == orig(sum(amount,v.balance))") else { panic!() };
        assert!(j.rhs.terms.iter().all(|(_, t)| t.orig));
    }

    #[test]
    fn spots_invariants_that_hold_for_any_unsigned_values() {
        let t = |s: &str| matches!(parse_invariant(s), Parsed::Ok(i) if i.trivially_true());
        assert!(t("v.balance >= 0"));
        assert!(t("amount <= sum(amount,v.balance)"));
        assert!(t("v.cap < sum(v.balance,v.cap) + 1"));
        assert!(!t("v.cap >= sum(amount,v.balance)"));
        assert!(!t("v.balance <= v.cap"));
    }

    #[test]
    fn restatements_share_a_canonical_form() {
        let c = |s: &str| match parse_invariant(s) {
            Parsed::Ok(i) => i.canonical(),
            _ => panic!("{s}"),
        };
        assert_eq!(c("v.cap + orig(amount) - orig(sum(amount,v.cap)) == 0"), c("v.cap == orig(v.cap)"));
        assert_eq!(c("b.spent == orig(sum(amount,b.spent))"), c("b.spent - orig(b.spent) - orig(amount) == 0"));
        assert_eq!(c("a <= b"), c("b >= a"));
        assert_ne!(c("a <= b"), c("a < b"));
    }

    #[test]
    fn weakens_strict_inequalities() {
        let Parsed::Ok(i) = parse_invariant("v.balance > amount") else { panic!() };
        let w = i.weakened().unwrap();
        assert_eq!((w.cmp, w.text.as_str()), (Cmp::Ge, "v.balance >= amount"));
    }

    #[test]
    fn skips_what_it_cannot_translate() {
        assert!(matches!(parse_invariant("size(v.items[]) == 3"), Parsed::Skipped { .. }));
        assert!(matches!(parse_invariant("v.owner < \"0xab\""), Parsed::Skipped { .. }));
    }
}
