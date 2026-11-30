# Goliath report: toy_vault

Candidates come from Daikon on fuzzing traces; only what the Sui Prover proved is in the specs.

## Proven postconditions (15)

What holds whenever the function returns.

- `vault::deposit` goliath#15: `v.owner == orig(v.owner)`
- `vault::deposit` goliath#16: `v.cap == orig(v.cap)`
- `vault::deposit` goliath#18: `v.balance <= v.cap`
- `vault::deposit` goliath#20: `v.balance >= orig(amount)`
- `vault::deposit` goliath#22: `v.cap >= orig(amount)`
- `vault::deposit` goliath#23: `v.balance - orig(v.balance) - orig(amount) == 0`
- `vault::new` goliath#28: `return0.owner == orig(sender)`
- `vault::new` goliath#29: `return0.cap == orig(cap)`
- `vault::new` goliath#30: `return0.balance == 0`
- `vault::withdraw` goliath#41: `v.owner == orig(v.owner)`
- `vault::withdraw` goliath#42: `v.owner == orig(sender)`
- `vault::withdraw` goliath#43: `v.cap == orig(v.cap)`
- `vault::withdraw` goliath#44: `return0 == orig(amount)`
- `vault::withdraw` goliath#50: `return0 <= orig(v.balance)`
- `vault::withdraw` goliath#51: `v.balance + return0 - orig(v.balance) == 0`

## When each function aborts

- `vault::deposit`: not fully described. It can abort at `../sources/vault.move:22` in a way no candidate covers, so its spec keeps `ignore_abort`. A condition for that abort never held on every fuzzed call, or isn't translatable yet.
- `vault::new`: proven never to abort
- `vault::withdraw`: proven to abort exactly when one of these is false: `v.owner == sender` (goliath#52), `v.balance >= amount` (goliath#54)

## Refuted by the prover

True on every fuzzed run, false in general: the fuzzer never reached the counterexample. For an abort condition, that means some call succeeds while it is false.

- `vault::deposit` goliath#17 (postcondition): `v.balance >= 1` (round 1)
- `vault::deposit` goliath#19 (postcondition): `v.balance > orig(v.balance)` (round 1)
- `vault::deposit` goliath#21 (postcondition): `v.cap > orig(v.balance)` (round 2)
- `vault::deposit` goliath#25 (abort condition): `amount >= 1` (round 4)
- `vault::new` goliath#31 (postcondition): `return0.cap >= 1` (round 1)
- `vault::new` goliath#32 (postcondition): `return0.balance < return0.cap` (round 2)
- `vault::new` goliath#33 (abort condition): `cap >= 1` (round 4)
- `vault::withdraw` goliath#45 (postcondition): `v.balance < v.cap` (round 1)
- `vault::withdraw` goliath#46 (postcondition): `v.balance != return0` (round 1)
- `vault::withdraw` goliath#47 (postcondition): `v.balance < orig(v.balance)` (round 1)
- `vault::withdraw` goliath#48 (postcondition): `v.cap > return0` (round 1)
- `vault::withdraw` goliath#49 (postcondition): `v.cap > orig(v.balance)` (round 1)
- `vault::withdraw` goliath#53 (abort condition): `v.balance < v.cap` (round 4)
- `vault::withdraw` goliath#55 (abort condition): `v.cap > amount` (round 5)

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
- `vault::balance`: `v.balance >= 0` (an accessor other specs read through)
- `vault::balance`: `v.cap >= 1` (an accessor other specs read through)
- `vault::balance`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::cap`: `v.cap == return0` (an accessor other specs read through)
- `vault::cap`: `v.balance >= 0` (an accessor other specs read through)
- `vault::cap`: `v.cap >= 1` (an accessor other specs read through)
- `vault::cap`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::cap`: `v.balance >= 0` (an accessor other specs read through)
- `vault::cap`: `v.cap >= 1` (an accessor other specs read through)
- `vault::cap`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::owner`: `v.owner == return0` (an accessor other specs read through)
- `vault::owner`: `v.balance >= 0` (an accessor other specs read through)
- `vault::owner`: `v.cap >= 1` (an accessor other specs read through)
- `vault::owner`: `v.balance < v.cap` (an accessor other specs read through)
- `vault::owner`: `v.balance >= 0` (an accessor other specs read through)
- `vault::owner`: `v.cap >= 1` (an accessor other specs read through)
- `vault::owner`: `v.balance < v.cap` (an accessor other specs read through)
