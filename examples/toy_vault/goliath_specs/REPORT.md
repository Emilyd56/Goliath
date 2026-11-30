# Goliath report: toy_vault

Candidates come from Daikon on fuzzing traces; only what the Sui Prover proved is in the specs.

## Proven (15)

- `vault::deposit` goliath#9: `v.owner == orig(v.owner)`
- `vault::deposit` goliath#10: `v.cap == orig(v.cap)`
- `vault::deposit` goliath#12: `v.balance <= v.cap`
- `vault::deposit` goliath#14: `v.balance >= orig(amount)`
- `vault::deposit` goliath#16: `v.cap >= orig(amount)`
- `vault::deposit` goliath#17: `v.balance - orig(v.balance) - orig(amount) == 0`
- `vault::new` goliath#18: `return0.owner == orig(sender)`
- `vault::new` goliath#19: `return0.cap == orig(cap)`
- `vault::new` goliath#20: `return0.balance == 0`
- `vault::withdraw` goliath#27: `v.owner == orig(v.owner)`
- `vault::withdraw` goliath#28: `v.owner == orig(sender)`
- `vault::withdraw` goliath#29: `v.cap == orig(v.cap)`
- `vault::withdraw` goliath#30: `return0 == orig(amount)`
- `vault::withdraw` goliath#36: `return0 <= orig(v.balance)`
- `vault::withdraw` goliath#37: `v.balance + return0 - orig(v.balance) == 0`

## Refuted by the prover

True on every fuzzed run, false in general: the fuzzer never reached the counterexample.

- `vault::deposit` goliath#11: `v.balance >= 1` (round 1)
- `vault::deposit` goliath#13: `v.balance > orig(v.balance)` (round 1)
- `vault::deposit` goliath#15: `v.cap > orig(v.balance)` (round 2)
- `vault::new` goliath#21: `return0.cap >= 1` (round 1)
- `vault::new` goliath#22: `return0.balance < return0.cap` (round 2)
- `vault::withdraw` goliath#31: `v.balance < v.cap` (round 1)
- `vault::withdraw` goliath#32: `v.balance != return0` (round 1)
- `vault::withdraw` goliath#33: `v.balance < orig(v.balance)` (round 1)
- `vault::withdraw` goliath#34: `v.cap > return0` (round 1)
- `vault::withdraw` goliath#35: `v.cap > orig(v.balance)` (round 1)

## Didn't compile


## Not translated

- `vault::balance`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.balance == return0` (an accessor other specs read through)
- `vault::balance`: `v.balance >= 0` (an accessor other specs read through)
- `vault::balance`: `v.cap >= 1` (an accessor other specs read through)
- `vault::balance`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::cap`: `v.cap == return0` (an accessor other specs read through)
- `vault::cap`: `v.balance >= 0` (an accessor other specs read through)
- `vault::cap`: `v.cap >= 1` (an accessor other specs read through)
- `vault::cap`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::owner`: `v.owner == return0` (an accessor other specs read through)
- `vault::owner`: `v.balance >= 0` (an accessor other specs read through)
- `vault::owner`: `v.cap >= 1` (an accessor other specs read through)
- `vault::owner`: `v.balance < v.cap` (an accessor other specs read through)
