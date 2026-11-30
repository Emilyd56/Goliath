//! The Houdini loop: keep only the candidates the Sui Prover proves.
//!
//! Write the spec package with every remaining candidate, run `sui-prover`, drop each candidate whose `ensures` it
//! refutes (or that doesn't compile), and repeat until a run refutes nothing. Dropping one postcondition never makes
//! another one false, so what survives is proven together.

use crate::spec::{package_files, Candidate, SpecSet};
use crate::harness::Package;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// How a candidate ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    /// Refuted by the prover in this round (1-based).
    Refuted(usize),
    /// The generated Move for it didn't compile, in this round.
    DidNotCompile(usize, String),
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
        let Some(loc) = line.split("┌─").nth(1).map(str::trim) else { continue };
        let mut parts = loc.rsplitn(3, ':');
        let (_col, Some(lineno), Some(path)) = (parts.next(), parts.next().and_then(|l| l.parse::<usize>().ok()), parts.next()) else { continue };
        let path = path.trim_start_matches("./");
        let Some((_, src)) = files.iter().find(|(p, _)| path.ends_with(p.as_str())) else { continue };
        let Some(text) = src.lines().nth(lineno.saturating_sub(1)) else { continue };
        if let Some(id) = text.split("goliath#").nth(1).and_then(|r| r.split(':').next()).and_then(|n| n.parse().ok()) {
            out.push((id, message.contains("does not hold"), message.clone()));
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

/// Runs the loop, writing the spec package to `specs_dir` (its dependency on the package is `package_path`).
/// `prove` runs the prover on a directory and returns (succeeded, output).
pub fn run(
    pkg: &Package,
    set: &SpecSet,
    specs_dir: &Path,
    package_path: &str,
    prove: &mut dyn FnMut(&Path) -> Result<(bool, String), String>,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<(Candidate, Verdict)>, String> {
    let mut verdicts: Vec<(Candidate, Option<Verdict>)> = set.candidates.iter().map(|c| (c.clone(), None)).collect();
    for round in 1.. {
        let alive: BTreeSet<usize> = verdicts.iter().filter(|(_, v)| v.is_none()).map(|(c, _)| c.id).collect();
        if alive.is_empty() {
            break;
        }
        let files = package_files(pkg, package_path, set, &|c: &Candidate| alive.contains(&c.id));
        let _ = std::fs::remove_dir_all(specs_dir.join("sources"));
        for (p, text) in &files {
            let path = specs_dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::write(&path, text).map_err(|e| e.to_string())?;
        }
        let (ok, output) = prove(specs_dir)?;
        let blamed = blamed(&output, &files);
        log(&format!("round {round}: {} candidates, {} blamed", alive.len(), blamed.iter().map(|b| b.0).collect::<BTreeSet<_>>().len()));
        if ok && blamed.is_empty() {
            for (_, v) in verdicts.iter_mut().filter(|(_, v)| v.is_none()) {
                *v = Some(Verdict::Proven);
            }
            break;
        }
        if blamed.is_empty() {
            return Err(format!("round {round}: the prover failed without pointing at a candidate:\n{}", tail(&output, 40)));
        }
        for (id, refuted, message) in blamed {
            if let Some((_, v)) = verdicts.iter_mut().find(|(c, v)| c.id == id && v.is_none()) {
                *v = Some(if refuted { Verdict::Refuted(round) } else { Verdict::DidNotCompile(round, message) });
            }
        }
    }
    Ok(verdicts.into_iter().map(|(c, v)| (c, v.unwrap_or(Verdict::Proven))).collect())
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Runs `sui-prover` in `dir`. Boogie and Z3 come from `BOOGIE_EXE`/`Z3_EXE` when set, else from the locations the
/// README's setup uses (`~/tools/boogie-asym`, `~/bin/z3`).
pub fn sui_prover(dir: &Path) -> Result<(bool, String), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut cmd = Command::new("sui-prover");
    cmd.current_dir(dir);
    for (var, default) in [("BOOGIE_EXE", format!("{home}/tools/boogie-asym")), ("Z3_EXE", format!("{home}/bin/z3")), ("DOTNET_ROOT", format!("{home}/.dotnet"))] {
        if std::env::var_os(var).is_none() {
            cmd.env(var, default);
        }
    }
    let out = cmd.output().map_err(|e| format!("running sui-prover: {e}"))?;
    Ok((out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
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
}
