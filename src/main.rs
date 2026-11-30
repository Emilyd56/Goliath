//! goliath: infer formal specs for Sui Move packages from execution traces.
//!
//!   goliath trace <package-dir> [out.dtrace]
//!       Reads <package-dir>/traces/*.json.zst (from `sui move test --trace`) and writes Daikon input.

use goliath::daikon::DtraceWriter;
use goliath::trace::{convert, read_trace, Signatures, Stats};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("trace") if args.len() >= 2 => trace(Path::new(&args[1]), args.get(2).map(PathBuf::from)),
        _ => Err("usage: goliath trace <package-dir> [out.dtrace]".to_string()),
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
