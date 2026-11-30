/// Goliath fixture for spend_box: one shared Box<COIN> and actions anyone may try. Goliath's senders are the roles:
/// @0xA11CE owns the box, @0xB0B is its spender, @0xCA401 is a stranger.
#[test_only]
module spend_box::goliath_fixture;

use spend_box::box::{Self, Box};
use sui::balance;
use sui::test_scenario::{Self as ts, Scenario};

public struct COIN has drop {}

const OWNER: address = @0xA11CE;
const SPENDER: address = @0xB0B;

public struct World { sc: Scenario }

public fun setup(): World {
    let mut sc = ts::begin(OWNER);
    box::create<COIN>(SPENDER, 500, balance::create_for_testing(300), sc.ctx()).share();
    sc.next_tx(SPENDER);
    World { sc }
}

public fun teardown(w: World) {
    let World { sc } = w;
    sc.end();
}

public fun act_spend(w: &mut World, amount: u64, who: address) {
    w.sc.next_tx(who);
    let mut b = w.sc.take_shared<Box<COIN>>();
    let got = b.spend(amount % 400, w.sc.ctx());
    balance::destroy_for_testing(got);
    ts::return_shared(b);
}

public fun act_refill(w: &mut World, amount: u64) {
    w.sc.next_tx(OWNER);
    let mut b = w.sc.take_shared<Box<COIN>>();
    b.refill(balance::create_for_testing(amount % 400));
    ts::return_shared(b);
}

public fun act_raise_limit(w: &mut World, limit: u64, who: address) {
    w.sc.next_tx(who);
    let mut b = w.sc.take_shared<Box<COIN>>();
    b.raise_limit(limit % 2_000, w.sc.ctx());
    ts::return_shared(b);
}
