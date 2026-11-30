//! The real Daikon output for examples/toy_vault (from examples/synthetic_vault) parses as expected.

use goliath::invariants::{parse_daikon_output, Parsed, Point};

#[test]
fn toy_vault_output_parses() {
    let r = parse_daikon_output(include_str!("fixtures/toy_vault.daikon.txt"));
    assert_eq!(r.len(), 3, "deposit, new, withdraw");
    let exit = |f: &str| r[&("toy_vault::vault".to_string(), f.to_string())].points[&Point::Exit].clone();
    let ok = |v: &[Parsed]| v.iter().filter_map(|p| if let Parsed::Ok(i) = p { Some(i.text.clone()) } else { None }).collect::<Vec<_>>();
    let w = ok(&exit("withdraw"));
    assert!(w.contains(&"return0 == orig(amount)".to_string()));
    assert!(w.contains(&"v.balance + return0 - orig(v.balance) == 0".to_string()));
    assert!(w.contains(&"v.owner == orig(sender)".to_string()));
    let d = ok(&exit("deposit"));
    assert!(d.contains(&"v.balance - orig(amount) - orig(v.balance) == 0".to_string()));
    // Every "one of" line is skipped, never translated.
    for f in ["deposit", "new", "withdraw"] {
        assert!(exit(f).iter().all(|p| !matches!(p, Parsed::Ok(i) if i.text.contains(" one of "))));
    }
}
