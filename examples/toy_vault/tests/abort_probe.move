#[test_only]
module toy_vault::abort_probe;
use toy_vault::vault;
#[test, expected_failure(abort_code = 3, location = toy_vault::vault)]
fun overdraw() {
    let mut ctx = tx_context::dummy();
    let mut v = vault::new(100, &mut ctx);
    v.deposit(10);
    let _ = v.withdraw(50, &ctx);
    sui::test_utils::destroy(v);
}
