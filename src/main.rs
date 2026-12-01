//! goliath: infer formal specs for Sui Move packages from execution traces.
//!
//!   goliath fuzz <package-dir> [rounds] [iterations]
//!       Writes tests/goliath_fuzz.move (random call sequences over the package's public functions), runs it with
//!       `sui move test --trace` for <rounds> rounds of up to <iterations> sequences (an abort ends a round early),
//!       then converts every trace as `goliath trace` does.
//!
//!   goliath trace <package-dir> [out.dtrace]
//!       Reads <package-dir>/traces/*.json.zst (from `sui move test --trace`) and writes Daikon input.
//!
//!   goliath prove <package-dir>
//!       Runs Daikon on <package>.dtrace, turns its invariants into Sui Prover specs in <package-dir>/goliath_specs,
//!       and keeps only what the prover proves (Houdini). Writes goliath_specs/REPORT.md.
//!
//!   goliath run <package-dir> [rounds] [iterations]
//!       fuzz, then prove.
//!
//!   Options for prove and run:
//!     --only <fn>[,<fn>...]   check only these functions (`name` or `module::name`): fewer specs per prover call,
//!                             so each gets the prover's full attention and a run takes a fraction of the time
//!     --timeout <seconds>     prover time limit per call (default 120, or GOLIATH_TIMEOUT)
//!     --budget <90m|2h|...>   start no new prover round after this long; the report keeps what was proven
//!     --jobs <n>              prover jobs at once, one per function (default 3; each takes about 1 GB)
//!     --resume                carry over what the last goliath_specs/REPORT.md settled (proven, refuted, too
//!                             costly, aborts described or uncovered) and check only the rest
//!
//!   Option for fuzz and run:
//!     --with-tests            also trace the package's own unit tests and learn from those runs too: tests reach
//!                             functions and states random calls rarely do, and break coincidences the fuzzer leaves

use goliath::daikon::DtraceWriter;
use goliath::houdini::{self, Aborts, Verdict};
use goliath::spec::Kind;
use goliath::trace::{convert, read_trace, Signatures, Stats};
use goliath::{harness, invariants, spec};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: goliath run <package-dir> [rounds] [iterations]\n       goliath fuzz <package-dir> [rounds] [iterations]\n       goliath trace <package-dir> [out.dtrace]\n       goliath prove <package-dir>\n\noptions for run and prove: --only <fn>[,<fn>...]  --timeout <seconds>  --budget <90m|2h>  --jobs <n>  --resume\noption for run and fuzz: --with-tests";

fn main() -> ExitCode {
    let (args, opts) = match parse_options(std::env::args().skip(1).collect()) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("goliath: {e}");
            return ExitCode::FAILURE;
        }
    };
    let with_tests = opts.with_tests;
    let num = |i: usize, default: u32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(default);
    let result = match args.first().map(String::as_str) {
        Some("run") if args.len() >= 2 => fuzz(Path::new(&args[1]), num(2, 16), num(3, 25), with_tests).and_then(|()| prove(Path::new(&args[1]), &opts)),
        Some("fuzz") if args.len() >= 2 => fuzz(Path::new(&args[1]), num(2, 16), num(3, 25), with_tests),
        Some("trace") if args.len() >= 2 => trace(Path::new(&args[1]), args.get(2).map(PathBuf::from)),
        Some("prove") if args.len() >= 2 => prove(Path::new(&args[1]), &opts),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("goliath: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Options {
    only: Vec<String>,
    with_tests: bool,
    /// Prover jobs at once (default 3: each job holds a prover and Z3, about 1 GB).
    jobs: usize,
    budget: Option<Duration>,
    /// Carry over what the last REPORT.md settled instead of proving it again.
    resume: bool,
}

/// "90m", "2h", "1h30m", or plain minutes.
fn parse_budget(s: &str) -> Option<Duration> {
    if let Ok(m) = s.parse::<u64>() {
        return (m > 0).then(|| Duration::from_secs(m * 60));
    }
    let (mut total, mut num) = (0u64, String::new());
    for ch in s.chars() {
        match ch {
            '0'..='9' => num.push(ch),
            'h' | 'm' | 's' => {
                let n: u64 = num.parse().ok()?;
                total += n * match ch { 'h' => 3600, 'm' => 60, _ => 1 };
                num.clear();
            }
            _ => return None,
        }
    }
    (num.is_empty() && total > 0).then(|| Duration::from_secs(total))
}

/// Splits the options off the arguments. `--timeout` reaches the prover through GOLIATH_TIMEOUT.
fn parse_options(raw: Vec<String>) -> Result<(Vec<String>, Options), String> {
    let mut args = Vec::new();
    let mut opts = Options { only: Vec::new(), with_tests: false, jobs: 3, budget: None, resume: false };
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--only" => {
                let list = it.next().ok_or("--only needs a comma-separated list of functions")?;
                opts.only.extend(list.split(',').map(str::trim).filter(|f| !f.is_empty()).map(String::from));
            }
            "--timeout" => {
                let t = it.next().filter(|t| t.parse::<u32>().map_or(false, |n| n > 0)).ok_or("--timeout needs a number of seconds")?;
                std::env::set_var("GOLIATH_TIMEOUT", t);
            }
            "--with-tests" => opts.with_tests = true,
            "--resume" => opts.resume = true,
            "--jobs" => {
                opts.jobs = it.next().and_then(|j| j.parse::<usize>().ok()).filter(|j| *j > 0).ok_or("--jobs needs a number")?;
            }
            "--budget" => {
                opts.budget = Some(it.next().as_deref().and_then(parse_budget).ok_or("--budget needs a duration like 90m, 2h or 1h30m")?);
            }
            _ => args.push(a),
        }
    }
    Ok((args, opts))
}

/// Whether `module::function` is one of the `--only` names (`name` or `module::name`); everything is, with no `--only`.
fn focused(only: &[String], module: &str, function: &str) -> bool {
    only.is_empty() || only.iter().any(|o| o == function || *o == format!("{module}::{function}"))
}

/// The package name from Move.toml's `[package] name = "..."`.
fn package_name(dir: &Path) -> Result<String, String> {
    let toml = std::fs::read_to_string(dir.join("Move.toml")).map_err(|e| format!("{}/Move.toml: {e}", dir.display()))?;
    toml.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("name").map(|r| r.trim_start().trim_start_matches('=').trim().trim_matches('"').to_string()))
        .ok_or_else(|| "Move.toml has no package name".to_string())
}

fn prove(dir: &Path, opts: &Options) -> Result<(), String> {
    let only = &opts.only[..];
    let package = package_name(dir)?;
    let pkg = harness::read_package(dir, &package)?;
    let dtrace_path = dir.join(format!("{package}.dtrace"));
    let dtrace = std::fs::read_to_string(&dtrace_path).map_err(|e| format!("{}: {e} (run `goliath fuzz` first)", dtrace_path.display()))?;
    let jar = std::env::var("DAIKON_JAR").unwrap_or_else(|_| format!("{}/tools/daikon-5.9.0/daikon.jar", std::env::var("HOME").unwrap_or_default()));
    let out = Command::new("java")
        .args(["-cp", &jar, "daikon.Daikon", "--no_show_progress", "--nohierarchy", "--no_text_output", "-o", "/dev/null"])
        .arg(&dtrace_path)
        .output();
    // --no_text_output suppresses the listing we need; run again for text when the flags above aren't accepted.
    let text = match out {
        Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).contains(":::") => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => {
            let o = Command::new("java").args(["-cp", &jar, "daikon.Daikon"]).arg(&dtrace_path).output().map_err(|e| format!("running Daikon: {e}"))?;
            if !o.status.success() {
                return Err(format!("Daikon failed:\n{}", String::from_utf8_lossy(&o.stderr)));
            }
            String::from_utf8_lossy(&o.stdout).to_string()
        }
    };
    std::fs::write(dir.join(format!("{package}.invariants.txt")), &text).map_err(|e| e.to_string())?;
    let report = invariants::parse_daikon_output(&text);
    let mut set = spec::candidates(&pkg, &report, &spec::read_types(&dtrace));
    if !only.is_empty() {
        let unknown: Vec<&String> = only.iter().filter(|o| !pkg.functions.iter().any(|f| focused(std::slice::from_ref(*o), &f.module, &f.name))).collect();
        if !unknown.is_empty() {
            return Err(format!("--only: no public function named {}", unknown.iter().map(|u| format!("`{u}`")).collect::<Vec<_>>().join(", ")));
        }
        set.candidates.retain(|c| focused(only, &c.module, &c.function));
        set.skipped.retain(|(f, _, _)| f.split_once("::").map_or(true, |(m, n)| focused(only, m, n)));
        eprintln!("goliath: checking only {}", only.join(", "));
    }
    let n_ensures = set.candidates.iter().filter(|c| c.kind == Kind::Ensures).count();
    eprintln!("goliath: {n_ensures} candidate postconditions, {} candidate abort conditions ({} left out: see the report)", set.candidates.len() - n_ensures, set.skipped.len());
    let specs_dir = dir.join("goliath_specs");
    shadow_package(dir, &specs_dir.join("package"))?;
    let report_path = specs_dir.join("REPORT.md");
    let mut settings = houdini::Settings { jobs: opts.jobs, deadline: opts.budget.map(|b| Instant::now() + b), ..Default::default() };
    if opts.resume {
        match std::fs::read_to_string(&report_path) {
            Ok(old) => {
                let (prior, prior_aborts) = read_prior(&old, &set);
                let decided = |k: Kind| set.candidates.iter().filter(|c| c.kind == k && prior.contains_key(&c.id)).count();
                eprintln!(
                    "goliath: resuming from REPORT.md: {} postconditions and {} abort conditions already decided, aborts of {} functions settled",
                    decided(Kind::Ensures),
                    decided(Kind::Asserts),
                    prior_aborts.len()
                );
                settings.prior = prior;
                settings.prior_aborts = prior_aborts;
            }
            Err(_) => eprintln!("goliath: --resume: no earlier REPORT.md, starting fresh"),
        }
    }
    eprintln!(
        "goliath: {} prover jobs at once{}",
        settings.jobs,
        opts.budget.map(|b| format!(", time budget {} min", b.as_secs() / 60)).unwrap_or_default()
    );
    let outcome = houdini::run(&pkg, &set, &specs_dir, "package", &houdini::sui_prover, &settings, &mut |m| eprintln!("goliath: {m}"), &mut |o| {
        let _ = std::fs::write(&report_path, render_report(&package, only, &set, o, false));
    })?;
    let proven = |k: Kind| outcome.verdicts.iter().filter(|(c, v)| c.kind == k && *v == Verdict::Proven).count();
    eprintln!(
        "goliath: {} postconditions and {} abort conditions proven{} -> {}",
        proven(Kind::Ensures),
        proven(Kind::Asserts),
        if outcome.stopped_early { " (stopped by the time budget)" } else { "" },
        specs_dir.display()
    );
    std::fs::write(&report_path, render_report(&package, only, &set, &outcome, true)).map_err(|e| e.to_string())?;
    Ok(())
}

/// What an earlier REPORT.md settled, matched to this run's candidates by function, kind and Daikon text (ids can
/// differ between runs). Carried over: proven and timed-out postconditions, refuted candidates of either kind, and
/// functions whose aborts were described or found uncovered at a source line, with their proven and implied abort
/// conditions. Not carried: what didn't compile or failed in the prover (Goliath may have been fixed since), and
/// anything not checked yet.
fn read_prior(report: &str, set: &spec::SpecSet) -> (std::collections::BTreeMap<usize, Verdict>, std::collections::BTreeMap<(String, String), Aborts>) {
    use std::collections::BTreeMap;
    let id_of = |kind: Kind, func: &str, daikon: &str| {
        let (m, f) = func.split_once("::")?;
        set.candidates.iter().find(|c| c.kind == kind && c.module == m && c.function == f && c.daikon == daikon).map(|c| c.id)
    };
    // `- `m::f` goliath#N...: `daikon`...` → ("m::f", "...", "daikon", rest after the daikon text).
    fn item(line: &str) -> Option<(&str, &str, &str, &str)> {
        let rest = line.strip_prefix("- `")?;
        let (func, rest) = rest.split_once('`')?;
        let (mid, rest) = rest.split_once(": `")?;
        let (daikon, tail) = rest.split_once('`')?;
        Some((func, mid, daikon, tail))
    }
    let mut prior = BTreeMap::new();
    let mut aborts = BTreeMap::new();
    let mut section = "";
    for line in report.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            section = h;
            continue;
        }
        if section.starts_with("When each function aborts") {
            let Some(rest) = line.strip_prefix("- `") else { continue };
            let Some((func, rest)) = rest.split_once("`: ") else { continue };
            let Some((m, f)) = func.split_once("::") else { continue };
            let key = (m.to_string(), f.to_string());
            if rest.starts_with("proven never to abort") {
                aborts.insert(key, Aborts::Described);
            } else if let Some(conds) = rest.strip_prefix("proven to abort exactly when one of these is false: ") {
                // `d1` (goliath#a), `d2` (goliath#b)
                for part in conds.split(" (goliath#").filter_map(|p| p.rsplit_once('`').map(|(a, _)| a)) {
                    if let Some(id) = part.rsplit_once('`').and_then(|(_, d)| id_of(Kind::Asserts, func, d)) {
                        prior.insert(id, Verdict::Proven);
                    }
                }
                aborts.insert(key, Aborts::Described);
            } else if let Some(loc) = rest.split_once("It can abort at `").and_then(|(_, r)| r.split_once('`')).map(|(l, _)| l) {
                // A prover failure may be fixed by now: that function is checked again.
                if !loc.starts_with("(the prover failed") {
                    aborts.insert(key, Aborts::Uncovered(loc.to_string()));
                }
            }
            continue;
        }
        let Some((func, mid, daikon, tail)) = item(line) else { continue };
        let found = match section {
            s if s.starts_with("Proven postconditions") => id_of(Kind::Ensures, func, daikon).map(|id| (id, Verdict::Proven)),
            s if s.starts_with("Timed out") => id_of(Kind::Ensures, func, daikon).map(|id| (id, Verdict::TimedOut)),
            s if s.starts_with("Implied by the others") => id_of(Kind::Asserts, func, daikon).map(|id| (id, Verdict::Redundant)),
            s if s.starts_with("Refuted by the prover") => {
                let kind = if mid.contains("(abort condition)") { Kind::Asserts } else { Kind::Ensures };
                let round = tail.trim().strip_prefix("(round ").and_then(|r| r.trim_end_matches(')').parse().ok()).unwrap_or(0);
                id_of(kind, func, daikon).map(|id| (id, Verdict::Refuted(round)))
            }
            _ => None,
        };
        if let Some((id, v)) = found {
            prior.insert(id, v);
        }
    }
    (prior, aborts)
}

/// REPORT.md for an outcome; `done` is false while the run is still going (the report is rewritten every round).
fn render_report(package: &str, only: &[String], set: &spec::SpecSet, outcome: &houdini::Outcome, done: bool) -> String {
    let verdicts = &outcome.verdicts;
    let proven_of = |k: Kind| verdicts.iter().filter(|(c, v)| c.kind == k && *v == Verdict::Proven).collect::<Vec<_>>();
    let (post, pre) = (proven_of(Kind::Ensures), proven_of(Kind::Asserts));
    let pending: Vec<_> = verdicts.iter().filter(|(_, v)| *v == Verdict::Pending).collect();

    let mut r = String::new();
    let _ = writeln!(r, "# Goliath report: {package}\n\nCandidates come from Daikon on fuzzing traces; only what the Sui Prover proved is in the specs.\n");
    if !done {
        let _ = writeln!(r, "**Still running.** This report is rewritten after every prover round; what it lists as proven stays proven.\n");
    } else if outcome.stopped_early {
        let _ = writeln!(r, "**Stopped by the time budget.** Everything listed as proven is proven; {} postconditions were never checked (see the end), and abort conditions are only listed for functions that got that far.\n", pending.len());
    }
    if !only.is_empty() {
        let _ = writeln!(r, "Checked only: {}.\n", only.iter().map(|o| format!("`{o}`")).collect::<Vec<_>>().join(", "));
    }
    let _ = writeln!(r, "## Proven postconditions ({})\n\nWhat holds whenever the function returns.\n", post.len());
    for (c, _) in &post {
        let _ = writeln!(r, "- `{}::{}` goliath#{}: `{}`", c.module, c.function, c.id, c.daikon);
    }
    let _ = writeln!(r, "\n## When each function aborts\n");
    for ((m, f), a) in &outcome.aborts {
        match a {
            Aborts::Described => {
                let conds: Vec<String> = pre.iter().filter(|(c, _)| &c.module == m && &c.function == f).map(|(c, _)| format!("`{}` (goliath#{})", c.daikon, c.id)).collect();
                if conds.is_empty() {
                    let _ = writeln!(r, "- `{m}::{f}`: proven never to abort");
                } else {
                    let _ = writeln!(r, "- `{m}::{f}`: proven to abort exactly when one of these is false: {}", conds.join(", "));
                }
            }
            Aborts::Uncovered(loc) => {
                let _ = writeln!(r, "- `{m}::{f}`: not fully described. It can abort at `{loc}` in a way no candidate covers, so its spec keeps `ignore_abort`. A condition for that abort never held on every fuzzed call, or isn't translatable yet.");
            }
        }
    }
    let _ = writeln!(r, "\n## Refuted by the prover\n\nTrue on every fuzzed run, false in general: the fuzzer never reached the counterexample. For an abort condition, that means some call succeeds while it is false.\n");
    for (c, v) in verdicts {
        if let Verdict::Refuted(round) = v {
            let what = if c.kind == Kind::Asserts { "abort condition" } else { "postcondition" };
            let _ = writeln!(r, "- `{}::{}` goliath#{} ({what}): `{}` (round {round})", c.module, c.function, c.id, c.daikon);
        }
    }
    let _ = writeln!(r, "\n## Implied by the others\n\nProven abort conditions left out of the spec: the function stays fully described without them.\n");
    for (c, v) in verdicts {
        if *v == Verdict::Redundant {
            let _ = writeln!(r, "- `{}::{}` goliath#{}: `{}`", c.module, c.function, c.id, c.daikon);
        }
    }
    let _ = writeln!(r, "\n## Didn't compile\n");
    for (c, v) in verdicts {
        if let Verdict::DidNotCompile(_, msg) = v {
            let _ = writeln!(r, "- `{}::{}` goliath#{}: `{}` ({msg})", c.module, c.function, c.id, c.daikon);
        }
    }
    let _ = writeln!(r, "\n## Timed out\n\nThe prover ran out of time even checking these alone: unknown, not refuted.\n");
    for (c, v) in verdicts {
        if *v == Verdict::TimedOut {
            let _ = writeln!(r, "- `{}::{}` goliath#{}: `{}`", c.module, c.function, c.id, c.daikon);
        }
    }
    if !pending.is_empty() {
        let _ = writeln!(r, "\n## Not checked yet\n");
        for (c, _) in &pending {
            let _ = writeln!(r, "- `{}::{}` goliath#{}: `{}`", c.module, c.function, c.id, c.daikon);
        }
    }
    let _ = writeln!(r, "\n## Not translated\n");
    for (f, text, why) in &set.skipped {
        let _ = writeln!(r, "- `{f}`: `{text}` ({why})");
    }
    r
}

/// The package as the prover should see it: `Move.toml` and `sources/` only. The prover compiles dependencies in test
/// mode, which would pull in `tests/` (the fuzz harness, a fixture, the package's own tests), and its pinned Sui
/// framework can differ from the CLI's in test-only helpers, so those may not compile there. Specs never need them.
/// Relative `local = "..."` dependency paths are made absolute so they still resolve from the copy.
fn shadow_package(dir: &Path, to: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to.join("sources")).map_err(|e| e.to_string())?;
    let base = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    let toml = std::fs::read_to_string(dir.join("Move.toml")).map_err(|e| e.to_string())?;
    let mut out = String::new();
    for line in toml.lines() {
        let rewritten = match line.split_once("local = \"") {
            Some((head, rest)) => match rest.split_once('"') {
                Some((path, tail)) if !path.starts_with('/') => format!("{head}local = \"{}\"{tail}", base.join(path).display()),
                _ => line.to_string(),
            },
            None => line.to_string(),
        };
        out.push_str(&rewritten);
        out.push('\n');
    }
    std::fs::write(to.join("Move.toml"), out).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(dir.join("sources")).map_err(|e| e.to_string())?.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("move") {
            std::fs::copy(&p, to.join("sources").join(entry.file_name())).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn fuzz(dir: &Path, rounds: u32, iterations: u32, with_tests: bool) -> Result<(), String> {
    let package = package_name(dir)?;
    // A fixture (tests/goliath_fixture.move) replaces constructor discovery: its setup, actions and teardown drive the
    // package, and the traces still record the package's own calls.
    let pkg = match harness::read_fixture(dir, &package)? {
        Some(fixture) => {
            eprintln!("goliath: using {} ({} actions)", harness::FIXTURE, fixture.functions.iter().filter(|f| f.name.starts_with("act_")).count());
            fixture
        }
        None => harness::read_package(dir, &package)?,
    };
    let (source, skipped) = harness::generate(&pkg);
    std::fs::create_dir_all(dir.join("tests")).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("tests").join("goliath_fuzz.move"), source).map_err(|e| e.to_string())?;
    for (f, why) in &skipped {
        eprintln!("goliath: not fuzzed: {f} ({why})");
    }
    // Start from a clean trace directory so old runs don't mix in.
    let _ = std::fs::remove_dir_all(dir.join("traces"));
    // The package's own tests run first and their traces are set aside: a later full run would rerun the harness too,
    // overwriting the fuzz traces of the same name.
    let own_tests = dir.join("goliath_test_traces");
    if with_tests {
        let _ = std::fs::remove_dir_all(&own_tests);
        let out = sui().args(["move", "test", "--trace"]).current_dir(dir).output().map_err(|e| format!("running sui: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        if !text.contains("Running Move unit tests") {
            return Err(format!("the package's tests didn't run:\n{text}{}", String::from_utf8_lossy(&out.stderr)));
        }
        std::fs::rename(dir.join("traces"), &own_tests).map_err(|e| format!("setting the tests' traces aside: {e}"))?;
        let mut kept = 0;
        for entry in std::fs::read_dir(&own_tests).map_err(|e| e.to_string())?.flatten() {
            if entry.file_name().to_string_lossy().contains("goliath_fuzz") {
                let _ = std::fs::remove_file(entry.path());
            } else {
                kept += 1;
            }
        }
        // A failing test still leaves a trace of what ran; it just means the package's own suite is red.
        let failed = text.lines().filter(|l| l.starts_with("[ FAIL") && !l.contains("goliath_fuzz")).count();
        eprintln!("goliath: traced {kept} of the package's own tests{}", if failed > 0 { format!(" ({failed} failed)") } else { String::new() });
    }
    let mut aborted_rounds = 0;
    for round in 1..=rounds {
        let out = sui()
            .args(["move", "test", "goliath_sequence", "--trace", "--rand-num-iters", &iterations.to_string()])
            .current_dir(dir)
            .output()
            .map_err(|e| format!("running sui: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        // A test failure here is a sequence that aborted, which is expected; only a harness that never reached the test
        // runner (a compile error) is a problem.
        if !text.contains("Running Move unit tests") {
            return Err(format!("the generated harness didn't run (round {round}):\n{text}{}", String::from_utf8_lossy(&out.stderr)));
        }
        if !out.status.success() {
            aborted_rounds += 1;
        }
    }
    eprintln!("goliath: {rounds} rounds ({aborted_rounds} ended early by an abort)");
    if with_tests {
        for entry in std::fs::read_dir(&own_tests).map_err(|e| e.to_string())?.flatten() {
            std::fs::rename(entry.path(), dir.join("traces").join(entry.file_name())).map_err(|e| format!("adding the tests' traces: {e}"))?;
        }
        let _ = std::fs::remove_dir_all(&own_tests);
    }
    trace(dir, None)
}

/// The Sui CLI: SUI_BIN, or `sui` on PATH (a package may need a newer one than the default).
fn sui() -> Command {
    Command::new(std::env::var("SUI_BIN").unwrap_or_else(|_| "sui".into()))
}

fn trace(dir: &Path, out: Option<PathBuf>) -> Result<(), String> {
    let package = package_name(dir)?;
    let sig = Signatures::load(dir, &package)?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("traces"))
        .map_err(|e| format!("{}/traces: {e} (run `sui move test --trace` first)", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".json.zst") || p.to_string_lossy().ends_with(".json"))
        .collect();
    files.sort();
    let mut w = DtraceWriter::new();
    let mut stats = Stats::default();
    for f in &files {
        convert(&read_trace(f)?, &sig, &mut w, &mut stats).map_err(|e| format!("{}: {e}", f.display()))?;
    }
    let out = out.unwrap_or_else(|| dir.join(format!("{package}.dtrace")));
    let out_of_range = w.out_of_range;
    std::fs::write(&out, w.finish()).map_err(|e| format!("{}: {e}", out.display()))?;
    eprintln!(
        "goliath: {} trace files -> {} returned and {} aborted calls -> {}{}{}",
        files.len(),
        stats.returned,
        stats.aborted,
        out.display(),
        if out_of_range > 0 { format!(" ({out_of_range} values beyond i64 written as nonsensical)") } else { String::new() },
        if stats.skipped.is_empty() { String::new() } else { format!(" ({} samples skipped: {})", stats.skipped.len(), stats.skipped[0]) },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_time_budget() {
        assert_eq!(parse_budget("90"), Some(Duration::from_secs(90 * 60)));
        assert_eq!(parse_budget("90m"), Some(Duration::from_secs(90 * 60)));
        assert_eq!(parse_budget("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_budget("1h30m"), Some(Duration::from_secs(5400)));
        for bad in ["", "0", "0m", "1x", "h", "30m5"] {
            assert_eq!(parse_budget(bad), None, "{bad}");
        }
    }

    #[test]
    fn options_come_off_the_arguments() {
        let raw = ["prove", "pkg", "--jobs", "5", "--budget", "45m", "--only", "a,m::b"].map(String::from).to_vec();
        let (args, o) = parse_options(raw).unwrap();
        assert_eq!(args, vec!["prove", "pkg"]);
        assert_eq!((o.jobs, o.budget, o.only), (5, Some(Duration::from_secs(2700)), vec!["a".to_string(), "m::b".to_string()]));
        assert!(parse_options(vec!["--jobs".into(), "0".into()]).is_err());
    }
}
