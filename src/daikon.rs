//! Writes recorded Move calls in Daikon's input format (`.dtrace` with inline declarations, format 2.0).
//!
//! Each function gets up to three program points:
//! - `ENTER`: arguments and the readable state before a call that returned normally,
//! - `EXIT0`: the same variables after that call, plus its return values (Daikon pairs it with the ENTER by nonce,
//!   so it can relate post-state to pre-state as `orig(x)`),
//! - `ABORT`: arguments, pre-state and the abort code of a call that aborted. It's a separate point so that inputs
//!   which fail never weaken what Daikon infers about successful calls.
//!
//! Daikon reads integers as signed 64-bit. Move's u64/u128/u256 values above `i64::MAX` are written as
//! `nonsensical` (Daikon's "no value") and counted in [`DtraceWriter::out_of_range`], never wrapped.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// One observed value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Any Move integer (u8..u256 fit in i128 only up to u128/2; larger ones arrive as `Big`).
    Int(i128),
    /// An integer too large for i128 (u256), kept as decimal text.
    Big(String),
    Bool(bool),
    /// An address, as 0x-prefixed hex. Daikon treats it as a string, so equality invariants still work.
    Address(String),
    /// A vector of integers.
    IntVec(Vec<i128>),
    /// No value here (e.g. a field of an object that didn't exist yet).
    Missing,
}

/// What a variable's type looks like to Daikon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rep {
    Int,
    Bool,
    Str,
    IntArray,
}

impl Rep {
    fn daikon(self) -> &'static str {
        match self {
            Rep::Int | Rep::Bool => "int",
            Rep::Str => "java.lang.String",
            Rep::IntArray => "int[]",
        }
    }
}

/// How a variable relates to the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A function parameter.
    Param,
    /// A field of another variable (`v.balance` has enclosing `v`).
    Field { enclosing: String, field: String },
    /// A return value.
    Return,
}

/// A variable declaration at a program point.
#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    /// The name invariants will use, e.g. `amount`, `v.balance`, `return0`.
    pub name: String,
    /// The Move type, e.g. `u64`, `address`, `0x0::vault::Vault`.
    pub move_type: String,
    pub rep: Rep,
    pub kind: Kind,
}

/// A function's program points share one name stem: `<package>.<module>.<function>()`.
fn ppt_stem(module: &str, function: &str) -> String {
    format!("{}.{}()", module.replace("::", "."), function)
}

/// Escapes a name for a declaration line: blanks become `\_`, backslashes `\\`.
fn escape_name(s: &str) -> String {
    s.replace('\\', "\\\\").replace(' ', "\\_")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Point {
    Enter,
    Exit,
    Abort,
}

impl Point {
    fn suffix(self) -> &'static str {
        match self {
            Point::Enter => ":::ENTER",
            Point::Exit => ":::EXIT0",
            Point::Abort => ":::ABORT",
        }
    }
}

/// Accumulates declarations and samples, and renders one `.dtrace` text.
#[derive(Default)]
pub struct DtraceWriter {
    /// Declared points, by full point name: the variables in declaration order.
    declared: BTreeMap<String, Vec<Var>>,
    out: String,
    nonce: u64,
    /// Values written as `nonsensical` because they don't fit in a signed 64-bit integer.
    pub out_of_range: u64,
}

impl DtraceWriter {
    pub fn new() -> Self {
        let mut w = Self::default();
        w.out.push_str("decl-version 2.0\nvar-comparability none\n\n");
        w
    }

    /// Records a call that returned normally: `pre` are parameters and readable state before it, `post` the same
    /// variables after it, `returns` its return values.
    pub fn record_return(
        &mut self,
        module: &str,
        function: &str,
        pre: &[(Var, Value)],
        post: &[(Var, Value)],
        returns: &[(Var, Value)],
    ) -> Result<(), String> {
        self.nonce += 1;
        let nonce = self.nonce;
        let stem = ppt_stem(module, function);
        self.sample(&stem, Point::Enter, nonce, pre.iter())?;
        self.sample(&stem, Point::Exit, nonce, post.iter().chain(returns.iter()))
    }

    /// Records a call that aborted: its parameters and readable state before the call, and the abort code (`None`
    /// for a VM failure with no code, such as an arithmetic overflow).
    pub fn record_abort(&mut self, module: &str, function: &str, pre: &[(Var, Value)], code: Option<u64>) -> Result<(), String> {
        self.nonce += 1;
        let nonce = self.nonce;
        let stem = ppt_stem(module, function);
        let code_var = Var { name: "abort_code".into(), move_type: "u64".into(), rep: Rep::Int, kind: Kind::Return };
        let code_val = code.map_or(Value::Missing, |c| Value::Int(c as i128));
        self.sample(&stem, Point::Abort, nonce, pre.iter().chain(std::iter::once(&(code_var, code_val))))
    }

    fn sample<'a>(
        &mut self,
        stem: &str,
        point: Point,
        nonce: u64,
        vars: impl Iterator<Item = &'a (Var, Value)>,
    ) -> Result<(), String> {
        let vars: Vec<&(Var, Value)> = vars.collect();
        let name = format!("{stem}{}", point.suffix());
        match self.declared.get(&name) {
            Some(decl) => {
                let same = decl.len() == vars.len() && decl.iter().zip(&vars).all(|(d, (v, _))| d == v);
                if !same {
                    return Err(format!("{name}: variables differ from its first sample; every sample must declare the same variables in the same order"));
                }
            }
            None => {
                self.declare(&name, point, &vars);
                self.declared.insert(name.clone(), vars.iter().map(|(v, _)| v.clone()).collect());
            }
        }
        let _ = writeln!(self.out, "{name}\nthis_invocation_nonce\n{nonce}");
        for (var, value) in vars {
            let (text, modified) = self.render(value);
            let _ = writeln!(self.out, "{}\n{text}\n{modified}", escape_name(&var.name));
        }
        self.out.push('\n');
        Ok(())
    }

    fn declare(&mut self, name: &str, point: Point, vars: &[&(Var, Value)]) {
        let ppt_type = match point {
            Point::Enter => "enter",
            Point::Exit => "subexit",
            Point::Abort => "point",
        };
        let _ = writeln!(self.out, "ppt {}\nppt-type {ppt_type}", escape_name(name));
        for (var, _) in vars {
            let _ = writeln!(self.out, "variable {}", escape_name(&var.name));
            match &var.kind {
                Kind::Param => self.out.push_str("  var-kind variable\n  flags is_param\n"),
                // Declared as plain variables: a field would need its enclosing object declared too (with an identity
                // value per sample), and invariants only need the field's value. The name keeps the `v.balance` form.
                Kind::Field { .. } => self.out.push_str("  var-kind variable\n"),
                Kind::Return => self.out.push_str("  var-kind return\n"),
            }
            if var.rep == Rep::IntArray {
                self.out.push_str("  array 1\n");
            }
            let _ = writeln!(self.out, "  dec-type {}\n  rep-type {}", escape_name(&var.move_type), var.rep.daikon());
        }
        self.out.push('\n');
    }

    fn render(&mut self, value: &Value) -> (String, u8) {
        let fits = |i: i128| i >= i64::MIN as i128 && i <= i64::MAX as i128;
        match value {
            Value::Int(i) if fits(*i) => (i.to_string(), 1),
            Value::Bool(b) => ((*b as u8).to_string(), 1),
            Value::Address(a) => (format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")), 1),
            Value::IntVec(xs) if xs.iter().all(|x| fits(*x)) => {
                let items: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
                (format!("[{}]", items.join(" ")), 1)
            }
            Value::Missing => ("nonsensical".into(), 2),
            Value::Int(_) | Value::Big(_) | Value::IntVec(_) => {
                self.out_of_range += 1;
                ("nonsensical".into(), 2)
            }
        }
    }

    /// The finished `.dtrace` text.
    pub fn finish(self) -> String {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(name: &str, t: &str, rep: Rep) -> Var {
        Var { name: name.into(), move_type: t.into(), rep, kind: Kind::Param }
    }
    fn field(enclosing: &str, f: &str, t: &str, rep: Rep) -> Var {
        Var { name: format!("{enclosing}.{f}"), move_type: t.into(), rep, kind: Kind::Field { enclosing: enclosing.into(), field: f.into() } }
    }

    #[test]
    fn a_returning_call_writes_a_matched_enter_and_exit() {
        let mut w = DtraceWriter::new();
        let amount = param("amount", "u64", Rep::Int);
        let bal = field("v", "balance", "u64", Rep::Int);
        let ret = Var { name: "return0".into(), move_type: "u64".into(), rep: Rep::Int, kind: Kind::Return };
        w.record_return(
            "toy_vault::vault",
            "withdraw",
            &[(amount.clone(), Value::Int(3)), (bal.clone(), Value::Int(10))],
            &[(amount, Value::Int(3)), (bal, Value::Int(7))],
            &[(ret, Value::Int(3))],
        )
        .unwrap();
        let t = w.finish();
        assert!(t.starts_with("decl-version 2.0\n"));
        assert!(t.contains("ppt toy_vault.vault.withdraw():::ENTER\nppt-type enter\n"));
        assert!(t.contains("ppt toy_vault.vault.withdraw():::EXIT0\nppt-type subexit\n"));
        assert!(t.contains("toy_vault.vault.withdraw():::ENTER\nthis_invocation_nonce\n1\namount\n3\n1\nv.balance\n10\n1\n"));
        assert!(t.contains("toy_vault.vault.withdraw():::EXIT0\nthis_invocation_nonce\n1\namount\n3\n1\nv.balance\n7\n1\nreturn0\n3\n1\n"));
        assert!(t.contains("variable v.balance\n  var-kind variable\n"));
    }

    #[test]
    fn points_are_declared_once() {
        let mut w = DtraceWriter::new();
        let a = param("amount", "u64", Rep::Int);
        for i in 0..3 {
            w.record_return("m::n", "f", &[(a.clone(), Value::Int(i))], &[(a.clone(), Value::Int(i))], &[]).unwrap();
        }
        let t = w.finish();
        assert_eq!(t.matches("ppt m.n.f():::ENTER\n").count(), 1);
        assert_eq!(t.matches("m.n.f():::ENTER\nthis_invocation_nonce").count(), 3);
    }

    #[test]
    fn an_abort_goes_to_its_own_point_with_the_code() {
        let mut w = DtraceWriter::new();
        w.record_abort("m::n", "f", &[(param("amount", "u64", Rep::Int), Value::Int(99))], Some(3)).unwrap();
        let t = w.finish();
        assert!(t.contains("ppt m.n.f():::ABORT\nppt-type point\n"));
        assert!(t.contains("abort_code\n3\n1\n"));
        assert!(!t.contains(":::ENTER"));
    }

    #[test]
    fn values_beyond_i64_are_nonsensical_and_counted() {
        let mut w = DtraceWriter::new();
        let a = param("x", "u64", Rep::Int);
        w.record_return("m::n", "f", &[(a.clone(), Value::Int(u64::MAX as i128))], &[(a, Value::Int(1))], &[]).unwrap();
        assert_eq!(w.out_of_range, 1);
        assert!(w.finish().contains("x\nnonsensical\n2\n"));
    }

    #[test]
    fn a_sample_with_different_variables_is_refused() {
        let mut w = DtraceWriter::new();
        w.record_return("m::n", "f", &[(param("a", "u64", Rep::Int), Value::Int(1))], &[], &[]).unwrap();
        assert!(w.record_return("m::n", "f", &[(param("b", "u64", Rep::Int), Value::Int(1))], &[], &[]).is_err());
    }

    #[test]
    fn addresses_and_bools_render_as_daikon_expects() {
        let mut w = DtraceWriter::new();
        let o = param("owner", "address", Rep::Str);
        let b = param("ok", "bool", Rep::Bool);
        w.record_return("m::n", "f", &[(o.clone(), Value::Address("0xab".into())), (b.clone(), Value::Bool(true))], &[(o, Value::Address("0xab".into())), (b, Value::Bool(true))], &[]).unwrap();
        let t = w.finish();
        assert!(t.contains("owner\n\"0xab\"\n1\nok\n1\n1\n"));
        assert!(t.contains("dec-type address\n  rep-type java.lang.String\n"));
    }
}
