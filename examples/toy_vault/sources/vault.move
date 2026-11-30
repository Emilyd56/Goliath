/// A deliberately small vault with known invariants, used to check that Goliath rediscovers them:
/// balance never exceeds cap, the owner never changes, deposit adds exactly the amount,
/// withdraw removes exactly the amount and returns it, and only the owner can withdraw.
module toy_vault::vault;

const ECapExceeded: u64 = 1;
const ENotOwner: u64 = 2;
const EInsufficient: u64 = 3;

public struct Vault has key, store {
    id: UID,
    owner: address,
    balance: u64,
    cap: u64,
}

public fun new(cap: u64, ctx: &mut TxContext): Vault {
    Vault { id: object::new(ctx), owner: ctx.sender(), balance: 0, cap }
}

public fun deposit(v: &mut Vault, amount: u64) {
    assert!(amount <= v.cap - v.balance, ECapExceeded);
    v.balance = v.balance + amount;
}

public fun withdraw(v: &mut Vault, amount: u64, ctx: &TxContext): u64 {
    assert!(ctx.sender() == v.owner, ENotOwner);
    assert!(amount <= v.balance, EInsufficient);
    v.balance = v.balance - amount;
    amount
}

public fun balance(v: &Vault): u64 { v.balance }
public fun cap(v: &Vault): u64 { v.cap }
public fun owner(v: &Vault): address { v.owner }
