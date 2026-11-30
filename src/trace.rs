//! Turns Sui Move execution traces (`sui move test --trace`, files `traces/*.json.zst`) into Daikon samples.
//!
//! A trace is one JSON event per line. Goliath follows the call frames of the package's own modules:
//! - `OpenFrame`: the call's arguments; a `&mut`/`&` argument carries a snapshot of the object it points to,
//! - `Effect.Write` on a location rooted at a `&mut` argument: `root_value_after_write` is the object after the write,
//! - `CloseFrame`: the call returned, with its return values,
//! - `Effect.ExecutionError` while a frame is open: the call aborted (an `ABORT` instruction pops its code first).
//!
//! Values are flattened one level: `amount`, `v.balance`, `v.reserve.value` (a field that wraps a single primitive,
//! like `Balance { value }`), `return0`, `return0.owner`. A `TxContext` argument becomes `sender`. Object ids (`UID`)
//! are left out: they are unique per object and would only produce noise.

use crate::daikon::{DtraceWriter, Kind, Rep, Value, Var};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The parameter names of the package's functions, by (module name, function name).
#[derive(Debug, Default)]
pub struct Signatures {
    pub params: BTreeMap<(String, String), Vec<String>>,
    /// The package's module names, without test-only modules.
    pub modules: BTreeSet<String>,
    /// The module path prefix used in program point names (the package name, e.g. `toy_vault`).
    pub package: String,
}

impl Signatures {
    /// Reads `build/<package>/debug_info/*.json` (written by `sui move build`/`test`) and the sources it points at.
    /// Each function's `definition_location` is the byte span of its name in the source file.
    pub fn load(package_dir: &Path, package: &str) -> Result<Self, String> {
        let dir = package_dir.join("build").join(package).join("debug_info");
        let mut sig = Signatures { package: package.to_string(), ..Default::default() };
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e} (build the package first)", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let info: Json = serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let source_path = info["from_file_path"].as_str().unwrap_or_default();
            // Test-only modules (the package's tests/ directory) are harnesses, not code to specify.
            if source_path.contains("/tests/") {
                continue;
            }
            // `module_name` is `[address, name]`.
            let Some(module) = info["module_name"].get(1).and_then(Json::as_str).or_else(|| info["module_name"].as_str()) else { continue };
            let source = std::fs::read(source_path).or_else(|_| std::fs::read(package_dir.join(source_path))).map_err(|e| format!("{source_path}: {e}"))?;
            sig.modules.insert(module.to_string());
            for f in info["function_map"].as_object().into_iter().flatten().map(|(_, f)| f) {
                let (Some(start), Some(end)) = (f["definition_location"]["start"].as_u64(), f["definition_location"]["end"].as_u64()) else { continue };
                let Some(name) = source.get(start as usize..end as usize).and_then(|b| std::str::from_utf8(b).ok()) else { continue };
                let params = f["parameters"].as_array().into_iter().flatten()
                    .filter_map(|p| p[0].as_str())
                    .map(|p| p.split('#').next().unwrap_or(p).to_string())
                    .collect();
                sig.params.insert((module.to_string(), name.to_string()), params);
            }
        }
        if sig.modules.is_empty() {
            return Err(format!("no modules found in {}", dir.display()));
        }
        Ok(sig)
    }
}

/// What converting traces produced, besides the samples themselves.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub returned: u64,
    pub aborted: u64,
    /// Samples dropped because their variables didn't match the first sample of the same point.
    pub skipped: Vec<String>,
}

/// An open call to one of the package's functions.
struct Open {
    frame_id: u64,
    module: String,
    function: String,
    pre: Vec<(Var, Value)>,
    /// `&mut` arguments: parameter name, the root location they point into, their full location, and the root value
    /// now (writes report the whole root).
    muts: Vec<(String, Json, Json, Json)>,
    /// By-value and `&` arguments, unchanged by the call.
    fixed: Vec<(Var, Value)>,
}

/// Converts the events of one trace file (already decompressed) into samples.
pub fn convert(trace: &str, sig: &Signatures, w: &mut DtraceWriter, stats: &mut Stats) -> Result<(), String> {
    let mut open: Vec<Open> = Vec::new();
    let mut last_pop: Option<u64> = None;
    // Open `tx_context::sender` frames: their return is the real sender.
    let mut sender_frames: BTreeSet<u64> = BTreeSet::new();
    for (n, line) in trace.lines().enumerate() {
        if n == 0 || line.is_empty() {
            continue; // the {"version": N} header
        }
        let event: Json = serde_json::from_str(line).map_err(|e| format!("trace line {}: {e}", n + 1))?;
        if let Some(f) = event.get("OpenFrame").map(|o| &o["frame"]) {
            let module = f["module"]["name"].as_str().unwrap_or_default();
            let function = f["function_name"].as_str().unwrap_or_default();
            if module == "tx_context" && function == "sender" {
                sender_frames.insert(f["frame_id"].as_u64().unwrap_or_default());
            }
            if !sig.modules.contains(module) {
                continue;
            }
            let Some(names) = sig.params.get(&(module.to_string(), function.to_string())) else { continue };
            let frame_id = f["frame_id"].as_u64().unwrap_or_default();
            let mut call = Open { frame_id, module: module.into(), function: function.into(), pre: vec![], muts: vec![], fixed: vec![] };
            for (name, arg) in names.iter().zip(f["parameters"].as_array().into_iter().flatten()) {
                if let Some(r) = arg.get("MutRef") {
                    let flat = flatten(name, deref(&r["snapshot"], &r["location"]));
                    call.pre.extend(flat);
                    call.muts.push((name.clone(), root_of(&r["location"]), r["location"].clone(), r["snapshot"].clone()));
                } else {
                    let value = arg.get("ImmRef").map(|r| deref(&r["snapshot"], &r["location"])).or_else(|| arg.get("RuntimeValue").map(|r| &r["value"]));
                    if let Some(value) = value {
                        let flat = flatten(name, value);
                        call.pre.extend(flat.clone());
                        call.fixed.extend(flat);
                    }
                }
            }
            open.push(call);
        } else if let Some(write) = event.get("Effect").and_then(|e| e.get("Write")) {
            let root = root_of(&write["location"]);
            let after = &write["root_value_after_write"]["RuntimeValue"]["value"];
            for call in open.iter_mut() {
                for (_, r, _, now) in call.muts.iter_mut() {
                    if *r == root {
                        *now = after.clone();
                    }
                }
            }
        } else if let Some(pop) = event.get("Effect").and_then(|e| e.get("Pop")) {
            last_pop = pop["RuntimeValue"]["value"]["value"].as_u64().filter(|_| pop["RuntimeValue"]["value"]["type"] == "U64");
        } else if let Some(close) = event.get("CloseFrame") {
            let id = close["frame_id"].as_u64().unwrap_or_default();
            if sender_frames.remove(&id) {
                let ret = &close["return_"][0]["RuntimeValue"]["value"];
                // One transaction, one sender: every open call still waiting for it gets it, not only the innermost.
                // (`set_per_trade` reads it through a private `only_owner`, so the outer call never asks itself.)
                if let Some(addr) = ret["value"].as_str().filter(|_| ret["type"] == "Address") {
                    let v = Value::Address(short_address(addr));
                    for call in open.iter_mut() {
                        for (var, val) in call.pre.iter_mut().chain(call.fixed.iter_mut()) {
                            if var.name == "sender" && *val == Value::Missing {
                                *val = v.clone();
                            }
                        }
                    }
                }
                continue;
            }
            if open.last().map(|c| c.frame_id) != Some(id) {
                continue;
            }
            let call = open.pop().unwrap();
            let mut post = call.fixed.clone();
            for (name, _, location, now) in &call.muts {
                post.extend(flatten(name, deref(now, location)));
            }
            // A `&mut TxContext` is in `muts`, so its flattened `sender` is the placeholder again: use the one found.
            let sender = call.pre.iter().find(|(v, _)| v.name == "sender").map(|(_, val)| val.clone());
            if let Some(s) = sender {
                for (var, val) in post.iter_mut() {
                    if var.name == "sender" {
                        *val = s.clone();
                    }
                }
            }
            let mut returns = Vec::new();
            for (i, r) in close["return_"].as_array().into_iter().flatten().enumerate() {
                if let Some(v) = r.get("RuntimeValue") {
                    returns.extend(flatten(&format!("return{i}"), &v["value"]).into_iter().map(|(mut var, val)| {
                        var.kind = Kind::Return;
                        (var, val)
                    }));
                }
            }
            match w.record_return(&format!("{}::{}", sig.package, call.module), &call.function, &with_sums(&call.pre), &with_sums(&post), &returns) {
                Ok(()) => stats.returned += 1,
                Err(e) => stats.skipped.push(e),
            }
        } else if let Some(err) = event.get("Effect").and_then(|e| e.get("ExecutionError")) {
            // Every open call of ours aborted; only the innermost owns the code.
            let code = if err.as_str() == Some("ABORTED") { last_pop } else { None };
            for (i, call) in open.drain(..).rev().enumerate() {
                let c = if i == 0 { code } else { None };
                match w.record_abort(&format!("{}::{}", sig.package, call.module), &call.function, &with_sums(&call.pre), c) {
                    Ok(()) => stats.aborted += 1,
                    Err(e) => stats.skipped.push(e),
                }
            }
        }
    }
    Ok(())
}

/// At most this many numeric values get pairwise sums (n·(n-1)/2 extra variables).
const MAX_SUMMED: usize = 8;

/// The pre-state plus `sum(a,b)` for every pair of numeric values. Daikon infers two-variable inequalities and
/// three-variable equations, but not three-variable inequalities like `v.balance + amount <= v.cap`, which is exactly
/// the shape of a typical cap check. With the sums recorded as variables, that becomes a two-variable inequality.
/// The `sum(a,b)` name keeps Daikon's printed arithmetic unambiguous; the parser expands it back to `a + b`.
fn with_sums(pre: &[(Var, Value)]) -> Vec<(Var, Value)> {
    // Sorted by name, so the same sums get the same names before and after a call (Daikon pairs them by name).
    let mut ints: Vec<&(Var, Value)> = pre.iter().filter(|(v, _)| v.rep == Rep::Int).collect();
    ints.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    ints.truncate(MAX_SUMMED);
    let mut out = pre.to_vec();
    for i in 0..ints.len() {
        for j in i + 1..ints.len() {
            let ((a, va), (b, vb)) = (ints[i], ints[j]);
            let sum = match (va, vb) {
                (Value::Int(x), Value::Int(y)) => Value::Int(x + y),
                _ => Value::Missing,
            };
            out.push((Var { name: format!("sum({},{})", a.name, b.name), move_type: a.move_type.clone(), rep: Rep::Int, kind: Kind::Param }, sum));
        }
    }
    out
}

/// The field path of a location, root first: `{"Indexed": [{"Indexed": [{"Local": [0, 1]}, 2]}, 0]}` → [2, 0].
fn field_path(location: &Json) -> Vec<usize> {
    let mut path = Vec::new();
    let mut l = location;
    while let Some(inner) = l.get("Indexed") {
        path.push(inner.get(1).and_then(Json::as_u64).unwrap_or_default() as usize);
        l = &inner[0];
    }
    path.reverse();
    path
}

/// The value a reference points at. A reference into a field (`&sc.ctx`) comes with a snapshot of the whole root
/// value it lives in, so walk the location's field path down from the root.
fn deref<'a>(root: &'a Json, location: &Json) -> &'a Json {
    let mut v = root;
    for i in field_path(location) {
        match v["value"]["fields"].get(i).map(|f| &f[1]) {
            Some(inner) => v = inner,
            None => return v,
        }
    }
    v
}

/// The local a location points into: `{"Indexed": [{"Local": [0, 1]}, 2]}` → `{"Local": [0, 1]}`.
fn root_of(location: &Json) -> Json {
    let mut l = location;
    while let Some(inner) = l.get("Indexed").and_then(|i| i.get(0)) {
        l = inner;
    }
    l.clone()
}

/// One value as Daikon variables named from `name`.
fn flatten(name: &str, v: &Json) -> Vec<(Var, Value)> {
    let param = |rep, move_type: &str, value| {
        vec![(Var { name: name.to_string(), move_type: move_type.to_string(), rep, kind: Kind::Param }, value)]
    };
    match v["type"].as_str() {
        Some(t @ ("U8" | "U16" | "U32" | "U64" | "U128" | "U256")) => param(Rep::Int, &t.to_lowercase(), int_value(&v["value"])),
        Some("Bool") => param(Rep::Bool, "bool", Value::Bool(v["value"].as_bool().unwrap_or_default())),
        Some("Address") => param(Rep::Str, "address", Value::Address(short_address(v["value"].as_str().unwrap_or_default()))),
        // Vectors are left out: an empty one carries no element type in the trace, so whether it would be recorded
        // changed from call to call (and Daikon needs the same variables every time), and vector invariants aren't
        // translated into specs yet.
        Some("Vector") => vec![],
        Some("Struct") => {
            let s = &v["value"];
            let ty = &s["type_"];
            if ty["module"] == "tx_context" && ty["name"] == "TxContext" {
                // The struct's `sender` field is a placeholder: current Sui answers `ctx.sender()` natively. The value
                // is filled in from the return of `tx_context::sender` when the function asks (see `convert`).
                return vec![(Var { name: "sender".into(), move_type: "address".into(), rep: Rep::Str, kind: Kind::Param }, Value::Missing)];
            }
            let mut out = Vec::new();
            for field in s["fields"].as_array().into_iter().flatten() {
                let (Some(fname), fv) = (field[0].as_str(), &field[1]) else { continue };
                if fv["type"] == "Struct" && fv["value"]["type_"]["module"] == "object" && fv["value"]["type_"]["name"] == "UID" {
                    continue;
                }
                let path = format!("{name}.{fname}");
                if fv["type"] == "Struct" {
                    // One more level only for a wrapper around a single primitive (Balance { value }, ID { bytes }).
                    let inner = fv["value"]["fields"].as_array().cloned().unwrap_or_default();
                    if let [single] = inner.as_slice() {
                        if single[1]["type"] != "Struct" {
                            out.extend(flatten(&format!("{path}.{}", single[0].as_str().unwrap_or("value")), &single[1]).into_iter().map(field_kind));
                        }
                    }
                } else {
                    out.extend(flatten(&path, fv).into_iter().map(field_kind));
                }
            }
            out
        }
        _ => vec![],
    }
}

fn field_kind((mut var, value): (Var, Value)) -> (Var, Value) {
    if let Some((enclosing, field)) = var.name.rsplit_once('.') {
        var.kind = Kind::Field { enclosing: enclosing.to_string(), field: field.to_string() };
    }
    (var, value)
}

/// Integers arrive as JSON numbers, or as strings when too large for one.
fn int_value(v: &Json) -> Value {
    if let Some(n) = v.as_u64() {
        return Value::Int(n as i128);
    }
    match v.as_str().map(|s| s.parse::<i128>()) {
        Some(Ok(n)) => Value::Int(n),
        Some(Err(_)) => Value::Big(v.as_str().unwrap_or_default().to_string()),
        None => Value::Missing,
    }
}

/// `0000…00a11ce` → `0xa11ce`.
fn short_address(hex: &str) -> String {
    let t = hex.trim_start_matches("0x").trim_start_matches('0');
    format!("0x{}", if t.is_empty() { "0" } else { t })
}

/// Decompresses one `traces/*.json.zst` file.
pub fn read_trace(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let raw = if path.extension().and_then(|e| e.to_str()) == Some("zst") { zstd::decode_all(&bytes[..]).map_err(|e| e.to_string())? } else { bytes };
    String::from_utf8(raw).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sig() -> Signatures {
        let mut s = Signatures { package: "toy".into(), ..Default::default() };
        s.modules.insert("vault".into());
        s.params.insert(("vault".into(), "deposit".into()), vec!["v".into(), "amount".into()]);
        s
    }

    fn vault(balance: u64) -> Json {
        json!({"type": "Struct", "value": {"type_": {"module": "vault", "name": "Vault"}, "fields": [
            ["id", {"type": "Struct", "value": {"type_": {"module": "object", "name": "UID"}, "fields": []}}],
            ["owner", {"type": "Address", "value": "00000000000000000000000000000000000000000000000000000000000a11ce"}],
            ["balance", {"type": "U64", "value": balance}],
        ]}})
    }

    fn lines(events: &[Json]) -> String {
        std::iter::once("{\"version\":3}".to_string()).chain(events.iter().map(|e| e.to_string())).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn a_returning_call_records_pre_and_post_state() {
        let loc = json!({"Local": [0, 1]});
        let trace = lines(&[
            json!({"OpenFrame": {"frame": {"frame_id": 7, "function_name": "deposit", "module": {"name": "vault"},
                "parameters": [{"MutRef": {"location": loc, "snapshot": vault(10)}}, {"RuntimeValue": {"value": {"type": "U64", "value": 5}}}]}}}),
            json!({"Effect": {"Write": {"location": {"Indexed": [loc, 2]}, "root_value_after_write": {"RuntimeValue": {"value": vault(15)}}}}}),
            json!({"CloseFrame": {"frame_id": 7, "return_": []}}),
        ]);
        let mut w = DtraceWriter::new();
        let mut stats = Stats::default();
        convert(&trace, &sig(), &mut w, &mut stats).unwrap();
        assert_eq!(stats.returned, 1);
        let t = w.finish();
        assert!(t.contains("toy.vault.deposit():::ENTER\nthis_invocation_nonce\n1\nv.owner\n\"0xa11ce\"\n1\nv.balance\n10\n1\namount\n5\n1\n"), "{t}");
        assert!(t.contains("toy.vault.deposit():::EXIT0\nthis_invocation_nonce\n1\namount\n5\n1\nv.owner\n\"0xa11ce\"\n1\nv.balance\n15\n1\n"), "{t}");
        assert!(!t.contains("v.id"));
    }

    #[test]
    fn an_abort_records_its_code() {
        let trace = lines(&[
            json!({"OpenFrame": {"frame": {"frame_id": 3, "function_name": "deposit", "module": {"name": "vault"},
                "parameters": [{"MutRef": {"location": {"Local": [0, 1]}, "snapshot": vault(10)}}, {"RuntimeValue": {"value": {"type": "U64", "value": 500}}}]}}}),
            json!({"Effect": {"Pop": {"RuntimeValue": {"value": {"type": "U64", "value": 1}}}}}),
            json!({"Effect": {"ExecutionError": "ABORTED"}}),
        ]);
        let mut w = DtraceWriter::new();
        let mut stats = Stats::default();
        convert(&trace, &sig(), &mut w, &mut stats).unwrap();
        assert_eq!((stats.returned, stats.aborted), (0, 1));
        let t = w.finish();
        // The pairwise sum of the numeric values comes after them, named in sorted order (blanks escaped for Daikon).
        assert!(t.contains("toy.vault.deposit():::ABORT\nthis_invocation_nonce\n1\nv.owner\n\"0xa11ce\"\n1\nv.balance\n10\n1\namount\n500\n1\nsum(amount,v.balance)\n510\n1\nabort_code\n1\n1\n"), "{t}");
    }

    #[test]
    fn sender_comes_from_tx_context_sender_not_the_struct() {
        let mut s = sig();
        s.params.insert(("vault".into(), "withdraw".into()), vec!["v".into(), "ctx".into()]);
        let ctx = json!({"type": "Struct", "value": {"type_": {"module": "tx_context", "name": "TxContext"}, "fields": [
            ["sender", {"type": "Address", "value": "0000"}]]}});
        let trace = lines(&[
            json!({"OpenFrame": {"frame": {"frame_id": 4, "function_name": "withdraw", "module": {"name": "vault"},
                "parameters": [{"MutRef": {"location": {"Local": [0, 1]}, "snapshot": vault(10)}}, {"ImmRef": {"location": {"Local": [0, 2]}, "snapshot": ctx}}]}}}),
            json!({"OpenFrame": {"frame": {"frame_id": 5, "function_name": "sender", "module": {"name": "tx_context"}, "parameters": []}}}),
            json!({"CloseFrame": {"frame_id": 5, "return_": [{"RuntimeValue": {"value": {"type": "Address", "value": "00000000000000000000000000000000000000000000000000000000000a11ce"}}}]}}),
            json!({"CloseFrame": {"frame_id": 4, "return_": []}}),
        ]);
        let mut w = DtraceWriter::new();
        let mut stats = Stats::default();
        convert(&trace, &s, &mut w, &mut stats).unwrap();
        let t = w.finish();
        assert!(t.contains("toy.vault.withdraw():::ENTER\nthis_invocation_nonce\n1\nv.owner\n\"0xa11ce\"\n1\nv.balance\n10\n1\nsender\n\"0xa11ce\"\n1\n"), "{t}");
        assert!(!t.contains("sender\n\"0x0\""));
    }

    #[test]
    fn a_reference_into_a_field_reads_that_field_not_the_root() {
        // `&sc.inner`: the snapshot is the whole root, the location says field 1.
        let root = json!({"type": "Struct", "value": {"type_": {"module": "scenario", "name": "Scenario"}, "fields": [
            ["txn_number", {"type": "U64", "value": 7}],
            ["inner", vault(42)],
        ]}});
        let loc = json!({"Indexed": [{"Local": [0, 0]}, 1]});
        assert_eq!(field_path(&loc), vec![1]);
        let v = deref(&root, &loc);
        let names: Vec<String> = flatten("v", v).into_iter().map(|(var, _)| var.name).collect();
        assert_eq!(names, ["v.owner", "v.balance"]);
    }

    #[test]
    fn an_outer_call_gets_the_sender_an_inner_helper_read() {
        let mut s = sig();
        s.params.insert(("vault".into(), "set".into()), vec!["v".into(), "ctx".into()]);
        s.params.insert(("vault".into(), "only_owner".into()), vec!["v".into(), "ctx".into()]);
        let ctx = json!({"type": "Struct", "value": {"type_": {"module": "tx_context", "name": "TxContext"}, "fields": []}});
        let open = |id: u64, f: &str| json!({"OpenFrame": {"frame": {"frame_id": id, "function_name": f, "module": {"name": "vault"},
            "parameters": [{"ImmRef": {"location": {"Local": [0, 1]}, "snapshot": vault(10)}}, {"ImmRef": {"location": {"Local": [0, 2]}, "snapshot": ctx}}]}}});
        let trace = lines(&[
            open(1, "set"),
            open(2, "only_owner"),
            json!({"OpenFrame": {"frame": {"frame_id": 3, "function_name": "sender", "module": {"name": "tx_context"}, "parameters": []}}}),
            json!({"CloseFrame": {"frame_id": 3, "return_": [{"RuntimeValue": {"value": {"type": "Address", "value": "00000000000000000000000000000000000000000000000000000000000a11ce"}}}]}}),
            json!({"CloseFrame": {"frame_id": 2, "return_": []}}),
            json!({"CloseFrame": {"frame_id": 1, "return_": []}}),
        ]);
        let mut w = DtraceWriter::new();
        let mut stats = Stats::default();
        convert(&trace, &s, &mut w, &mut stats).unwrap();
        let t = w.finish();
        // The inner call closes first and is record 1; the outer one is record 2.
        assert!(t.contains("toy.vault.set():::ENTER\nthis_invocation_nonce\n2\nv.owner\n\"0xa11ce\"\n1\nv.balance\n10\n1\nsender\n\"0xa11ce\"\n1\n"), "{t}");
    }

    #[test]
    fn other_modules_are_ignored() {
        let trace = lines(&[json!({"OpenFrame": {"frame": {"frame_id": 1, "function_name": "split", "module": {"name": "balance"}, "parameters": []}}})]);
        let mut w = DtraceWriter::new();
        let mut stats = Stats::default();
        convert(&trace, &sig(), &mut w, &mut stats).unwrap();
        assert_eq!(stats, Stats::default());
    }

    #[test]
    fn addresses_are_shortened() {
        assert_eq!(short_address("00000000000000000000000000000000000000000000000000000000000a11ce"), "0xa11ce");
        assert_eq!(short_address("0000"), "0x0");
    }
}
