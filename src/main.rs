//! goliath: infer formal specs for Sui Move packages from execution traces.
//!
//!   goliath fuzz <package-dir> [rounds] [iterations]
//!       Writes tests/goliath_fuzz.move (random call sequences over the package's public functions), runs it with
//!       `sui move test --trace` for <rounds> rounds of up to <iterations> sequences (an abort ends a round early),
//!       then converts every trace as `goliath trace` does.
//!
//!   goliath trace <package-dir> [out.dtrace]
//!       Reads <package-dir>/traces/*.json.zst (from `sui move test --trace`) and writes Daikon input.

use goliath::daikon::DtraceWriter;
use goliath::harness;
use goliath::trace::{convert, read_trace, Signatures, Stats};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: goliath fuzz <package-dir> [rounds] [iterations]\n       goliath trace <package-dir> [out.dtrace]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, default: u32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(default);
    let result = match args.first().map(String::as_str) {
        Some("fuzz") if args.len() >= 2 => fuzz(Path::new(&args[1]), num(2, 20), num(3, 50)),
        Some("trace") if args.len() >= 2 => trace(Path::new(&args[1]), args.get(2).map(PathBuf::from)),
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

/// The package name from Move.toml's `[package] name = "..."`.
fn package_name(dir: &Path) -> Result<String, String> {
    let toml = std::fs::read_to_string(dir.join("Move.toml")).map_err(|e| format!("{}/Move.toml: {e}", dir.display()))?;
    toml.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("name").map(|r| r.trim_start().trim_start_matches('=').trim().trim_matches('"').to_string()))
        .ok_or_else(|| "Move.toml has no package name".to_string())
}

fn fuzz(dir: &Path, rounds: u32, iterations: u32) -> Result<(), String> {
    let package = package_name(dir)?;
    let pkg = harness::read_package(dir, &package)?;
    let (source, skipped) = harness::generate(&pkg);
    std::fs::create_dir_all(dir.join("tests")).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("tests").join("goliath_fuzz.move"), source).map_err(|e| e.to_string())?;
    for (f, why) in &skipped {
        eprintln!("goliath: not fuzzed: {f} ({why})");
    }
    // Start from a clean trace directory so old runs don't mix in.
    let _ = std::fs::remove_dir_all(dir.join("traces"));
    let mut aborted_rounds = 0;
    for round in 1..=rounds {
        let out = Command::new("sui")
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
    trace(dir, None)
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
