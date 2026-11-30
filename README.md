# Goliath

Goliath writes formal specifications for Sui Move packages from fuzzing. It fuzzes a package, infers the properties
that held on every run, and keeps only the ones the [Sui Prover](https://github.com/asymptotic-code/sui-prover)
proves. You get a spec package where every `ensures` is proven, plus a report of what was tried.

```
your Move package
      │
 ① fuzz      goliath writes a random-sequence harness; `sui move test --trace` runs it and records every call
      │
 ② infer     Daikon finds what always held: "balance == old balance + amount", "owner == sender", ...
      │
 ③ translate each candidate becomes an `ensures` in a Sui Prover spec package
      │
 ④ prove     Houdini loop: run the prover, drop what it refutes, repeat until everything left is proven
      ▼
 goliath_specs/  (proven specs)  +  REPORT.md  (proven / refuted / not translated)
```

Fuzzing alone finds properties that are only true of the runs it happened to try. A prover alone needs someone to
write the properties. Together, the fuzzer proposes and the prover decides.

## Example

`examples/toy_vault` is a small vault with known rules. `goliath run examples/toy_vault` (about 3.5 minutes: 526
traces, 1728 completed calls) proves 15 of 25 candidates, including every rule the vault was written with:

```move
#[mode(spec), ext(spec(prove, ignore_abort, target = toy_vault::vault::withdraw))]
fun withdraw_spec(v: &mut Vault, amount: u64, ctx: &TxContext): u64 {
    let old_v = clone!(v);
    let result = vault::withdraw(v, amount, ctx);
    ensures(v.owner() == ctx.sender()); // goliath#28: v.owner == orig(sender)
    ensures(result.to_int() == amount.to_int()); // goliath#30: return0 == orig(amount)
    ensures(v.balance().to_int().add(result.to_int()).sub(old_v.balance().to_int()) == 0u256.to_int()); // goliath#37
    ...
}
```

The refuted candidates held on every fuzzed call but are false in general, for example "a deposit always increases
the balance" (not for `deposit(0)`).

It also proves exactly when each function aborts, matching the vault's `assert!` lines one for one:

| Function | Proven to abort exactly when |
|---|---|
| `deposit` | `amount + balance > cap` |
| `withdraw` | `sender != owner`, or `amount > balance` |
| `new` | never |

See [`examples/toy_vault/goliath_specs/REPORT.md`](examples/toy_vault/goliath_specs/REPORT.md).

## Usage

```
goliath run   <package-dir> [rounds] [iterations]   # fuzz, then prove
goliath fuzz  <package-dir> [rounds] [iterations]   # harness + traced runs -> <package>.dtrace
goliath trace <package-dir> [out.dtrace]            # convert existing traces/ from `sui move test --trace`
goliath prove <package-dir>                         # Daikon + spec generation + Houdini -> goliath_specs/
```

## Setup (Linux or WSL)

- Rust, and the `sui` CLI (tested with 1.64).
- Java 17+ and [Daikon](https://plse.cs.washington.edu/daikon/) (tested with 5.9.0). Goliath looks for
  `~/tools/daikon-5.9.0/daikon.jar`, or set `DAIKON_JAR`.
- The Sui Prover, built from source (`cargo install --locked --path crates/sui-prover`), with Z3 and
  **Asymptotic's Boogie fork** built with .NET 8 (`asymptotic-code/boogie`, as the prover's CI does; stock Boogie
  2.15.8 rejects the prover's options). Goliath uses `BOOGIE_EXE` and `Z3_EXE`, defaulting to `~/tools/boogie-asym`
  and `~/bin/z3`.

```
cargo build --release
./target/release/goliath run examples/toy_vault
```

## How each stage works

- **Harness** (`src/harness.rs`): finds a constructor for each struct (a public function returning it), then makes
  12 random calls per sequence to the package's other public functions, with random integers (mostly small; huge
  ones stay below 2^52 so Daikon can fit exact equations), addresses and senders from a fixed pool. 32 independent
  `#[random_test]`s per run, because an abort ends a random test's remaining iterations.
- **Traces** (`src/trace.rs`): reads Sui's execution traces. Arguments come from `OpenFrame` (with object snapshots
  behind references), post-state from writes through `&mut`, returns from `CloseFrame`, aborts from
  `ExecutionError`. Parameter names come from the build's debug info. The sender is read from `tx_context::sender`,
  because the `TxContext` struct field is a placeholder in current Sui.
- **Daikon input** (`src/daikon.rs`): a successful call is a matched ENTER/EXIT pair (so post-state relates to
  `orig(...)`), and an aborted call goes to its own ABORT point so failing inputs don't weaken what's inferred.
- **Specs** (`src/spec.rs`): fields are read through the package's accessors, numbers are compared as unbounded
  integers, and every `ensures` is tagged so the prover's errors map back to candidates.
- **Houdini** (`src/houdini.rs`), three phases:
  1. postconditions (`ensures`, with `ignore_abort`): drop refuted or uncompilable candidates, rerun until nothing is
     refuted;
  2. abort conditions: what held before every successful call becomes `asserts`, and `ignore_abort` goes. A too-strict
     one is refuted and dropped; an abort nothing covers is reported with its source line, and that function keeps
     `ignore_abort`;
  3. minimizing: each proven abort condition is removed in turn, and stays out if the function remains fully
     described.
- **Candidate shaping**: pairwise sums of numeric values are recorded so cap checks (`balance + amount <= cap`)
  become candidates; each strict inequality also gets a non-strict twin; candidates true for any unsigned values are
  dropped.

## Limits (today)

- Proving takes minutes, because every Houdini round is a full prover run.
- Fields need a public accessor (or a `#[test_only]` one); otherwise the candidate is listed as not translated.
- No generic functions, and only constructors whose arguments are plain values. Objects are built only through
  the package's own constructors.
- Random fuzzing reaches shallow states. A candidate refuted by the prover is never wrong, but a property that needs
  a deep state to show up may never become a candidate.

## History

The first version (January 2025) was a regex template generator that emitted the same coin specs for any file. This
is a rewrite around the original idea: use fuzzing output to write formal specs.

MIT License.
