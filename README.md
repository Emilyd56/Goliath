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

## Fixtures: real packages

Most real packages can't be driven by discovering a constructor: they need shared objects, capabilities, a clock,
generic coin types, hot potatoes. A package can add `tests/goliath_fixture.move`:

```move
#[test_only]
module my_pkg::goliath_fixture;

public struct World { sc: Scenario }
public fun setup(): World { /* create and share everything, as your own tests do */ }
public fun teardown(w: World) { let World { sc } = w; sc.end(); }

// Actions: any name starting act_, a &mut World plus integers, bools and addresses.
public fun act_spend(w: &mut World, amount: u64, who: address) {
    w.sc.next_tx(who);
    let mut b = w.sc.take_shared<Box<COIN>>();
    balance::destroy_for_testing(b.spend(amount % 400, w.sc.ctx()));
    ts::return_shared(b);
}
```

Goliath then fuzzes the actions instead. The traces still record every call the actions make into the package's own
modules, so the specs are about the real functions, generic ones included (specs carry the type parameters). Actions
that take an `address` get one of `@0xA11CE`, `@0xB0B`, `@0xCA401`, so use those as the fixture's roles.

[`examples/spend_box`](examples/spend_box) is a generic shared `Box<phantom T>` holding a `Balance<T>`. Goliath proves
that `spend` returns exactly the amount asked for and raises `spent` by exactly that amount, that only the spender can
spend and the limit never drops below what's spent, and that `raise_limit` aborts exactly when the sender isn't the
owner or the new limit is lower. It also names the two aborts it can't describe yet, with their lines.

## Usage

```
goliath run   <package-dir> [rounds] [iterations]   # fuzz, then prove
goliath fuzz  <package-dir> [rounds] [iterations]   # harness + traced runs -> <package>.dtrace
goliath trace <package-dir> [out.dtrace]            # convert existing traces/ from `sui move test --trace`
goliath prove <package-dir>                         # Daikon + spec generation + Houdini -> goliath_specs/
```

On a large package, `--only <fn>[,<fn>...]` (a name or `module::name`) checks just those functions, and
`--timeout <seconds>` changes the prover's limit per call (default 120). Fewer specs per call means each gets the
prover's full attention: `goliath prove pkg --only spend,withdraw --timeout 300`.

`--with-tests` (fuzz and run) also traces the package's own unit tests and learns from those runs alongside the
random ones. Random calls give variety, which breaks coincidences; hand-written tests reach functions and states
random calls rarely get to, including the failures `#[expected_failure]` tests are written to hit. On one real
package, adding its 120 tests took Daikon from 43 functions observed to 120, and from 10 with recorded aborts to 49.

Long runs stay bounded:

- Each function is its own prover job, `--jobs <n>` at once (default 3; each holds a prover and Z3, about 1 GB). A
  function that checks out is settled even when another in the same round doesn't, and the slowest one no longer
  holds up the rest.
- A function that runs out of prover time is halved once; after a second timeout its conditions are checked alone,
  each as its own job (as many at once as `--jobs`), and one that times out on a single condition is reported as too
  costly instead of retried.
- `--budget 90m` (or `2h`, `1h30m`) starts no new prover round after that long. REPORT.md is rewritten after every
  round, so stopping early, by budget or by hand, keeps everything proven so far.
- `--resume` picks up where the last run's REPORT.md left off: proven and refuted candidates, functions given up as
  too costly, and aborts already described or found uncovered are carried over, so the next run spends its budget on
  the rest. Rerunning a finished toy_vault with `--resume` makes no prover calls and writes the same report.

## Setup (Linux or WSL)

- Rust, and the `sui` CLI (tested with 1.64 and 1.83; set `SUI_BIN` to pick one).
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
  3. minimizing: proven abort conditions are removed (one per function per round, all functions at once), and a
     removal stands if the function remains fully described.

  The prover runs on a sources-only copy of the package (`goliath_specs/package/`): it compiles dependencies in test
  mode, and its pinned Sui framework can differ from the CLI's in test-only helpers. Each spec module repeats its
  module's imports, and when a target reaches code whose prover spec writes ghost variables (`sui::transfer`), the loop
  adds the declarations the prover asks for and reruns.
- **Candidate shaping**: pairwise sums of numeric values are recorded so cap checks (`balance + amount <= cap`)
  become candidates; each strict inequality also gets a non-strict twin; candidates true for any unsigned values, and
  restatements of a candidate already kept (compared in a canonical form), are dropped.

## Limits (today)

- Proving takes minutes on a small package and much longer on a large one: every Houdini round is a full prover run.
- Fields need a public accessor (or a `#[test_only]` one), read one level deep; `Balance`/`Coin` amounts read through
  `.value()`. Otherwise the candidate is listed as not translated.
- Without a fixture, generic functions aren't fuzzed, and objects are built only through constructors whose arguments
  are plain values. Vectors aren't traced.
- Conditions with products (`amount * bps / 10000`) aren't inferred, so aborts that depend on them are reported, not
  described.
- Random fuzzing reaches shallow states. A candidate refuted by the prover is never wrong, but a property that needs
  a deep state to show up may never become a candidate.

## History

The first version (January 2025) was a regex template generator that emitted the same coin specs for any file. This
is a rewrite around the original idea: use fuzzing output to write formal specs.

MIT License.
