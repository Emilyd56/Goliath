# Goliath report: toy_vault

Candidates come from Daikon on fuzzing traces; only what the Sui Prover proved is in the specs.

## Proven postconditions (19)

What holds whenever the function returns.

- `vault::deposit` goliath#15: `v.owner == orig(v.owner)`
- `vault::deposit` goliath#16: `v.cap == orig(v.cap)`
- `vault::deposit` goliath#18: `v.balance <= v.cap`
- `vault::deposit` goliath#20: `v.balance >= orig(v.balance)`
- `vault::deposit` goliath#21: `v.balance >= orig(amount)`
- `vault::deposit` goliath#23: `v.cap >= orig(v.balance)`
- `vault::deposit` goliath#24: `v.cap >= orig(amount)`
- `vault::deposit` goliath#25: `v.balance - orig(v.balance) - orig(amount) == 0`
- `vault::new` goliath#42: `return0.owner == orig(sender)`
- `vault::new` goliath#43: `return0.cap == orig(cap)`
- `vault::new` goliath#44: `return0.balance == 0`
- `vault::new` goliath#47: `return0.balance <= return0.cap`
- `vault::withdraw` goliath#56: `v.owner == orig(v.owner)`
- `vault::withdraw` goliath#57: `v.owner == orig(sender)`
- `vault::withdraw` goliath#58: `v.cap == orig(v.cap)`
- `vault::withdraw` goliath#59: `return0 == orig(amount)`
- `vault::withdraw` goliath#65: `v.balance <= orig(v.balance)`
- `vault::withdraw` goliath#71: `return0 <= orig(v.balance)`
- `vault::withdraw` goliath#72: `v.balance + return0 - orig(v.balance) == 0`

## When each function aborts

- `vault::deposit`: proven to abort exactly when one of these is false: `v.cap >= sum(amount,v.balance)` (goliath#35)
- `vault::new`: proven never to abort
- `vault::withdraw`: proven to abort exactly when one of these is false: `v.owner == sender` (goliath#73), `v.balance >= amount` (goliath#78)

## Refuted by the prover

True on every fuzzed run, false in general: the fuzzer never reached the counterexample. For an abort condition, that means some call succeeds while it is false.

- `vault::deposit` goliath#17 (postcondition): `v.balance >= 1` (round 1)
- `vault::deposit` goliath#19 (postcondition): `v.balance > orig(v.balance)` (round 1)
- `vault::deposit` goliath#22 (postcondition): `v.cap > orig(v.balance)` (round 2)
- `vault::deposit` goliath#26 (abort condition): `amount >= 1` (round 5)
- `vault::deposit` goliath#27 (abort condition): `sum(amount,v.balance) >= 1` (round 6)
- `vault::deposit` goliath#28 (abort condition): `v.balance < v.cap` (round 6)
- `vault::deposit` goliath#30 (abort condition): `v.balance < sum(amount,v.balance)` (round 6)
- `vault::deposit` goliath#31 (abort condition): `v.balance < sum(amount,v.cap)` (round 7)
- `vault::deposit` goliath#33 (abort condition): `v.balance < sum(v.balance,v.cap)` (round 8)
- `vault::deposit` goliath#36 (abort condition): `v.cap < sum(amount,v.cap)` (round 7)
- `vault::deposit` goliath#37 (abort condition): `amount < sum(amount,v.cap)` (round 9)
- `vault::deposit` goliath#39 (abort condition): `sum(amount,v.balance) < sum(amount,v.cap)` (round 8)
- `vault::new` goliath#45 (postcondition): `return0.cap >= 1` (round 1)
- `vault::new` goliath#46 (postcondition): `return0.balance < return0.cap` (round 2)
- `vault::new` goliath#48 (abort condition): `cap >= 1` (round 5)
- `vault::withdraw` goliath#60 (postcondition): `return0 >= 1` (round 1)
- `vault::withdraw` goliath#61 (postcondition): `v.balance < v.cap` (round 1)
- `vault::withdraw` goliath#62 (postcondition): `v.balance <= v.cap` (round 2)
- `vault::withdraw` goliath#63 (postcondition): `v.balance != return0` (round 1)
- `vault::withdraw` goliath#64 (postcondition): `v.balance < orig(v.balance)` (round 2)
- `vault::withdraw` goliath#66 (postcondition): `v.cap > return0` (round 2)
- `vault::withdraw` goliath#67 (postcondition): `v.cap >= return0` (round 3)
- `vault::withdraw` goliath#68 (postcondition): `v.cap > orig(v.balance)` (round 1)
- `vault::withdraw` goliath#69 (postcondition): `v.cap >= orig(v.balance)` (round 2)
- `vault::withdraw` goliath#70 (postcondition): `return0 < orig(v.balance)` (round 1)
- `vault::withdraw` goliath#74 (abort condition): `amount >= 1` (round 5)
- `vault::withdraw` goliath#75 (abort condition): `v.balance < v.cap` (round 5)
- `vault::withdraw` goliath#76 (abort condition): `v.balance <= v.cap` (round 6)
- `vault::withdraw` goliath#77 (abort condition): `v.balance > amount` (round 5)
- `vault::withdraw` goliath#79 (abort condition): `v.balance < sum(amount,v.balance)` (round 6)
- `vault::withdraw` goliath#80 (abort condition): `v.balance < sum(amount,v.cap)` (round 7)
- `vault::withdraw` goliath#81 (abort condition): `v.balance <= sum(amount,v.cap)` (round 8)
- `vault::withdraw` goliath#82 (abort condition): `v.balance < sum(v.balance,v.cap)` (round 8)
- `vault::withdraw` goliath#83 (abort condition): `v.cap > amount` (round 6)
- `vault::withdraw` goliath#84 (abort condition): `v.cap >= amount` (round 7)
- `vault::withdraw` goliath#85 (abort condition): `v.cap != sum(amount,v.balance)` (round 5)
- `vault::withdraw` goliath#86 (abort condition): `v.cap < sum(amount,v.cap)` (round 7)
- `vault::withdraw` goliath#87 (abort condition): `v.cap < sum(v.balance,v.cap)` (round 8)
- `vault::withdraw` goliath#88 (abort condition): `amount < sum(amount,v.balance)` (round 9)
- `vault::withdraw` goliath#89 (abort condition): `amount < sum(amount,v.cap)` (round 9)
- `vault::withdraw` goliath#90 (abort condition): `amount < sum(v.balance,v.cap)` (round 10)
- `vault::withdraw` goliath#92 (abort condition): `sum(amount,v.balance) < sum(amount,v.cap)` (round 6)
- `vault::withdraw` goliath#93 (abort condition): `sum(amount,v.balance) <= sum(amount,v.cap)` (round 7)
- `vault::withdraw` goliath#94 (abort condition): `sum(amount,v.balance) < sum(v.balance,v.cap)` (round 7)
- `vault::withdraw` goliath#95 (abort condition): `sum(amount,v.balance) <= sum(v.balance,v.cap)` (round 8)
- `vault::withdraw` goliath#96 (abort condition): `sum(amount,v.cap) < sum(v.balance,v.cap)` (round 6)

## Implied by the others

Proven abort conditions left out of the spec: the function stays fully described without them.

- `vault::deposit` goliath#29: `v.balance <= v.cap`
- `vault::deposit` goliath#32: `v.balance <= sum(amount,v.cap)`
- `vault::deposit` goliath#34: `v.cap >= amount`
- `vault::deposit` goliath#38: `amount <= sum(v.balance,v.cap)`
- `vault::deposit` goliath#40: `sum(amount,v.balance) <= sum(amount,v.cap)`
- `vault::deposit` goliath#41: `sum(amount,v.balance) <= sum(v.balance,v.cap)`
- `vault::withdraw` goliath#91: `amount <= sum(v.balance,v.cap)`
- `vault::withdraw` goliath#97: `sum(amount,v.cap) <= sum(v.balance,v.cap)`

## Didn't compile


## Not translated

- `vault::balance`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::balance`: `v.balance >= 0` (true for any unsigned values)
- `vault::balance`: `v.balance >= 0` (true for any unsigned values)
- `vault::balance`: `v.cap <= sum(v.balance,v.cap)` (true for any unsigned values)
- `vault::balance`: `v.balance + v.cap - sum(v.balance,v.cap) == 0` (true for any unsigned values)
- `vault::cap`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::cap`: `v.balance >= 0` (true for any unsigned values)
- `vault::cap`: `v.balance >= 0` (true for any unsigned values)
- `vault::cap`: `v.cap <= sum(v.balance,v.cap)` (true for any unsigned values)
- `vault::cap`: `v.balance + v.cap - sum(v.balance,v.cap) == 0` (true for any unsigned values)
- `vault::deposit`: `v.balance >= 0` (true for any unsigned values)
- `vault::deposit`: `v.cap <= sum(v.balance,v.cap)` (true for any unsigned values)
- `vault::deposit`: `amount <= sum(amount,v.balance)` (true for any unsigned values)
- `vault::deposit`: `v.balance + v.cap - sum(v.balance,v.cap) == 0` (true for any unsigned values)
- `vault::deposit`: `v.balance + amount - sum(amount,v.balance) == 0` (true for any unsigned values)
- `vault::deposit`: `v.cap + amount - sum(amount,v.cap) == 0` (true for any unsigned values)
- `vault::owner`: `v.owner == orig(v.owner)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.balance == orig(v.balance)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.cap == orig(v.cap)` (always true (an immutable reference doesn't change))
- `vault::owner`: `v.balance >= 0` (true for any unsigned values)
- `vault::owner`: `v.balance >= 0` (true for any unsigned values)
- `vault::owner`: `v.cap <= sum(v.balance,v.cap)` (true for any unsigned values)
- `vault::owner`: `v.balance + v.cap - sum(v.balance,v.cap) == 0` (true for any unsigned values)
- `vault::withdraw`: `v.balance + v.cap - sum(v.balance,v.cap) == 0` (true for any unsigned values)
- `vault::withdraw`: `v.balance + amount - sum(amount,v.balance) == 0` (true for any unsigned values)
- `vault::withdraw`: `v.cap + amount - sum(amount,v.cap) == 0` (true for any unsigned values)
- `vault::balance`: `v.balance == return0` (an accessor other specs read through)
- `vault::balance`: `v.cap >= 1` (an accessor other specs read through)
- `vault::balance`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::balance`: `v.cap >= 1` (an accessor other specs read through)
- `vault::balance`: `sum(v.balance,v.cap) >= 1` (an accessor other specs read through)
- `vault::balance`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::balance`: `v.balance < sum(v.balance,v.cap)` (an accessor other specs read through)
- `vault::cap`: `v.cap == return0` (an accessor other specs read through)
- `vault::cap`: `v.cap >= 1` (an accessor other specs read through)
- `vault::cap`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::cap`: `v.cap >= 1` (an accessor other specs read through)
- `vault::cap`: `sum(v.balance,v.cap) >= 1` (an accessor other specs read through)
- `vault::cap`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::cap`: `v.balance < sum(v.balance,v.cap)` (an accessor other specs read through)
- `vault::owner`: `v.owner == return0` (an accessor other specs read through)
- `vault::owner`: `v.cap >= 1` (an accessor other specs read through)
- `vault::owner`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::owner`: `v.cap >= 1` (an accessor other specs read through)
- `vault::owner`: `sum(v.balance,v.cap) >= 1` (an accessor other specs read through)
- `vault::owner`: `v.balance <= v.cap` (an accessor other specs read through)
- `vault::owner`: `v.balance < sum(v.balance,v.cap)` (an accessor other specs read through)
