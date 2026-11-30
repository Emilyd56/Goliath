//! The Houdini loop: keep only the candidates the Sui Prover proves.
//!
//! Phase 1, postconditions: write every remaining `ensures` with `ignore_abort`, run `sui-prover`, drop each one it
//! refutes (or that doesn't compile), repeat until a run refutes nothing. Dropping a postcondition never makes another
//! one false, so the survivors are proven together.
//!
//! Phase 2, abort conditions: add the `asserts` candidates (what held before every successful call) to each function
//! that has a spec, and drop `ignore_abort`. The prover then checks the function aborts exactly when one of them is
//! false. An `asserts` that is too strict (false for some call that succeeds) is refuted on its own line and dropped.
//! A function that can abort in a way no candidate covers gets "code should not abort" pointing into the package's
//! source; that function goes back to `ignore_abort` and the report names the uncovered abort.

use crate::harness::Package;
use crate::spec::{package_files, Candidate, Kind, SpecSet};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

/// How a candidate ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    /// Refuted by the prover in this round (1-based, counted across both phases).
    Refuted(usize),
    /// The generated Move for it didn't compile, in this round.
    DidNotCompile(usize, String),
    /// An abort condition of a function whose aborts couldn't be fully described, so it wasn't checked.
    Unchecked,
    /// A proven abort condition implied by the function's others: the function stays fully described without it.
    Redundant,
    /// The prover ran out of time on it even when checked alone: unknown, not refuted.
    TimedOut,
}

/// What phase 2 concluded about a function's aborts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Aborts {
    /// It aborts exactly when one of its proven `asserts` is false (none: it never aborts).
    Described,
    /// It can abort at this source location in a way no candidate covers.
    Uncovered(String),
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub verdicts: Vec<(Candidate, Verdict)>,
    /// By (module, function).
    pub aborts: BTreeMap<(String, String), Aborts>,
}

/// Candidate ids the prover output blames: each `error:` block points at a spec line, and that line's
/// `goliath#N` tag names the candidate. Returns (id, is_refutation, message).
pub fn blamed(output: &str, files: &[(String, String)]) -> Vec<(usize, bool, String)> {
    let mut out = Vec::new();
    let mut message = String::new();
    for line in output.lines() {
        let line = strip_ansi(line);
        if let Some(m) = line.strip_prefix("error") {
            message = m.trim_start_matches(|c: char| c == ':' || c == '[' || c.is_ascii_alphanumeric() || c == ']').trim().to_string();
            continue;
        }
        let Some((path, lineno)) = location(&line) else { continue };
        let Some((_, src)) = files.iter().find(|(p, _)| path.ends_with(p.as_str())) else { continue };
        let Some(text) = src.lines().nth(lineno.saturating_sub(1)) else { continue };
        if let Some(id) = text.split("goliath#").nth(1).and_then(|r| r.split(':').next()).and_then(|n| n.parse().ok()) {
            out.push((id, message.contains("does not hold"), message.clone()));
        }
    }
    out
}

/// `   ┌─ ./sources/vault_specs.move:12:5` → ("sources/vault_specs.move", 12).
fn location(line: &str) -> Option<(String, usize)> {
    let loc = line.split("┌─").nth(1)?.trim();
    let mut parts = loc.rsplitn(3, ':');
    let (_col, lineno, path) = (parts.next(), parts.next()?.parse::<usize>().ok()?, parts.next()?);
    Some((path.trim_start_matches("./").to_string(), lineno))
}

/// Functions the prover says can abort uncovered: ((module, function), source location), from a "code should not
/// abort" error followed by the failing `<module>_specs::<function>_spec_...` line.
pub fn uncovered_aborts(output: &str) -> Vec<((String, String), String)> {
    let mut out = Vec::new();
    let mut pending: Option<(String, Option<String>)> = None;
    for line in output.lines() {
        let line = strip_ansi(line);
        if let Some(m) = line.strip_prefix("error") {
            pending = Some((m.to_string(), None));
            continue;
        }
        if let (Some((_, loc @ None)), Some((path, n))) = (pending.as_mut(), location(&line)) {
            *loc = Some(format!("{path}:{n}"));
            continue;
        }
        let status = line.trim_start();
        if status.starts_with('✅') || status.starts_with('❌') {
            if let (true, Some((msg, loc))) = (status.starts_with('❌'), pending.take()) {
                if msg.contains("should not abort") {
                    let name = status.trim_start_matches('❌').trim().split_whitespace().next().unwrap_or_default();
                    if let Some((m, f)) = name.split_once("::") {
                        let module = m.trim_end_matches("_specs").to_string();
                        let function = f.rsplit_once("_spec_").map_or(f, |(a, _)| a).to_string();
                        out.push(((module, function), loc.unwrap_or_else(|| "an unknown location".into())));
                    }
                }
            }
            pending = None;
        }
    }
    out
}

/// Spec functions the prover gave up on ("verification out of resources/timeout"), as (module, function): the error
/// points at the spec's `fun <function>_spec` line in `sources/<module>_specs.move`.
pub fn timed_out(output: &str, files: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pending = false;
    for line in output.lines() {
        let line = strip_ansi(line);
        if line.starts_with("error") {
            pending = line.contains("out of resources") || line.contains("timeout");
            continue;
        }
        if !pending {
            continue;
        }
        let Some((path, lineno)) = location(&line) else { continue };
        pending = false;
        let Some((p, src)) = files.iter().find(|(p, _)| path.ends_with(p.as_str())) else { continue };
        let module = p.trim_start_matches("sources/").trim_end_matches("_specs.move").to_string();
        let lines: Vec<&str> = src.lines().collect();
        let func = (0..lineno.min(lines.len())).rev().find_map(|i| lines[i].trim_start().strip_prefix("fun ").and_then(|r| r.split("_spec").next()).map(str::to_string));
        if let Some(f) = func {
            if !out.contains(&(module.clone(), f.clone())) {
                out.push((module, f));
            }
        }
    }
    out
}

/// Ghost variables a spec has to declare. A target that reaches, say, `transfer::transfer_impl` runs the prover's spec
/// for it, which writes ghost globals; the prover then wants the spec that calls it to declare them too, and says
/// "undeclared global variable transfer_spec::SpecTransferAddress", quoting the library line that declares it
/// (`ghost::declare_global_mut<SpecTransferAddress, address>()`) and pointing at the spec that needs it. Returns
/// (spec function, declaration statement), e.g. ("hire", "prover::ghost::declare_global_mut<specs::transfer_spec::
/// SpecTransferAddress, address>();").
pub fn missing_ghosts(output: &str, files: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut block: Option<(String, Option<String>, Option<String>)> = None; // (ghost, library file, declare call)
    let mut library_next = false;
    for line in output.lines() {
        let line = strip_ansi(line);
        if line.starts_with("error") {
            block = line.split("undeclared global variable ").nth(1).map(|g| (g.trim().trim_end_matches(':').to_string(), None, None));
            library_next = block.is_some();
            continue;
        }
        let Some((ghost, lib, call)) = block.as_mut() else { continue };
        if let Some(loc) = line.split("┌─").nth(1).map(str::trim) {
            let path = loc.rsplitn(3, ':').nth(2).unwrap_or(loc).trim_start_matches("./").to_string();
            if library_next {
                *lib = Some(path);
                library_next = false;
                continue;
            }
            // The second location is in the spec file: name the enclosing spec function.
            let lineno = loc.rsplitn(3, ':').nth(1).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
            let Some((_, src)) = files.iter().find(|(p, _)| path.ends_with(p.as_str())) else { continue };
            let lines: Vec<&str> = src.lines().collect();
            let func = (0..lineno.min(lines.len())).rev().find_map(|i| lines[i].trim_start().strip_prefix("fun ").and_then(|r| r.split("_spec").next()).map(str::to_string));
            let (Some(func), Some(lib), Some(call)) = (func, lib.clone(), call.clone()) else { continue };
            // `ghost::declare_global_mut<SpecTransferAddress, address>()` → its function and value type, with the ghost's
            // full path from the library module's `module specs::transfer_spec;` line.
            let Some((fun, args)) = call.split_once('<') else { continue };
            let fun = fun.rsplit("::").next().unwrap_or(fun).trim();
            let ty = args.split_once(',').map(|(_, t)| t.trim().trim_end_matches(|c| c == ')' || c == ';' || c == '>' || c == '(').trim().to_string()).unwrap_or_default();
            let module_path = std::fs::read_to_string(&lib).ok().and_then(|s| s.lines().find_map(|l| l.trim().strip_prefix("module ").map(|m| m.trim_end_matches(';').trim().to_string())));
            let (Some(module_path), false) = (module_path, ty.is_empty()) else { continue };
            let name = ghost.rsplit("::").next().unwrap_or(ghost);
            let decl = format!("prover::ghost::{fun}<{module_path}::{name}, {ty}>();");
            if !out.contains(&(func.clone(), decl.clone())) {
                out.push((func, decl));
            }
            block = None;
        } else if let Some(code) = line.split('│').nth(1) {
            if code.contains("declare_global") && call.is_none() {
                *call = Some(code.trim().to_string());
            }
        }
    }
    out
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn write_files(specs_dir: &Path, files: &[(String, String)]) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(specs_dir.join("sources"));
    for (p, text) in files {
        let path = specs_dir.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Runs both phases, writing the spec package to `specs_dir` (its dependency on the package is `package_path`).
/// `prove` runs the prover on a directory and returns (succeeded, output).
pub fn run(
    pkg: &Package,
    set: &SpecSet,
    specs_dir: &Path,
    package_path: &str,
    prove: &mut dyn FnMut(&Path) -> Result<(bool, String), String>,
    log: &mut dyn FnMut(&str),
) -> Result<Outcome, String> {
    let mut verdicts: BTreeMap<usize, Verdict> = BTreeMap::new();
    let mut round = 0;
    // Ghost declarations the prover asked for, by spec function; a round that adds any is rerun before judging.
    let mut ghosts: BTreeMap<String, Vec<String>> = BTreeMap::new();

    // Phase 1: postconditions. A spec the prover runs out of time on has half its candidates set aside for a later
    // pass: each `ensures` stands on its own, so checking them in smaller batches proves the same thing.
    let mut deferred: BTreeSet<usize> = BTreeSet::new();
    loop {
        let alive: BTreeSet<usize> = set.candidates.iter().filter(|c| c.kind == Kind::Ensures && !verdicts.contains_key(&c.id) && !deferred.contains(&c.id)).map(|c| c.id).collect();
        if alive.is_empty() {
            if deferred.is_empty() {
                break;
            }
            log(&format!("next batch: {} postconditions set aside after a timeout", deferred.len()));
            deferred.clear();
            continue;
        }
        round += 1;
        let files = package_files(pkg, package_path, set, &|c| alive.contains(&c.id), &|_, _| false, &|_, f| ghosts.get(f).cloned().unwrap_or_default());
        write_files(specs_dir, &files)?;
        let (ok, output) = prove(specs_dir)?;
        if learn_ghosts(&mut ghosts, &output, &files, log) {
            continue;
        }
        let blamed = blamed(&output, &files);
        let timeouts = timed_out(&output, &files);
        log(&format!(
            "round {round} (postconditions): {} candidates, {} blamed, {} specs timed out",
            alive.len(),
            blamed.iter().map(|b| b.0).collect::<BTreeSet<_>>().len(),
            timeouts.len()
        ));
        if ok && blamed.is_empty() && timeouts.is_empty() {
            for id in alive {
                verdicts.insert(id, Verdict::Proven);
            }
            continue; // a deferred batch may remain
        }
        if blamed.is_empty() && timeouts.is_empty() {
            return Err(format!("round {round}: the prover failed without pointing at a candidate:\n{}", tail(&output, 40)));
        }
        for (id, refuted, message) in blamed {
            verdicts.entry(id).or_insert(if refuted { Verdict::Refuted(round) } else { Verdict::DidNotCompile(round, message) });
        }
        for f in timeouts {
            let in_f = |c: &Candidate| c.kind == Kind::Ensures && (c.module.clone(), c.function.clone()) == f;
            let mine: Vec<usize> = set.candidates.iter().filter(|c| alive.contains(&c.id) && !verdicts.contains_key(&c.id) && in_f(c)).map(|c| c.id).collect();
            if mine.len() == 1 {
                // A spec with one condition still timing out means the function itself is too costly for the prover:
                // its other candidates, set aside or not, would time out the same way.
                let rest: Vec<usize> = set.candidates.iter().filter(|c| in_f(c) && !verdicts.contains_key(&c.id)).map(|c| c.id).collect();
                for id in rest {
                    verdicts.insert(id, Verdict::TimedOut);
                    deferred.remove(&id);
                }
                log(&format!("{}::{} times out even with one condition: its postconditions are left unknown", f.0, f.1));
            } else {
                deferred.extend(mine.iter().skip(mine.len() / 2));
            }
        }
    }

    // Phase 2: abort conditions, on top of the proven postconditions.
    let proven: BTreeSet<usize> = verdicts.iter().filter(|(_, v)| **v == Verdict::Proven).map(|(id, _)| *id).collect();
    let mut checked: BTreeSet<(String, String)> = set.candidates.iter().filter(|c| proven.contains(&c.id) || c.kind == Kind::Asserts).map(|c| (c.module.clone(), c.function.clone())).collect();
    let mut aborts: BTreeMap<(String, String), Aborts> = BTreeMap::new();
    loop {
        let alive: BTreeSet<usize> = set
            .candidates
            .iter()
            .filter(|c| c.kind == Kind::Asserts && !verdicts.contains_key(&c.id) && checked.contains(&(c.module.clone(), c.function.clone())))
            .map(|c| c.id)
            .collect();
        if checked.is_empty() {
            break;
        }
        round += 1;
        let keep = |c: &Candidate| proven.contains(&c.id) || alive.contains(&c.id);
        let is_checked = |m: &str, f: &str| checked.contains(&(m.to_string(), f.to_string()));
        let files = package_files(pkg, package_path, set, &keep, &is_checked, &|_, f| ghosts.get(f).cloned().unwrap_or_default());
        write_files(specs_dir, &files)?;
        let (ok, output) = prove(specs_dir)?;
        if learn_ghosts(&mut ghosts, &output, &files, log) {
            continue;
        }
        let blamed = blamed(&output, &files);
        let mut uncovered = uncovered_aborts(&output);
        // Abort conditions are checked as a complete set, so a timeout can't be split: that function keeps ignore_abort.
        for f in timed_out(&output, &files) {
            if !uncovered.iter().any(|(g, _)| *g == f) {
                uncovered.push((f, "(the prover ran out of time checking its abort conditions)".to_string()));
            }
        }
        log(&format!("round {round} (abort conditions): {} candidates, {} blamed, {} functions with an uncovered abort", alive.len(), blamed.len(), uncovered.len()));
        if ok && blamed.is_empty() && uncovered.is_empty() {
            for id in alive {
                verdicts.insert(id, Verdict::Proven);
            }
            for f in checked {
                aborts.entry(f).or_insert(Aborts::Described);
            }
            break;
        }
        if blamed.is_empty() && uncovered.is_empty() {
            return Err(format!("round {round}: the prover failed without pointing at a candidate:\n{}", tail(&output, 40)));
        }
        for (id, refuted, message) in blamed {
            verdicts.entry(id).or_insert(if refuted { Verdict::Refuted(round) } else { Verdict::DidNotCompile(round, message) });
        }
        for (f, loc) in uncovered {
            if checked.remove(&f) {
                aborts.insert(f, Aborts::Uncovered(loc));
            }
        }
    }

    // Phase 3: drop abort conditions implied by the others, so each function ends with a short exact description.
    // Removing an `asserts` can't make another one wrong; it can only leave that function's aborts uncovered, so a
    // removal stands exactly when the function still checks out. Functions are independent, so every round tries one
    // removal in each function at once: the rounds needed are set by the function with the most conditions, not by
    // the package. A first round tries dropping each function's sum-based conditions together.
    type Fn = (String, String);
    let described: BTreeSet<Fn> = aborts.iter().filter(|(_, a)| **a == Aborts::Described).map(|(f, _)| f.clone()).collect();
    let is_proven = |verdicts: &BTreeMap<usize, Verdict>, id: usize| verdicts.get(&id) == Some(&Verdict::Proven);
    let mut queues: BTreeMap<Fn, Vec<&Candidate>> = BTreeMap::new();
    for c in set.candidates.iter().filter(|c| c.kind == Kind::Asserts && is_proven(&verdicts, c.id)) {
        let f = (c.module.clone(), c.function.clone());
        if described.contains(&f) {
            queues.entry(f).or_default().push(c);
        }
    }
    for q in queues.values_mut() {
        q.sort_by_key(|c| (!c.daikon.contains("sum("), std::cmp::Reverse(c.daikon.len())));
    }
    let mut bulk = true;
    loop {
        // This round's removals: per function, its sum-based conditions (first round) or its next one, never all of them.
        let mut removals: BTreeMap<Fn, Vec<usize>> = BTreeMap::new();
        for (f, q) in queues.iter_mut() {
            let remaining = set.candidates.iter().filter(|c| c.kind == Kind::Asserts && (c.module.clone(), c.function.clone()) == *f && is_proven(&verdicts, c.id)).count();
            let pick: Vec<usize> = if bulk {
                q.iter().filter(|c| c.daikon.contains("sum(")).map(|c| c.id).collect()
            } else {
                q.first().map(|c| vec![c.id]).unwrap_or_default()
            };
            if !bulk {
                if !q.is_empty() {
                    q.remove(0);
                }
            }
            if !pick.is_empty() && pick.len() < remaining {
                removals.insert(f.clone(), pick);
            }
        }
        let was_bulk = std::mem::replace(&mut bulk, false);
        if removals.is_empty() {
            if was_bulk {
                continue;
            }
            break;
        }
        let removed: BTreeSet<usize> = removals.values().flatten().copied().collect();
        let keep = |k: &Candidate| !removed.contains(&k.id) && is_proven(&verdicts, k.id);
        let is_checked = |m: &str, f: &str| described.contains(&(m.to_string(), f.to_string()));
        let (ok, output, files) = loop {
            round += 1;
            let files = package_files(pkg, package_path, set, &keep, &is_checked, &|_, f| ghosts.get(f).cloned().unwrap_or_default());
            write_files(specs_dir, &files)?;
            let (ok, output) = prove(specs_dir)?;
            if !learn_ghosts(&mut ghosts, &output, &files, log) {
                break (ok, output, files);
            }
        };
        let blamed_ids: BTreeSet<usize> = blamed(&output, &files).into_iter().map(|b| b.0).collect();
        // A timeout proves nothing, so it counts as "needed".
        let uncovered: BTreeSet<Fn> = uncovered_aborts(&output).into_iter().map(|(f, _)| f).chain(timed_out(&output, &files)).collect();
        // A failure that names no function can't be attributed: then nothing is removed this round.
        let unattributed = !ok && blamed_ids.is_empty() && uncovered.is_empty();
        let (mut implied, mut needed) = (0, 0);
        for (f, ids) in &removals {
            let fn_blamed = set.candidates.iter().any(|c| blamed_ids.contains(&c.id) && (c.module.clone(), c.function.clone()) == *f);
            if !unattributed && !fn_blamed && !uncovered.contains(f) {
                for id in ids {
                    verdicts.insert(*id, Verdict::Redundant);
                    implied += 1;
                }
                if let Some(q) = queues.get_mut(f) {
                    q.retain(|c| !ids.contains(&c.id));
                }
            } else {
                needed += ids.len();
            }
        }
        log(&format!("round {round} (minimizing{}): {implied} implied by the others, {needed} needed", if was_bulk { ", sums together" } else { "" }));
    }
    // Leave the spec package as the final, minimal set.
    let keep = |k: &Candidate| verdicts.get(&k.id) == Some(&Verdict::Proven);
    let is_checked = |m: &str, f: &str| described.contains(&(m.to_string(), f.to_string()));
    write_files(specs_dir, &package_files(pkg, package_path, set, &keep, &is_checked, &|_, f| ghosts.get(f).cloned().unwrap_or_default()))?;

    let verdicts = set
        .candidates
        .iter()
        .map(|c| (c.clone(), verdicts.get(&c.id).cloned().unwrap_or(if c.kind == Kind::Asserts { Verdict::Unchecked } else { Verdict::Proven })))
        .collect();
    Ok(Outcome { verdicts, aborts })
}

/// Adds the ghost declarations a run asked for; true when there were new ones (the round should be rerun).
fn learn_ghosts(ghosts: &mut BTreeMap<String, Vec<String>>, output: &str, files: &[(String, String)], log: &mut dyn FnMut(&str)) -> bool {
    let mut added = false;
    for (func, decl) in missing_ghosts(output, files) {
        let list = ghosts.entry(func.clone()).or_default();
        if !list.contains(&decl) {
            log(&format!("{func}_spec declares a ghost the prover's library writes: {decl}"));
            list.push(decl);
            added = true;
        }
    }
    added
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Runs `sui-prover` in `dir`. Boogie and Z3 come from `BOOGIE_EXE`/`Z3_EXE` when set, else from the locations the
/// README's setup uses (`~/tools/boogie-asym`, `~/bin/z3`).
pub fn sui_prover(dir: &Path) -> Result<(bool, String), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    // One stream, in order: errors go to stderr and the per-spec ✅/❌ lines to stdout, and `uncovered_aborts` needs
    // each error next to the spec line that follows it.
    // The per-check time limit: the prover's own default (45 s here) is tight for specs with dozens of conditions.
    let timeout = std::env::var("GOLIATH_TIMEOUT").ok().and_then(|t| t.parse::<u32>().ok()).unwrap_or(120);
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &format!("sui-prover --timeout {timeout} 2>&1")]);
    cmd.current_dir(dir);
    for (var, default) in [("BOOGIE_EXE", format!("{home}/tools/boogie-asym")), ("Z3_EXE", format!("{home}/bin/z3")), ("DOTNET_ROOT", format!("{home}/.dotnet"))] {
        if std::env::var_os(var).is_none() {
            cmd.env(var, default);
        }
    }
    let out = cmd.output().map_err(|e| format!("running sui-prover: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if text.contains("sui-prover: not found") || text.contains("sui-prover: command not found") {
        return Err("sui-prover isn't on PATH (it installs to ~/.cargo/bin)".into());
    }
    Ok((out.status.success(), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: &str = "✅ vault_specs::withdraw_spec_Check\nerror: prover::ensures does not hold\n   ┌─ ./sources/vault_specs.move:3:5\n   │\n3 │     ensures(v.balance() != result);\n❌ vault_specs::withdraw_spec_Assume (1.3s)\n";

    #[test]
    fn maps_a_refuted_line_to_its_candidate() {
        let files = vec![("sources/vault_specs.move".to_string(), "fun f() {\n    let result = g();\n    ensures(v.balance() != result); // goliath#7: v.balance != return0\n}".to_string())];
        assert_eq!(blamed(OUTPUT, &files), vec![(7, true, "prover::ensures does not hold".to_string())]);
    }

    #[test]
    fn a_compile_error_on_a_tagged_line_is_not_a_refutation() {
        let out = "error[E04007]: incompatible types\n   ┌─ ./sources/vault_specs.move:1:5\n";
        let files = vec![("sources/vault_specs.move".to_string(), "    ensures(x == y); // goliath#2: x == y".to_string())];
        let b = blamed(out, &files);
        assert_eq!(b.len(), 1);
        assert!(!b[0].1);
    }

    #[test]
    fn lines_without_a_tag_blame_nothing() {
        let files = vec![("sources/vault_specs.move".to_string(), "a\nb\nc\nd".to_string())];
        assert!(blamed(OUTPUT, &files).is_empty());
    }

    #[test]
    fn learns_a_ghost_declaration_from_the_prover_error() {
        let dir = std::env::temp_dir().join("goliath_ghost_test");
        std::fs::create_dir_all(&dir).unwrap();
        let lib = dir.join("transfer.move");
        std::fs::write(&lib, "module specs::transfer_spec;\n").unwrap();
        let out = format!(
            "error[E0011]: undeclared global variable transfer_spec::SpecTransferAddress:\n    ┌─ {}:26:5\n    │\n 26 │     ghost::declare_global_mut<SpecTransferAddress, address>();\n    │     ^^^^\n    ┌─ ./sources/pass_specs.move:3:1\n",
            lib.display()
        );
        let files = vec![("sources/pass_specs.move".to_string(), "#[mode(spec)]\nfun hire_spec<Q>(x: u64) {\n    let r = 1;\n}".to_string())];
        assert_eq!(missing_ghosts(&out, &files), vec![("hire".to_string(), "prover::ghost::declare_global_mut<specs::transfer_spec::SpecTransferAddress, address>();".to_string())]);
    }

    #[test]
    fn finds_a_spec_that_timed_out() {
        let out = "error: verification out of resources/timeout (global timeout set to 45s)\n    ┌─ ./sources/pass_specs.move:3:1\n    │\n";
        let files = vec![("sources/pass_specs.move".to_string(), "module x;\n\nfun set_token_spec<Q, T>(pass: &mut Pass<Q>) {\n}".to_string())];
        assert_eq!(timed_out(out, &files), vec![("pass".to_string(), "set_token".to_string())]);
        assert!(timed_out(OUTPUT, &files).is_empty());
    }

    #[test]
    fn finds_an_uncovered_abort_and_its_source_line() {
        let out = "error: code should not abort\n   ┌─ /root/goliath/examples/toy_vault/sources/vault.move:28:5\n   │\n28 │     assert!(amount <= v.balance, EInsufficient);\n❌ vault_specs::withdraw_spec_Check (1.2s)\n✅ vault_specs::withdraw_spec_Assume\n";
        assert_eq!(uncovered_aborts(out), vec![(("vault".to_string(), "withdraw".to_string()), "/root/goliath/examples/toy_vault/sources/vault.move:28".to_string())]);
        assert!(uncovered_aborts(OUTPUT).is_empty());
    }
}
