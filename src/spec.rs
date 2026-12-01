//! Turns Daikon's invariants into a Sui Prover spec package.
//!
//! Each function with post-state invariants gets one spec in a sibling package:
//!
//! ```move
//! #[mode(spec), ext(spec(prove, ignore_abort, target = toy_vault::vault::withdraw))]
//! fun withdraw_spec(v: &mut Vault, amount: u64, ctx: &TxContext): u64 {
//!     let old_v = clone!(v);
//!     let result = vault::withdraw(v, amount, ctx);
//!     ensures(result.to_int() == amount.to_int()); // goliath#3: return0 == orig(amount)
//!     result
//! }
//! ```
//!
//! `ignore_abort` makes the prover check what holds whenever the function returns, which is what Daikon's EXIT
//! invariants claim; abort conditions are a later stage. Every `ensures` sits on its own line with a `goliath#<id>`
//! tag, so a refuted line maps back to the candidate it came from.
//!
//! Names: `x.f` is read through the accessor `x.f()` (the package must have it; otherwise the candidate is skipped
//! with that reason), `orig(x.f)` through `old_x.f()` for a `&mut` argument, `return0` is `result`, `sender` is
//! `ctx.sender()`. Numbers are compared as unbounded integers (`.to_int()`), so a spec can't overflow.

use crate::harness::{Function, Package};
use crate::invariants::{Cmp, Invariant, Linear, Parsed, Point, Report, Term};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// What a candidate claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// After every call that returns (from Daikon's EXIT invariants): `ensures(...)` after the call.
    Ensures,
    /// Before every call that returns (from ENTER invariants), so the call aborts when it's false:
    /// `asserts(...)` before the call.
    Asserts,
}

/// A candidate condition, rendered.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub id: usize,
    pub kind: Kind,
    pub module: String,
    pub function: String,
    /// Daikon's text.
    pub daikon: String,
    /// The Move expression inside `ensures(...)` / `asserts(...)`.
    pub expr: String,
}

/// What was generated, and what was left out with the reason.
#[derive(Debug, Default)]
pub struct SpecSet {
    pub candidates: Vec<Candidate>,
    pub skipped: Vec<(String, String, String)>,
}

/// Move types of traced variables, by (module, function, point) then variable name. Read from the `.dtrace`.
pub type Types = BTreeMap<(String, String), BTreeMap<String, String>>;

/// Reads variable types from the declarations Goliath wrote into a `.dtrace` (all points of a function merged).
pub fn read_types(dtrace: &str) -> Types {
    let mut types = Types::new();
    let mut key: Option<(String, String)> = None;
    let mut var: Option<String> = None;
    for line in dtrace.lines() {
        if let Some(ppt) = line.strip_prefix("ppt ") {
            key = ppt.split(":::").next().and_then(|h| h.strip_suffix("()")).and_then(|h| h.rsplit_once('.')).map(|(m, f)| (m.replace('.', "::"), f.to_string()));
            var = None;
        } else if let Some(v) = line.strip_prefix("variable ") {
            var = Some(v.replace("\\_", " "));
        } else if let (Some(t), Some(k), Some(v)) = (line.strip_prefix("  dec-type "), &key, &var) {
            types.entry(k.clone()).or_default().insert(v.clone(), t.to_string());
        }
    }
    types
}

/// Builds candidates for every function: postconditions from EXIT invariants, abort conditions from ENTER ones.
pub fn candidates(pkg: &Package, report: &Report, types: &Types) -> SpecSet {
    let mut set = SpecSet::default();
    for ((module_path, function), inv) in report {
        let module = module_path.rsplit("::").next().unwrap_or(module_path).to_string();
        let Some(f) = pkg.functions.iter().find(|f| f.module == module && &f.name == function) else { continue };
        let tys = types.get(&(module_path.clone(), function.clone())).cloned().unwrap_or_default();
        for (point, kind) in [(Point::Exit, Kind::Ensures), (Point::Enter, Kind::Asserts)] {
            // Plain invariants first, so of two restatements of one fact the one without recorded sums is kept.
            let mut invs: Vec<&Invariant> = inv.points.get(&point).into_iter().flatten().filter_map(|p| if let Parsed::Ok(i) = p { Some(i) } else { None }).collect();
            invs.sort_by_key(|i| i.text.contains("sum("));
            let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            for original in invs {
                // Restatements (Daikon often writes one fact several ways once sums are recorded) are dropped.
                if !seen.insert(original.canonical()) {
                    continue;
                }
                // After a call, recorded sums matter in equations (Daikon may write `spent == orig(sum(amount,spent))`
                // instead of the plain three-term one); inequalities over them only follow from the plain facts.
                if kind == Kind::Ensures && original.text.contains("sum(") && !matches!(original.cmp, Cmp::Eq | Cmp::Ne) {
                    continue;
                }
                if original.trivially_true() {
                    set.skipped.push((format!("{module}::{function}"), original.text.clone(), "true for any unsigned values".into()));
                    continue;
                }
                // A strict inequality also gets its non-strict twin: the fuzzer may simply never have hit the boundary
                // (withdrawing the whole balance), and the prover keeps whichever is true.
                // (The twin is skipped when it says nothing: `a < a + b` means b > 0, but `a <= a + b` is always true.)
                let twin = original.weakened().filter(|w| !w.trivially_true() && seen.insert(w.canonical()));
                for i in std::iter::once(original.clone()).chain(twin) {
                    match render(&i, f, pkg, &tys) {
                        Ok(expr) if is_tautology(&expr) => set.skipped.push((format!("{module}::{function}"), i.text.clone(), "always true (an immutable reference doesn't change)".into())),
                        Ok(expr) => {
                            let id = set.candidates.len() + 1;
                            set.candidates.push(Candidate { id, kind, module: module.clone(), function: function.clone(), daikon: i.text.clone(), expr });
                        }
                        Err(why) => set.skipped.push((format!("{module}::{function}"), i.text.clone(), why)),
                    }
                }
            }
        }
    }
    // A function other specs read through (`v.balance()`) gets no spec of its own: the prover would use that spec as
    // the accessor's summary, the specs would depend on each other, and its invariants only restate the accessor.
    let accessors: Vec<String> = pkg.functions.iter().map(|f| f.name.clone()).filter(|n| set.candidates.iter().any(|c| c.expr.contains(&format!(".{n}()")))).collect();
    let (keep, drop): (Vec<Candidate>, Vec<Candidate>) = set.candidates.drain(..).partition(|c| !accessors.contains(&c.function));
    for c in drop {
        set.skipped.push((format!("{}::{}", c.module, c.function), c.daikon, "an accessor other specs read through".into()));
    }
    set.candidates = keep;
    set
}

/// `X == X`, `X.lte(X)`, `X.gte(X)`.
fn is_tautology(expr: &str) -> bool {
    if let Some((a, b)) = expr.split_once(" == ") {
        return a == b;
    }
    for m in [".lte(", ".gte("] {
        if let Some((a, b)) = expr.split_once(m) {
            return b.strip_suffix(')') == Some(a);
        }
    }
    false
}

/// The Move expression for one term, and whether it is an address.
fn term_expr(t: &Term, f: &Function, pkg: &Package, tys: &BTreeMap<String, String>) -> Result<(String, bool), String> {
    let ty = tys.get(&t.name).map(String::as_str).unwrap_or("u64");
    let is_addr = ty == "address";
    if ty == "bool" || ty == "vector" {
        return Err(format!("{} is a {ty}; Goliath translates numbers and addresses so far", t.name));
    }
    if t.name == "sender" {
        let ctx = f.params.iter().find(|(_, ty)| ty.contains("TxContext")).ok_or("sender without a TxContext parameter")?;
        return Ok((format!("{}.sender()", ctx.0), true));
    }
    let (head, field) = match t.name.split_once('.') {
        Some((h, rest)) => (h, Some(rest)),
        None => (t.name.as_str(), None),
    };
    let base = if let Some(i) = head.strip_prefix("return").and_then(|n| n.parse::<usize>().ok()) {
        if t.orig {
            return Err("orig() of a return value".into());
        }
        // One return value is `result`; a tuple (of any types: a spec may return objects) is destructured into `result0`, `result1`, ...
        if crate::harness::tuple_arity(&f.returns).is_some() { format!("result{i}") } else { "result".to_string() }
    } else {
        let (pname, pty) = f.params.iter().find(|(n, _)| n == head).ok_or_else(|| format!("{head} is not a parameter of {}", f.name))?;
        let mutable = pty.starts_with("&mut ");
        let by_ref = pty.starts_with('&');
        if !by_ref && field.is_some() {
            return Err(format!("{head} is passed by value; its fields aren't readable after the call"));
        }
        if t.orig && mutable { format!("old_{pname}") } else { pname.clone() }
    };
    let Some(field) = field else { return Ok((base, is_addr)) };
    if field.contains('.') {
        return Err(format!("{} is a nested field; Goliath reads one level through accessors", t.name));
    }
    // The struct this field belongs to: the parameter's type, or the function's return type.
    let owner_ty = if head == "return0" { f.returns.clone() } else { f.params.iter().find(|(n, _)| n == head).map(|(_, t)| t.trim_start_matches("&mut ").trim_start_matches('&').trim().to_string()).unwrap_or_default() };
    // Sui's Balance<T> and Coin<T> read their amount through `.value()`.
    let bare = owner_ty.rsplit("::").next().unwrap_or(&owner_ty);
    if field == "value" && (bare.starts_with("Balance<") || bare.starts_with("Coin<")) {
        return Ok((format!("{base}.value()"), false));
    }
    let has_accessor = pkg.functions.iter().any(|g| g.name == field && g.params.len() == 1 && g.params[0].1.trim_start_matches('&').trim() == owner_ty);
    if !has_accessor {
        return Err(format!("reading {field} needs a public accessor `{field}(&{owner_ty})` (or a #[test_only] one)"));
    }
    Ok((format!("{base}.{field}()"), is_addr))
}

fn render(i: &Invariant, f: &Function, pkg: &Package, tys: &BTreeMap<String, String>) -> Result<String, String> {
    let side = |l: &Linear| -> Result<(String, bool), String> {
        if let Some(s) = &l.string {
            return Ok((format!("@{}", s), true));
        }
        let mut addr = false;
        let mut parts = Vec::new();
        for (coef, t) in &l.terms {
            let (e, is_addr) = term_expr(t, f, pkg, tys)?;
            addr |= is_addr;
            parts.push((*coef, e, is_addr));
        }
        if addr {
            // Addresses: a single plain term only.
            return match parts.as_slice() {
                [(1, e, true)] if l.constant == 0 => Ok((e.clone(), true)),
                _ => Err("arithmetic on an address".into()),
            };
        }
        let int = |e: &str| format!("{e}.to_int()");
        let lit = |n: i128| format!("{}u256.to_int()", n.unsigned_abs());
        let mut acc: Option<String> = None;
        for (coef, e, _) in &parts {
            let mut x = int(e);
            if coef.abs() != 1 {
                x = format!("{x}.mul({})", lit(*coef));
            }
            acc = Some(match (acc, *coef > 0) {
                (None, true) => x,
                (None, false) => format!("{}.sub({x})", lit(0)),
                (Some(a), true) => format!("{a}.add({x})"),
                (Some(a), false) => format!("{a}.sub({x})"),
            });
        }
        let mut out = acc.unwrap_or_else(|| lit(l.constant.max(0)));
        if !parts.is_empty() && l.constant > 0 {
            out = format!("{out}.add({})", lit(l.constant));
        } else if l.constant < 0 {
            out = format!("{out}.sub({})", lit(l.constant));
        }
        Ok((out, false))
    };
    let (a, a_addr) = side(&i.lhs)?;
    let (b, b_addr) = side(&i.rhs)?;
    if a_addr != b_addr {
        return Err("compares an address with a number".into());
    }
    if a_addr && !matches!(i.cmp, Cmp::Eq | Cmp::Ne) {
        return Err("orders addresses (only equality means anything for them)".into());
    }
    Ok(match i.cmp {
        Cmp::Eq => format!("{a} == {b}"),
        Cmp::Ne => format!("{a} != {b}"),
        Cmp::Lt => format!("{a}.lt({b})"),
        Cmp::Le => format!("{a}.lte({b})"),
        Cmp::Gt => format!("{a}.gt({b})"),
        Cmp::Ge => format!("{a}.gte({b})"),
    })
}

/// The spec package's files: `Move.toml` and one source per module, using only the candidates in `keep`.
/// A function for which `checks_aborts(module, function)` is true gets its `asserts` and no `ignore_abort`, so the
/// prover checks that it aborts exactly when one of them is false; otherwise it keeps `ignore_abort` and only its
/// `ensures`.
/// `prelude(module, function)` gives statements to open a spec with (ghost declarations the prover asked for).
pub fn package_files(
    pkg: &Package,
    package_path: &str,
    set: &SpecSet,
    keep: &dyn Fn(&Candidate) -> bool,
    checks_aborts: &dyn Fn(&str, &str) -> bool,
    prelude: &dyn Fn(&str, &str) -> Vec<String>,
) -> Vec<(String, String)> {
    let specs = format!("{}_specs", pkg.name);
    let toml = format!("[package]\nname = \"{specs}\"\nedition = \"2024\"\n\n[dependencies]\n{} = {{ local = \"{package_path}\" }}\n\n[addresses]\n{specs} = \"0x0\"\n", pkg.name);
    let mut files = vec![("Move.toml".to_string(), toml)];
    let mut by_module: BTreeMap<&str, Vec<&Candidate>> = BTreeMap::new();
    for c in set.candidates.iter().filter(|c| keep(c)) {
        by_module.entry(&c.module).or_default().push(c);
    }
    for (module, cands) in by_module {
        let mut s = String::new();
        let _ = writeln!(s, "// Generated by goliath from fuzzing traces: every condition below was observed by Daikon and kept\n// only if the Sui Prover proved it. Tags (goliath#N) match the report.\nmodule {specs}::{module}_specs;\n");
        // Filled in below with the prover functions this file uses (an unused import fails the build).
        s.push_str("use prover::prover::{__IMPORTS__};\n");
        let structs = pkg.structs.get(module).cloned().unwrap_or_default();
        let _ = writeln!(s, "use {}::{}::{{Self{}}};", pkg.name, module, structs.iter().map(|t| format!(", {t}")).collect::<String>());
        // The module's own imports, so the types in its signatures (HireTree, Balance<T>, Clock...) resolve here too.
        for u in pkg.uses.get(module).into_iter().flatten() {
            let _ = writeln!(s, "{u}");
        }
        s.push('\n');
        let mut by_fn: BTreeMap<&str, Vec<&Candidate>> = BTreeMap::new();
        for c in cands {
            by_fn.entry(&c.function).or_default().push(c);
        }
        for (fname, cs) in by_fn {
            let Some(f) = pkg.functions.iter().find(|f| f.module == module && f.name == fname) else { continue };
            let aborts = checks_aborts(module, fname);
            let asserts: Vec<&&Candidate> = cs.iter().filter(|c| c.kind == Kind::Asserts).collect();
            let ensures: Vec<&&Candidate> = cs.iter().filter(|c| c.kind == Kind::Ensures).collect();
            if ensures.is_empty() && (!aborts || asserts.is_empty()) {
                continue; // nothing this spec would check
            }
            let params = f.params.iter().map(|(n, t)| format!("{n}: {t}")).collect::<Vec<_>>().join(", ");
            let ret = if f.returns.is_empty() { String::new() } else { format!(": {}", f.returns) };
            let flags = if aborts { "prove" } else { "prove, ignore_abort" };
            let _ = writeln!(s, "#[mode(spec), ext(spec({flags}, target = {}::{}::{}))]", pkg.name, module, fname);
            let _ = writeln!(s, "fun {fname}_spec{}({params}){ret} {{", f.type_params);
            for p in prelude(module, fname) {
                let _ = writeln!(s, "    {p}");
            }
            if aborts {
                for c in &asserts {
                    let _ = writeln!(s, "    asserts({}); // goliath#{}: {}", c.expr, c.id, c.daikon);
                }
            }
            for (n, t) in &f.params {
                if t.starts_with("&mut ") && !t.contains("TxContext") {
                    let _ = writeln!(s, "    let old_{n} = clone!({n});");
                }
            }
            let args = f.params.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ");
            let tuple = crate::harness::tuple_arity(&f.returns).map(|n| (0..n).map(|i| format!("result{i}")).collect::<Vec<_>>().join(", "));
            // Generic calls name their type arguments: a type parameter may appear only in the return type.
            let call = format!("{module}::{fname}{}({args})", f.type_args());
            if f.returns.is_empty() {
                let _ = writeln!(s, "    {call};");
            } else if let Some(names) = &tuple {
                let _ = writeln!(s, "    let ({names}) = {call};");
            } else {
                let _ = writeln!(s, "    let result = {call};");
            }
            for c in &ensures {
                let _ = writeln!(s, "    ensures({}); // goliath#{}: {}", c.expr, c.id, c.daikon);
            }
            if let Some(names) = &tuple {
                let _ = writeln!(s, "    ({names})");
            } else if !f.returns.is_empty() {
                s.push_str("    result\n");
            }
            s.push_str("}\n\n");
        }
        let used: Vec<&str> = [("asserts", "    asserts("), ("ensures", "    ensures("), ("clone", "clone!(")].into_iter().filter(|(_, needle)| s.contains(needle)).map(|(name, _)| name).collect();
        let s = s.replace("use prover::prover::{__IMPORTS__};\n", &if used.is_empty() { String::new() } else { format!("use prover::prover::{{{}}};\n", used.join(", ")) });
        files.push((format!("sources/{module}_specs.move"), s));
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invariants::parse_invariant;

    fn pkg() -> Package {
        let f = |name: &str, params: &[(&str, &str)], returns: &str| Function {
            module: "vault".into(),
            name: name.into(),
            type_params: String::new(),
            params: params.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect(),
            returns: returns.into(),
        };
        let mut p = Package { name: "toy_vault".into(), ..Default::default() };
        p.structs.insert("vault".into(), vec!["Vault".into()]);
        p.functions = vec![
            f("new", &[("cap", "u64"), ("ctx", "&mut TxContext")], "Vault"),
            f("withdraw", &[("v", "&mut Vault"), ("amount", "u64"), ("ctx", "&TxContext")], "u64"),
            f("balance", &[("v", "&Vault")], "u64"),
            f("owner", &[("v", "&Vault")], "address"),
        ];
        p
    }

    fn tys() -> BTreeMap<String, String> {
        [("v.owner", "address"), ("sender", "address"), ("return0.owner", "address")].into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    fn r(text: &str, f: &str) -> Result<String, String> {
        let Parsed::Ok(i) = parse_invariant(text) else { panic!("{text}") };
        let p = pkg();
        let func = p.functions.iter().find(|x| x.name == f).unwrap().clone();
        render(&i, &func, &p, &tys())
    }

    #[test]
    fn a_tuple_of_objects_is_destructured() {
        assert_eq!(crate::harness::tuple_arity("(Pass<Q>, Setup)"), Some(2));
        assert_eq!(crate::harness::tuple_arity("(Table<u64, vector<u8>>, bool, u64)"), Some(3));
        assert_eq!(crate::harness::tuple_arity("Pass<Q>"), None);
    }

    #[test]
    fn renders_the_vault_rules() {
        assert_eq!(r("return0 == orig(amount)", "withdraw").unwrap(), "result.to_int() == amount.to_int()");
        assert_eq!(r("v.balance + return0 - orig(v.balance) == 0", "withdraw").unwrap(), "v.balance().to_int().add(result.to_int()).sub(old_v.balance().to_int()) == 0u256.to_int()");
        assert_eq!(r("v.owner == orig(sender)", "withdraw").unwrap(), "v.owner() == ctx.sender()");
        assert_eq!(r("v.owner == orig(v.owner)", "withdraw").unwrap(), "v.owner() == old_v.owner()");
        assert_eq!(r("return0.owner == orig(sender)", "new").unwrap(), "result.owner() == ctx.sender()");
        assert_eq!(r("v.balance < orig(v.balance)", "withdraw").unwrap(), "v.balance().to_int().lt(old_v.balance().to_int())");
    }

    #[test]
    fn refuses_what_it_cannot_express() {
        assert!(r("v.cap == orig(v.cap)", "withdraw").unwrap_err().contains("accessor `cap(&Vault)`"));
        assert!(r("v.owner == orig(amount)", "withdraw").is_err());
    }

    #[test]
    fn reads_types_back_from_a_dtrace() {
        let t = read_types("ppt toy_vault.vault.withdraw():::ENTER\nppt-type enter\nvariable v.owner\n  var-kind variable\n  dec-type address\n  rep-type java.lang.String\n");
        assert_eq!(t[&("toy_vault::vault".to_string(), "withdraw".to_string())]["v.owner"], "address");
    }

    #[test]
    fn writes_a_spec_package() {
        let p = pkg();
        let mut set = SpecSet::default();
        set.candidates.push(Candidate { id: 1, kind: Kind::Ensures, module: "vault".into(), function: "withdraw".into(), daikon: "return0 == orig(amount)".into(), expr: "result.to_int() == amount.to_int()".into() });
        let files = package_files(&p, "../toy_vault", &set, &|_| true, &|_, _| false, &|_, _| vec![]);
        assert!(files[0].1.contains("toy_vault = { local = \"../toy_vault\" }"));
        let src = &files[1].1;
        assert!(src.contains("#[mode(spec), ext(spec(prove, ignore_abort, target = toy_vault::vault::withdraw))]"));
        assert!(src.contains("fun withdraw_spec(v: &mut Vault, amount: u64, ctx: &TxContext): u64 {\n    let old_v = clone!(v);\n    let result = vault::withdraw(v, amount, ctx);\n    ensures(result.to_int() == amount.to_int()); // goliath#1: return0 == orig(amount)\n    result\n}"), "{src}");
        assert!(src.contains("use toy_vault::vault::{Self, Vault};"));
    }

    #[test]
    fn an_abort_checking_spec_puts_asserts_first_and_drops_ignore_abort() {
        let p = pkg();
        let mut set = SpecSet::default();
        set.candidates.push(Candidate { id: 1, kind: Kind::Ensures, module: "vault".into(), function: "withdraw".into(), daikon: "return0 == orig(amount)".into(), expr: "result.to_int() == amount.to_int()".into() });
        set.candidates.push(Candidate { id: 2, kind: Kind::Asserts, module: "vault".into(), function: "withdraw".into(), daikon: "v.owner == sender".into(), expr: "v.owner() == ctx.sender()".into() });
        let checked = package_files(&p, "..", &set, &|_| true, &|_, _| true, &|_, _| vec![]);
        let src = &checked[1].1;
        assert!(src.contains("ext(spec(prove, target = toy_vault::vault::withdraw))]\nfun withdraw_spec(v: &mut Vault, amount: u64, ctx: &TxContext): u64 {\n    asserts(v.owner() == ctx.sender()); // goliath#2: v.owner == sender\n    let old_v = clone!(v);"), "{src}");
        // Without abort checking the asserts are left out and ignore_abort stays.
        let unchecked = package_files(&p, "..", &set, &|_| true, &|_, _| false, &|_, _| vec![]);
        assert!(unchecked[1].1.contains("spec(prove, ignore_abort,") && !unchecked[1].1.contains("asserts(v.owner"));
    }
}
