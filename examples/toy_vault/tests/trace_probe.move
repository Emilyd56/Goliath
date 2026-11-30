#[test_only]
module toy_vault::trace_probe;

use toy_vault::vault;

#[test]
fun probe() {
    let mut ctx = tx_context::dummy();
    let mut v = vault::new(100, &mut ctx);
    v.deposit(40);
    let got = v.withdraw(15, &ctx);
    assert!(got == 15);
    sui::test_utils::destroy(v);
}
