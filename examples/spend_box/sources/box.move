/// A shared box of any coin type that a named spender may draw from, up to a limit the owner can only raise.
/// Generic and shared, so Goliath drives it through tests/goliath_fixture.move rather than a constructor.
module spend_box::box;

use sui::balance::Balance;

const ENotSpender: u64 = 1;
const EOverLimit: u64 = 2;
const EEmpty: u64 = 3;
const ENotOwner: u64 = 4;
const ELower: u64 = 5;

public struct Box<phantom T> has key {
    id: UID,
    owner: address,
    spender: address,
    funds: Balance<T>,
    limit: u64,
    spent: u64,
}

/// A box owned by the sender, holding `funds`, that `spender` may draw up to `limit` from.
public fun create<T>(spender: address, limit: u64, funds: Balance<T>, ctx: &mut TxContext): Box<T> {
    Box { id: object::new(ctx), owner: ctx.sender(), spender, funds, limit, spent: 0 }
}

public fun share<T>(b: Box<T>) {
    transfer::share_object(b)
}

/// The spender draws `amount`, within the limit and what the box holds.
public fun spend<T>(b: &mut Box<T>, amount: u64, ctx: &TxContext): Balance<T> {
    assert!(ctx.sender() == b.spender, ENotSpender);
    assert!(amount <= b.limit - b.spent, EOverLimit);
    assert!(amount <= b.funds.value(), EEmpty);
    b.spent = b.spent + amount;
    b.funds.split(amount)
}

/// Anyone may add funds.
public fun refill<T>(b: &mut Box<T>, more: Balance<T>) {
    b.funds.join(more);
}

/// The owner raises the limit; it never goes down.
public fun raise_limit<T>(b: &mut Box<T>, limit: u64, ctx: &TxContext) {
    assert!(ctx.sender() == b.owner, ENotOwner);
    assert!(limit >= b.limit, ELower);
    b.limit = limit;
}

public fun owner<T>(b: &Box<T>): address { b.owner }
public fun spender<T>(b: &Box<T>): address { b.spender }
public fun limit<T>(b: &Box<T>): u64 { b.limit }
public fun spent<T>(b: &Box<T>): u64 { b.spent }
public fun held<T>(b: &Box<T>): u64 { b.funds.value() }
