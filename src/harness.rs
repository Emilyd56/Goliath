//! Generates a fuzzing harness for a Sui Move package: one `#[random_test]` that builds the package's objects with
//! its own constructors, then calls its public functions in a random order with random arguments and senders.
//!
//! Sui runs the test once per random seed (`--rand-num-iters`), and `--trace` writes one execution trace per
//! iteration. An abort ends that iteration (Move can't catch it); the trace still records the aborted call, and the
//! next run starts a fresh sequence.
//!
//! What the harness can drive, by parameter type:
//! - integers, `bool`: random values, mostly small (`% 16`, `% 1000`) with some full-range ones,
//! - `address`: one of three fixed addresses (the same pool as senders, so owner checks get exercised),
//! - `&TxContext` / `&mut TxContext`: a context whose sender is drawn from that pool,
//! - `&T` / `&mut T` for a package struct `T` that has a constructor: the sequence's object of that type.
//!
//! A constructor is a public function returning a package struct by value whose own parameters are all of the
//! above (except objects). Functions with any other parameter type are left out and listed in the report.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// A public function of the package, as written in its source.
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    pub module: String,
    pub name: String,
    /// (name, type) as written, e.g. ("v", "&mut Vault").
    pub params: Vec<(String, String)>,
    /// The return type as written, or "" for none.
    pub returns: String,
}

/// The package's structs, by module, and its public functions.
#[derive(Debug, Default)]
pub struct Package {
    pub name: String,
    pub structs: BTreeMap<String, Vec<String>>,
    pub functions: Vec<Function>,
}

/// Reads `sources/*.move` (not tests): module names, struct names and public function signatures.
pub fn read_package(dir: &Path, name: &str) -> Result<Package, String> {
    let mut pkg = Package { name: name.to_string(), ..Default::default() };
    let mut files: Vec<_> = std::fs::read_dir(dir.join("sources")).map_err(|e| format!("{}/sources: {e}", dir.display()))?.flatten().map(|e| e.path()).collect();
    files.sort();
    for path in files.into_iter().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("move")) {
        let src = strip_comments(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?);
        parse_module(&src, &mut pkg);
    }
    Ok(pkg)
}

fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find("//").into_iter().chain(rest.find("/*")).min() {
        out.push_str(&rest[..i]);
        if rest[i..].starts_with("//") {
            rest = rest[i..].find('\n').map_or("", |j| &rest[i + j..]);
        } else {
            rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
        }
    }
    out.push_str(rest);
    out
}

fn parse_module(src: &str, pkg: &mut Package) {
    let Some(module) = src.split("module ").nth(1).and_then(|r| r.split(|c| c == ';' || c == '{').next()).and_then(|m| m.trim().rsplit("::").next()) else { return };
    let module = module.trim().to_string();
    // Skip #[test_only] modules that live in sources/.
    if src.split("module ").next().is_some_and(|head| head.contains("#[test_only]")) {
        return;
    }
    for piece in src.split("struct ").skip(1) {
        let name: String = piece.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if !name.is_empty() {
            pkg.structs.entry(module.clone()).or_default().push(name);
        }
    }
    let mut rest = src;
    while let Some(i) = rest.find("public fun ") {
        let after = &rest[i + "public fun ".len()..];
        rest = after;
        // `public(package) fun` doesn't match "public fun ", so only truly public functions come through.
        let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let Some(open) = after.find('(') else { continue };
        if after[..open].contains('<') {
            continue; // generic functions need type arguments; left out for now
        }
        let Some(close) = matching_paren(after, open) else { continue };
        let params = split_top_level(&after[open + 1..close])
            .into_iter()
            .filter_map(|p| p.split_once(':').map(|(n, t)| (n.trim().trim_start_matches("mut ").to_string(), t.trim().to_string())))
            .collect();
        let tail = &after[close + 1..];
        let body = tail.find('{').unwrap_or(tail.len());
        let returns = tail[..body].trim().trim_start_matches(':').trim().to_string();
        pkg.functions.push(Function { module: module.clone(), name, params, returns });
    }
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in s.chars() {
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

const INTS: [&str; 6] = ["u8", "u16", "u32", "u64", "u128", "u256"];

/// The element count of a tuple type made only of integers, bools and addresses (`(u64, u64)` → 2).
pub fn tuple_of_plain(ty: &str) -> Option<usize> {
    let inner = ty.trim().strip_prefix('(')?.strip_suffix(')')?;
    let parts = split_top_level(inner);
    parts.iter().all(|p| INTS.contains(&p.trim()) || p.trim() == "bool" || p.trim() == "address").then_some(parts.len())
}

/// How the harness fills one parameter.
#[derive(Clone, Debug, PartialEq)]
enum Arg {
    Int(String),
    Bool,
    Address,
    Ctx { mutable: bool },
    Object { ty: String, mutable: bool },
}

fn classify(ty: &str, objects: &BTreeMap<String, String>) -> Option<Arg> {
    let t = ty.trim();
    if INTS.contains(&t) {
        return Some(Arg::Int(t.to_string()));
    }
    match t {
        "bool" => return Some(Arg::Bool),
        "address" => return Some(Arg::Address),
        _ => {}
    }
    let (mutable, inner) = if let Some(r) = t.strip_prefix("&mut ") { (true, r.trim()) } else if let Some(r) = t.strip_prefix('&') { (false, r.trim()) } else { return None };
    if inner == "TxContext" || inner.ends_with("::TxContext") {
        return Some(Arg::Ctx { mutable });
    }
    objects.contains_key(inner).then(|| Arg::Object { ty: inner.to_string(), mutable })
}

/// The harness source, and what it left out (function, reason).
pub fn generate(pkg: &Package) -> (String, Vec<(String, String)>) {
    let mut skipped = Vec::new();
    let structs: Vec<(&String, &String)> = pkg.structs.iter().flat_map(|(m, ss)| ss.iter().map(move |s| (m, s))).collect();
    let is_struct = |t: &str| structs.iter().any(|(_, s)| s.as_str() == t);
    // Constructors: return a package struct by value, take only plain arguments.
    let mut constructors: BTreeMap<String, &Function> = BTreeMap::new();
    let none = BTreeMap::new();
    for f in &pkg.functions {
        if is_struct(&f.returns) && !constructors.contains_key(&f.returns) && f.params.iter().all(|(_, t)| classify(t, &none).is_some()) {
            constructors.insert(f.returns.clone(), f);
        }
    }
    let objects: BTreeMap<String, String> = constructors.keys().enumerate().map(|(i, t)| (t.clone(), format!("o{i}"))).collect();
    let mut ops = Vec::new();
    for f in &pkg.functions {
        if constructors.get(&f.returns).is_some_and(|c| c.name == f.name && c.module == f.module) {
            continue;
        }
        let args: Option<Vec<Arg>> = f.params.iter().map(|(_, t)| classify(t, &objects)).collect();
        match args {
            Some(a) if !f.returns.starts_with('(') || tuple_of_plain(&f.returns).is_some() => ops.push((f, a)),
            Some(_) => skipped.push((format!("{}::{}", f.module, f.name), "returns a tuple holding an object".to_string())),
            None => skipped.push((format!("{}::{}", f.module, f.name), "has a parameter type the harness can't build".to_string())),
        }
    }

    let mut s = String::new();
    let _ = writeln!(s, "// Generated by goliath: random call sequences over {}'s public functions. Do not edit; regenerated each run.", pkg.name);
    let _ = writeln!(s, "#[test_only]\nmodule {}::goliath_fuzz;\n", pkg.name);
    let mut modules: Vec<&String> = pkg.functions.iter().map(|f| &f.module).collect();
    modules.sort();
    modules.dedup();
    for m in &modules {
        let _ = writeln!(s, "use {}::{};", pkg.name, m);
    }
    for (m, st) in &structs {
        if objects.contains_key(*st) {
            let _ = writeln!(s, "use {}::{}::{};", pkg.name, m, st);
        }
    }
    s.push_str(
        r#"
const STEPS: u64 = 12;

/// xorshift64: shifts and xor never abort, so the generator itself can't end a sequence.
fun next(state: &mut u64): u64 {
    let mut x = *state;
    x = x ^ (x << 13);
    x = x ^ (x >> 7);
    x = x ^ (x << 17);
    *state = x;
    x
}

/// Mostly small values (where edge cases live), sometimes huge ones. Huge stays below 2^52: Daikon reads integers as
/// signed 64-bit and fits linear equations in floating point, so larger values either can't be read or lose the
/// precision that equations like `balance == old + amount` need (seen on the toy vault: the equation vanished).
fun int(state: &mut u64): u64 {
    let r = next(state);
    let k = r % 8;
    if (k == 0) r >> 12 else if (k <= 2) r % 16 else r % 1000
}

fun addr(state: &mut u64): address {
    let k = next(state) % 3;
    if (k == 0) @0xA11CE else if (k == 1) @0xB0B else @0xCA401
}

fun ctx(state: &mut u64): TxContext {
    let sender = addr(state);
    tx_context::new_from_hint(sender, next(state) % 256, 0, 0, 0)
}
"#,
    );
    let render_args = |args: &[Arg], objs: &BTreeMap<String, String>| -> (Vec<String>, Vec<String>) {
        let mut pre = Vec::new();
        let mut call = Vec::new();
        for (i, a) in args.iter().enumerate() {
            match a {
                Arg::Int(t) if t == "u64" => call.push("int(&mut st)".to_string()),
                Arg::Int(t) if t == "u128" || t == "u256" => call.push(format!("(int(&mut st) as {t})")),
                Arg::Int(t) => call.push(format!("((int(&mut st) % 256) as {t})")),
                Arg::Bool => call.push("next(&mut st) % 2 == 0".to_string()),
                Arg::Address => call.push("addr(&mut st)".to_string()),
                Arg::Ctx { mutable } => {
                    pre.push(format!("let {}c{i} = ctx(&mut st);", if *mutable { "mut " } else { "" }));
                    call.push(if *mutable { format!("&mut c{i}") } else { format!("&c{i}") });
                }
                Arg::Object { ty, mutable } => {
                    let o = &objs[ty];
                    call.push(if *mutable { format!("&mut {o}") } else { format!("&{o}") });
                }
            }
        }
        (pre, call)
    };
    s.push_str("\n/// One random call sequence.\nfun sequence(seed: u64) {\n    let mut st = seed | 1;\n");
    for (ty, f) in &constructors {
        let args: Vec<Arg> = f.params.iter().map(|(_, t)| classify(t, &none).unwrap()).collect();
        let (pre, call) = render_args(&args, &objects);
        for p in pre {
            let _ = writeln!(s, "    {p}");
        }
        let _ = writeln!(s, "    let mut {} = {}::{}({});", objects[ty], f.module, f.name, call.join(", "));
    }
    s.push_str("    let mut i = 0;\n    while (i < STEPS) {\n");
    if ops.is_empty() {
        s.push_str("        i = STEPS;\n");
    } else {
        let _ = writeln!(s, "        let op = next(&mut st) % {};", ops.len());
        for (k, (f, args)) in ops.iter().enumerate() {
            let (pre, call) = render_args(args, &objects);
            let _ = writeln!(s, "        {}if (op == {k}) {{", if k == 0 { "" } else { "else " });
            for p in pre {
                let _ = writeln!(s, "            {p}");
            }
            let invocation = format!("{}::{}({})", f.module, f.name, call.join(", "));
            if f.returns.is_empty() {
                let _ = writeln!(s, "            {invocation};");
            } else if let Some(n) = tuple_of_plain(&f.returns) {
                let _ = writeln!(s, "            let ({}) = {invocation};", vec!["_"; n].join(", "));
            } else if is_struct(&f.returns) || f.returns.contains('<') {
                let _ = writeln!(s, "            std::unit_test::destroy({invocation});");
            } else {
                let _ = writeln!(s, "            let _ = {invocation};");
            }
            s.push_str("        }\n");
        }
        s.push_str("        ;\n");
    }
    s.push_str("        i = i + 1;\n    };\n");
    for o in objects.values() {
        let _ = writeln!(s, "    std::unit_test::destroy({o});");
    }
    s.push_str("}\n");
    // Many independent tests: an abort ends only its own test's iterations, so one `sui move test` run still yields
    // a sequence from every test.
    s.push_str("\n// Each test runs its own random sequences; an abort ends only that test.\n");
    for k in 0..TESTS {
        let _ = writeln!(s, "#[random_test]\nfun goliath_sequence_{k}(seed: u64) {{ sequence(seed ^ {}) }}", 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(k + 1));
    }
    (s, skipped)
}

/// Random tests per harness.
pub const TESTS: u64 = 32;

#[cfg(test)]
mod tests {
    use super::*;

    const VAULT: &str = r#"
/// A vault.
module toy_vault::vault;
public struct Vault has key, store { id: UID, owner: address, balance: u64, cap: u64 }
public fun new(cap: u64, ctx: &mut TxContext): Vault { abort 0 }
public fun deposit(v: &mut Vault, amount: u64) { }
public fun withdraw(v: &mut Vault, amount: u64, ctx: &TxContext): u64 { amount }
public(package) fun hidden(v: &mut Vault) { }
public fun generic<T>(v: &mut Vault, t: T) { }
public fun balance(v: &Vault): u64 { v.balance }
"#;

    fn pkg() -> Package {
        let mut p = Package { name: "toy_vault".into(), ..Default::default() };
        parse_module(&strip_comments(VAULT), &mut p);
        p
    }

    #[test]
    fn reads_public_functions_only() {
        let p = pkg();
        let names: Vec<&str> = p.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["new", "deposit", "withdraw", "balance"]);
        assert_eq!(p.functions[2].params, [("v".into(), "&mut Vault".into()), ("amount".into(), "u64".into()), ("ctx".into(), "&TxContext".into())]);
        assert_eq!(p.functions[2].returns, "u64");
        assert_eq!(p.structs["vault"], ["Vault"]);
    }

    #[test]
    fn harness_constructs_then_calls_every_operation() {
        let (src, skipped) = generate(&pkg());
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(src.contains("let mut o0 = vault::new(int(&mut st), &mut c1);"), "{src}");
        assert!(src.contains("vault::deposit(&mut o0, int(&mut st));"));
        assert!(src.contains("let _ = vault::withdraw(&mut o0, int(&mut st), &c2);"));
        assert!(src.contains("let _ = vault::balance(&o0);"));
        assert!(src.contains("let op = next(&mut st) % 3;"));
        assert!(src.contains("std::unit_test::destroy(o0);"));
        assert_eq!(src.matches("#[random_test]").count(), TESTS as usize);
        assert!(src.contains("fun goliath_sequence_0(seed: u64) { sequence(seed ^ "));
    }
}
