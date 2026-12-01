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
//!
//! Every round runs one prover job per function, several at once: functions are independent, so one that checks out
//! is settled even when another in the same round doesn't, and the slowest function no longer holds up the rest.

use crate::harness::Package;
use crate::spec::{package_files, Candidate, Kind, SpecSet};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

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
    /// Not checked yet: the run is still going, or its time budget ran out first.
    Pending,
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
    /// The time budget ran out before every phase finished.
    pub stopped_early: bool,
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

type Fn = (String, String);

fn fn_of(c: &Candidate) -> Fn {
    (c.module.clone(), c.function.clone())
}

/// How a run uses the machine and the clock, and what an earlier run already settled.
#[derive(Default)]
pub struct Settings {
    /// Prover jobs at once. Each function is its own job, so the slowest function no longer holds up the others.
    pub jobs: usize,
    /// No new round starts after this; the run then reports what it has.
    pub deadline: Option<Instant>,
    /// Verdicts carried over from an earlier run (`--resume`): those candidates aren't checked again. A postcondition
    /// stands on its own and a refuted abort condition is too strict whatever else is kept, so both carry over; so does
    /// a function given up as too costly.
    pub prior: BTreeMap<usize, Verdict>,
    /// Functions whose aborts an earlier run settled (described, or uncovered at a source line): phase 2 skips them.
    pub prior_aborts: BTreeMap<(String, String), Aborts>,
}

/// What one round found, over all its per-function jobs.
#[derive(Default)]
struct Round {
    /// Per function: whether its job checked out with nothing blamed, timed out or uncovered.
    fn_ok: BTreeMap<Fn, bool>,
    blamed: Vec<(usize, bool, String)>,
    timeouts: Vec<Fn>,
    uncovered: Vec<(Fn, String)>,
    /// Jobs that failed without pointing at anything, with the prover's first error line.
    failed: Vec<(Fn, String)>,
    ghosts_added: bool,
    /// Candidates checked alone, each as its own job: proven, timed out, or failed without naming a line.
    alone_ok: Vec<usize>,
    alone_timeouts: Vec<usize>,
    alone_failed: Vec<(usize, String)>,
}

type Prove<'a> = &'a (dyn std::ops::Fn(&Path) -> Result<(bool, String), String> + Sync);

struct Ctx<'a> {
    pkg: &'a Package,
    set: &'a SpecSet,
    specs_dir: &'a Path,
    package_path: &'a str,
    prove: Prove<'a>,
    jobs: usize,
}

/// Writes one spec package per function under `jobs/`, runs the prover on them in parallel, and reads each output
/// against its own files (line numbers only mean something within one job). A function in `alone` gets one job per
/// candidate instead, so its candidates are checked one at a time but all at once.
fn prove_round(
    ctx: &Ctx,
    keep: &dyn std::ops::Fn(&Candidate) -> bool,
    checks: &dyn std::ops::Fn(&str, &str) -> bool,
    alone: &BTreeSet<Fn>,
    ghosts: &mut BTreeMap<String, Vec<String>>,
    log: &mut dyn FnMut(&str),
) -> Result<Round, String> {
    let fns: BTreeSet<Fn> = ctx.set.candidates.iter().filter(|c| keep(c)).map(fn_of).collect();
    let mut work = Vec::new();
    for f in &fns {
        let jobs: Vec<Option<usize>> = if alone.contains(f) {
            ctx.set.candidates.iter().filter(|c| fn_of(c) == *f && keep(c)).map(|c| Some(c.id)).collect()
        } else {
            vec![None]
        };
        for one in jobs {
            let keep_f = |c: &Candidate| c.module == f.0 && c.function == f.1 && keep(c) && one.map_or(true, |id| c.id == id);
            let checks_f = |m: &str, g: &str| m == f.0 && g == f.1 && checks(m, g);
            let files = package_files(ctx.pkg, &format!("../../{}", ctx.package_path), ctx.set, &keep_f, &checks_f, &|_, g| ghosts.get(g).cloned().unwrap_or_default());
            if files.len() <= 1 {
                continue; // nothing to check for it
            }
            let name = format!("{}__{}{}", f.0, f.1, one.map(|id| format!("__{id}")).unwrap_or_default());
            let dir = ctx.specs_dir.join("jobs").join(name);
            write_files(&dir, &files)?;
            work.push((f.clone(), one, dir, files));
        }
    }
    let dirs: Vec<PathBuf> = work.iter().map(|w| w.2.clone()).collect();
    let results = run_jobs(&dirs, ctx.prove, ctx.jobs);
    let mut r = Round::default();
    for ((f, one, _, files), result) in work.into_iter().zip(results) {
        let (ok, output) = result?;
        if learn_ghosts(ghosts, &output, &files, log) {
            r.ghosts_added = true;
            continue;
        }
        let (b, t, u) = (blamed(&output, &files), timed_out(&output, &files), uncovered_aborts(&output));
        let attributed = !(b.is_empty() && t.is_empty() && u.is_empty());
        if let Some(id) = one {
            if !t.is_empty() {
                r.alone_timeouts.push(id);
            } else if ok && !attributed {
                r.alone_ok.push(id);
            } else if !ok && !attributed {
                r.alone_failed.push((id, first_error(&output)));
            }
            r.blamed.extend(b);
            continue;
        }
        if !ok && !attributed {
            r.failed.push((f.clone(), first_error(&output)));
        }
        r.fn_ok.insert(f, ok && !attributed);
        r.blamed.extend(b);
        r.timeouts.extend(t);
        r.uncovered.extend(u);
    }
    Ok(r)
}

/// Runs the prover on each directory, at most `jobs` at once; results in the same order.
fn run_jobs(dirs: &[PathBuf], prove: Prove, jobs: usize) -> Vec<Result<(bool, String), String>> {
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Result<(bool, String), String>>>> = dirs.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..jobs.clamp(1, dirs.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= dirs.len() {
                    break;
                }
                let result = prove(&dirs[i]);
                *results[i].lock().unwrap() = Some(result);
            });
        }
    });
    results.into_iter().map(|m| m.into_inner().unwrap().unwrap_or_else(|| Err("a prover job didn't run".into()))).collect()
}

fn first_error(output: &str) -> String {
    let clean = strip_ansi(output);
    if let Some(l) = clean.lines().find(|l| l.starts_with("error")) {
        return l.trim().to_string();
    }
    // The prover can write Boogie that Boogie itself rejects, for example when the code reaches a Sui native it has
    // no model of: `....bpl(7468,4): Error: call to undeclared procedure: $2_protocol_config_is_feature_enabled`.
    if let Some(l) = clean.lines().find(|l| l.contains(".bpl(") && l.contains("): Error: ")) {
        return format!("the prover's own Boogie translation is broken: {}", l.split("): Error: ").nth(1).unwrap_or("").trim());
    }
    clean.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output").trim().to_string()
}

/// The verdicts so far, as an outcome: undecided postconditions are Pending, undecided abort conditions Unchecked.
fn snapshot(set: &SpecSet, verdicts: &BTreeMap<usize, Verdict>, aborts: &BTreeMap<Fn, Aborts>, stopped_early: bool) -> Outcome {
    let verdicts = set
        .candidates
        .iter()
        .map(|c| (c.clone(), verdicts.get(&c.id).cloned().unwrap_or(if c.kind == Kind::Asserts { Verdict::Unchecked } else { Verdict::Pending })))
        .collect();
    Outcome { verdicts, aborts: aborts.clone(), stopped_early }
}

/// Runs all three phases, writing the final spec package to `specs_dir` (its dependency on the package is
/// `package_path`, relative to `specs_dir`); each round's per-function packages go under `specs_dir/jobs`.
/// `prove` runs the prover on a directory and returns (succeeded, output). `checkpoint` gets the verdicts after every
/// round, so stopping a run early keeps what it proved.
#[allow(clippy::too_many_arguments)]
pub fn run(
    pkg: &Package,
    set: &SpecSet,
    specs_dir: &Path,
    package_path: &str,
    prove: Prove,
    settings: &Settings,
    log: &mut dyn FnMut(&str),
    checkpoint: &mut dyn FnMut(&Outcome),
) -> Result<Outcome, String> {
    let ctx = Ctx { pkg, set, specs_dir, package_path, prove, jobs: settings.jobs };
    let out_of_time = || settings.deadline.map_or(false, |d| Instant::now() >= d);
    let mut stopped = false;
    let mut verdicts: BTreeMap<usize, Verdict> = settings.prior.clone();
    let mut aborts: BTreeMap<Fn, Aborts> = settings.prior_aborts.clone();
    // Round numbers carry on from the earlier run, so "refuted in round 3" keeps one meaning in the report.
    let mut round = verdicts.values().filter_map(|v| match v { Verdict::Refuted(r) | Verdict::DidNotCompile(r, _) => Some(*r), _ => None }).max().unwrap_or(0);
    // Ghost declarations the prover asked for, by spec function; a round that adds any is rerun before judging.
    let mut ghosts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let _ = std::fs::remove_dir_all(specs_dir.join("jobs"));

    // Phase 1: postconditions. Each `ensures` stands on its own, so a function that runs out of time has half its
    // candidates set aside for a later batch. After two timeouts a function's candidates are checked alone, each as its
    // own job (as many per round as there are jobs), and one that times out alone is too costly: all its
    // postconditions are left unknown. (Halving again every time a set-aside batch came back cost a real package most
    // of a day; checking one candidate per round cost it the rest of a 2-hour budget.)
    let mut deferred: BTreeSet<usize> = BTreeSet::new();
    let mut strikes: BTreeMap<Fn, u32> = BTreeMap::new();
    let mut single: BTreeSet<Fn> = BTreeSet::new();
    loop {
        let mut alive: BTreeSet<usize> = BTreeSet::new();
        let mut taken: BTreeMap<Fn, usize> = BTreeMap::new();
        for c in set.candidates.iter().filter(|c| c.kind == Kind::Ensures && !verdicts.contains_key(&c.id)) {
            let f = fn_of(c);
            if single.contains(&f) {
                let n = taken.entry(f).or_insert(0);
                if *n < settings.jobs.max(1) {
                    *n += 1;
                    alive.insert(c.id);
                }
            } else if !deferred.contains(&c.id) {
                alive.insert(c.id);
            }
        }
        if alive.is_empty() {
            if deferred.is_empty() {
                break;
            }
            log(&format!("next batch: {} postconditions set aside after a timeout", deferred.len()));
            deferred.clear();
            continue;
        }
        if out_of_time() {
            stopped = true;
            break;
        }
        round += 1;
        let r = prove_round(&ctx, &|c| alive.contains(&c.id), &|_, _| false, &single, &mut ghosts, log)?;
        if r.ghosts_added {
            continue;
        }
        let alone = r.alone_ok.len() + r.alone_timeouts.len() + r.alone_failed.len();
        log(&format!(
            "round {round} (postconditions): {} candidates in {} functions, {} blamed, {} timed out, {} functions all proven{}",
            alive.len(),
            set.candidates.iter().filter(|c| alive.contains(&c.id)).map(fn_of).collect::<BTreeSet<_>>().len(),
            r.blamed.iter().map(|b| b.0).collect::<BTreeSet<_>>().len(),
            r.timeouts.len() + r.alone_timeouts.len(),
            r.fn_ok.values().filter(|ok| **ok).count(),
            if alone > 0 { format!(", {} of {alone} checked alone proven", r.alone_ok.len()) } else { String::new() }
        ));
        for (id, refuted, message) in r.blamed {
            verdicts.entry(id).or_insert(if refuted { Verdict::Refuted(round) } else { Verdict::DidNotCompile(round, message) });
        }
        for c in set.candidates.iter().filter(|c| alive.contains(&c.id)) {
            if r.fn_ok.get(&fn_of(c)) == Some(&true) {
                verdicts.entry(c.id).or_insert(Verdict::Proven);
            }
        }
        for (f, message) in r.failed {
            log(&format!("{}::{}: the prover failed without naming a line ({message}); its candidates this round are dropped", f.0, f.1));
            for c in set.candidates.iter().filter(|c| alive.contains(&c.id) && fn_of(c) == f) {
                verdicts.entry(c.id).or_insert(Verdict::DidNotCompile(round, format!("the prover failed: {message}")));
            }
        }
        for id in r.alone_ok {
            verdicts.entry(id).or_insert(Verdict::Proven);
        }
        for (id, message) in r.alone_failed {
            verdicts.entry(id).or_insert(Verdict::DidNotCompile(round, format!("the prover failed: {message}")));
        }
        let too_costly: BTreeSet<Fn> = set.candidates.iter().filter(|c| r.alone_timeouts.contains(&c.id)).map(fn_of).collect();
        for f in too_costly {
            for c in set.candidates.iter().filter(|c| c.kind == Kind::Ensures && fn_of(c) == f) {
                verdicts.entry(c.id).or_insert(Verdict::TimedOut);
            }
            log(&format!("{}::{} times out even with one condition: its postconditions are left unknown", f.0, f.1));
        }
        for f in r.timeouts {
            let in_f = |c: &Candidate| c.kind == Kind::Ensures && fn_of(c) == f;
            let mine: Vec<usize> = set.candidates.iter().filter(|c| alive.contains(&c.id) && !verdicts.contains_key(&c.id) && in_f(c)).map(|c| c.id).collect();
            if mine.len() <= 1 {
                let rest: Vec<usize> = set.candidates.iter().filter(|c| in_f(c) && !verdicts.contains_key(&c.id)).map(|c| c.id).collect();
                for id in rest {
                    verdicts.insert(id, Verdict::TimedOut);
                    deferred.remove(&id);
                }
                log(&format!("{}::{} times out even with one condition: its postconditions are left unknown", f.0, f.1));
                continue;
            }
            let s = strikes.entry(f.clone()).or_insert(0);
            *s += 1;
            if *s >= 2 {
                log(&format!("{}::{} timed out twice: checking its postconditions one at a time", f.0, f.1));
                for c in set.candidates.iter().filter(|c| in_f(c)) {
                    deferred.remove(&c.id);
                }
                single.insert(f);
            } else {
                deferred.extend(mine.iter().skip(mine.len() / 2));
            }
        }
        checkpoint(&snapshot(set, &verdicts, &aborts, false));
    }

    // Phase 2: abort conditions, on top of the proven postconditions.
    let proven: BTreeSet<usize> = verdicts.iter().filter(|(_, v)| **v == Verdict::Proven).map(|(id, _)| *id).collect();
    let mut checked: BTreeSet<Fn> = set.candidates.iter().filter(|c| proven.contains(&c.id) || c.kind == Kind::Asserts).map(fn_of).filter(|f| !aborts.contains_key(f)).collect();
    let none: BTreeSet<Fn> = BTreeSet::new();
    while !stopped && !checked.is_empty() {
        if out_of_time() {
            stopped = true;
            break;
        }
        let alive: BTreeSet<usize> = set.candidates.iter().filter(|c| c.kind == Kind::Asserts && !verdicts.contains_key(&c.id) && checked.contains(&fn_of(c))).map(|c| c.id).collect();
        round += 1;
        let keep = |c: &Candidate| proven.contains(&c.id) || alive.contains(&c.id);
        let is_checked = |m: &str, f: &str| checked.contains(&(m.to_string(), f.to_string()));
        let r = prove_round(&ctx, &keep, &is_checked, &none, &mut ghosts, log)?;
        if r.ghosts_added {
            continue;
        }
        // A function with nothing left to write a spec for can't be checked.
        checked.retain(|f| r.fn_ok.contains_key(f));
        let mut uncovered = r.uncovered;
        // Abort conditions are checked as a complete set, so a timeout can't be split: that function keeps ignore_abort.
        for f in r.timeouts {
            if !uncovered.iter().any(|(g, _)| *g == f) {
                uncovered.push((f, "(the prover ran out of time checking its abort conditions)".to_string()));
            }
        }
        for (f, message) in r.failed {
            uncovered.push((f, format!("(the prover failed: {message})")));
        }
        log(&format!("round {round} (abort conditions): {} candidates, {} blamed, {} functions with an uncovered abort", alive.len(), r.blamed.len(), uncovered.len()));
        for (id, refuted, message) in r.blamed {
            verdicts.entry(id).or_insert(if refuted { Verdict::Refuted(round) } else { Verdict::DidNotCompile(round, message) });
        }
        for (f, ok) in &r.fn_ok {
            if *ok && checked.remove(f) {
                for c in set.candidates.iter().filter(|c| alive.contains(&c.id) && fn_of(c) == *f) {
                    verdicts.entry(c.id).or_insert(Verdict::Proven);
                }
                aborts.insert(f.clone(), Aborts::Described);
            }
        }
        for (f, loc) in uncovered {
            if checked.remove(&f) {
                aborts.insert(f, Aborts::Uncovered(loc));
            }
        }
        checkpoint(&snapshot(set, &verdicts, &aborts, false));
    }

    // Phase 3: drop abort conditions implied by the others, so each function ends with a short exact description.
    // Removing an `asserts` can't make another one wrong; it can only leave that function's aborts uncovered, so a
    // removal stands exactly when the function still checks out. Every round tries one removal in each function, as
    // its own job; a first round tries dropping each function's sum-based conditions together.
    // A function an earlier run described was minimized there (or will be on a fresh run), so only new ones are.
    let described: BTreeSet<Fn> = aborts.iter().filter(|(_, a)| **a == Aborts::Described).map(|(f, _)| f.clone()).collect();
    let is_proven = |verdicts: &BTreeMap<usize, Verdict>, id: usize| verdicts.get(&id) == Some(&Verdict::Proven);
    let mut queues: BTreeMap<Fn, Vec<&Candidate>> = BTreeMap::new();
    for c in set.candidates.iter().filter(|c| c.kind == Kind::Asserts && is_proven(&verdicts, c.id)) {
        if described.contains(&fn_of(c)) && !settings.prior_aborts.contains_key(&fn_of(c)) {
            queues.entry(fn_of(c)).or_default().push(c);
        }
    }
    for q in queues.values_mut() {
        q.sort_by_key(|c| (!c.daikon.contains("sum("), std::cmp::Reverse(c.daikon.len())));
    }
    let mut bulk = true;
    while !stopped {
        if out_of_time() {
            stopped = true;
            break;
        }
        // This round's removals: per function, its sum-based conditions (first round) or its next one, never all of them.
        let mut removals: BTreeMap<Fn, Vec<usize>> = BTreeMap::new();
        for (f, q) in queues.iter_mut() {
            let remaining = set.candidates.iter().filter(|c| c.kind == Kind::Asserts && fn_of(c) == *f && is_proven(&verdicts, c.id)).count();
            let pick: Vec<usize> = if bulk { q.iter().filter(|c| c.daikon.contains("sum(")).map(|c| c.id).collect() } else { q.first().map(|c| vec![c.id]).unwrap_or_default() };
            if !bulk && !q.is_empty() {
                q.remove(0);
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
        // Only the functions with a removal this round are checked again.
        let keep = |k: &Candidate| removals.contains_key(&fn_of(k)) && !removed.contains(&k.id) && is_proven(&verdicts, k.id);
        let is_checked = |m: &str, f: &str| removals.contains_key(&(m.to_string(), f.to_string()));
        let r = loop {
            round += 1;
            let r = prove_round(&ctx, &keep, &is_checked, &none, &mut ghosts, log)?;
            if !r.ghosts_added {
                break r;
            }
        };
        let (mut implied, mut needed) = (0, 0);
        for (f, ids) in &removals {
            // A timeout, a blamed line or an uncovered abort all leave the function's job not ok: the removal is undone.
            if r.fn_ok.get(f) == Some(&true) {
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
        checkpoint(&snapshot(set, &verdicts, &aborts, false));
    }
    if stopped {
        log("time budget reached: no new rounds; reporting what was proven");
    }
    // Leave the spec package as the final, minimal set of what was proven.
    let keep = |k: &Candidate| verdicts.get(&k.id) == Some(&Verdict::Proven);
    let is_checked = |m: &str, f: &str| described.contains(&(m.to_string(), f.to_string()));
    write_files(specs_dir, &package_files(pkg, package_path, set, &keep, &is_checked, &|_, f| ghosts.get(f).cloned().unwrap_or_default()))?;
    let _ = std::fs::remove_dir_all(specs_dir.join("jobs"));
    Ok(snapshot(set, &verdicts, &aborts, stopped))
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


/// Runs `sui-prover` in `dir`. Boogie and Z3 come from `BOOGIE_EXE`/`Z3_EXE` when set, else from the locations the
/// README's setup uses (`~/tools/boogie-asym`, `~/bin/z3`).
pub fn sui_prover(dir: &Path) -> Result<(bool, String), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    // One stream, in order: errors go to stderr and the per-spec ✅/❌ lines to stdout, and `uncovered_aborts` needs
    // each error next to the spec line that follows it.
    // The per-check time limit: the prover's own default (45 s here) is tight for specs with dozens of conditions.
    let timeout = std::env::var("GOLIATH_TIMEOUT").ok().and_then(|t| t.parse::<u32>().ok()).unwrap_or(120);
    // Boogie stops after 5 failures per spec by default, so a function with 40 wrong candidates took 8 rounds to
    // clear. Asking for every failure lets one round drop them all.
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &format!("sui-prover --timeout {timeout} --boogie-config errorLimit:10000 2>&1")]);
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
    fn a_broken_boogie_translation_is_named() {
        let out = "🔄 vault_specs::withdraw_spec_Check\n[internal] boogie exited with compilation errors:\noutput/vault_specs::withdraw_spec_Check.bpl(7468,4): Error: call to undeclared procedure: $2_protocol_config_is_feature_enabled\n1 name resolution errors detected in output/x.bpl\n\n";
        assert_eq!(first_error(out), "the prover's own Boogie translation is broken: call to undeclared procedure: $2_protocol_config_is_feature_enabled");
    }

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

    /// A fake prover: the `slow` spec always runs out of time, everything else is proven.
    fn fake_run(deadline: Option<Instant>) -> (Outcome, usize, Vec<String>) {
        fake_run_with(Settings { jobs: 2, deadline, ..Default::default() }, false)
    }

    /// With `crowded`, `slow` runs out of time only with more than one condition, and each checks out alone.
    fn fake_run_with(settings: Settings, crowded: bool) -> (Outcome, usize, Vec<String>) {
        let deadline = settings.deadline;
        use crate::harness::Function;
        let f = |name: &str| Function { module: "m".into(), name: name.into(), type_params: String::new(), params: vec![("x".into(), "u64".into())], returns: String::new() };
        let pkg = Package { name: "p".into(), structs: Default::default(), uses: Default::default(), functions: vec![f("fast"), f("slow")] };
        let mut set = SpecSet::default();
        for id in 0..16 {
            let function = if id < 8 { "fast" } else { "slow" };
            set.candidates.push(Candidate { id, kind: Kind::Ensures, module: "m".into(), function: function.into(), daikon: format!("x >= {id}"), expr: format!("x >= {id}") });
        }
        let dir = std::env::temp_dir().join(format!("goliath_fake_{}_{}_{crowded}_{}", std::process::id(), deadline.is_some(), settings.prior.len()));
        let slow_calls = AtomicUsize::new(0);
        let prove = |d: &Path| -> Result<(bool, String), String> {
            let src = std::fs::read_to_string(d.join("sources/m_specs.move")).unwrap_or_default();
            match src.lines().position(|l| l.starts_with("fun slow_spec")) {
                Some(_) if crowded && src.matches("ensures(").count() <= 1 => {
                    slow_calls.fetch_add(1, Ordering::SeqCst);
                    Ok((true, String::new()))
                }
                Some(i) => {
                    slow_calls.fetch_add(1, Ordering::SeqCst);
                    Ok((false, format!("error: verification out of resources/timeout (global timeout set to 1s)\n    ┌─ ./sources/m_specs.move:{}:1\n", i + 1)))
                }
                None => Ok((true, String::new())),
            }
        };
        let mut log = Vec::new();
        let out = run(&pkg, &set, &dir, "package", &prove, &settings, &mut |m| log.push(m.to_string()), &mut |_| {}).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (out, slow_calls.into_inner(), log)
    }

    #[test]
    fn a_function_that_keeps_timing_out_is_given_up_without_holding_up_the_others() {
        let (out, slow_calls, log) = fake_run(None);
        let of = |f: &str| out.verdicts.iter().filter(|(c, _)| c.function == f).map(|(_, v)| v.clone()).collect::<Vec<_>>();
        assert!(of("fast").iter().all(|v| *v == Verdict::Proven), "{log:?}");
        assert!(of("slow").iter().all(|v| *v == Verdict::TimedOut), "{log:?}");
        // 8 candidates: halved once, then alone (2 jobs at once), then given up — not halved again and again.
        assert_eq!(slow_calls, 4, "{log:?}");
        assert!(!out.stopped_early);
    }

    #[test]
    fn candidates_checked_alone_run_as_many_at_once_as_there_are_jobs() {
        let (out, slow_calls, log) = fake_run_with(Settings { jobs: 2, ..Default::default() }, true);
        assert!(out.verdicts.iter().all(|(_, v)| *v == Verdict::Proven), "{log:?}");
        // Two batch timeouts, the 8 alone, then its abort-condition check; the 8 in rounds of 2: 4 rounds, not 8.
        assert_eq!(slow_calls, 2 + 8 + 1, "{log:?}");
        let alone_rounds = log.iter().filter(|l| l.contains("checked alone proven")).count();
        assert_eq!(alone_rounds, 4, "{log:?}");
    }

    #[test]
    fn a_resumed_run_does_not_check_what_was_settled() {
        // The earlier run proved `fast` and gave `slow` up as too costly: nothing is left to prove.
        let prior = (0..16).map(|id| (id, if id < 8 { Verdict::Proven } else { Verdict::TimedOut })).collect();
        let (out, slow_calls, log) = fake_run_with(Settings { jobs: 2, prior, ..Default::default() }, false);
        assert_eq!(slow_calls, 0, "{log:?}");
        assert!(!log.iter().any(|l| l.contains("(postconditions)")), "{log:?}");
        assert_eq!(out.verdicts.iter().filter(|(_, v)| *v == Verdict::Proven).count(), 8);
    }

    #[test]
    fn a_spent_budget_starts_no_round_and_leaves_postconditions_pending() {
        let (out, slow_calls, _) = fake_run(Some(Instant::now()));
        assert_eq!(slow_calls, 0);
        assert!(out.stopped_early);
        assert!(out.verdicts.iter().all(|(_, v)| *v == Verdict::Pending));
    }
}
