//! Writes a `.dtrace` for examples/toy_vault by simulating its rules with random inputs, so the Daikon half of the
//! pipeline can be checked before the fuzzer is wired in. Run: `cargo run --example synthetic_vault > vault.dtrace`,
//! then `java -cp daikon.jar daikon.Daikon vault.dtrace`.

use goliath::daikon::{DtraceWriter, Kind, Rep, Value, Var};

/// A tiny xorshift generator: no dependencies, same trace every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Vault {
    owner: &'static str,
    balance: u64,
    cap: u64,
}

fn param(name: &str, t: &str, rep: Rep) -> Var {
    Var { name: name.into(), move_type: t.into(), rep, kind: Kind::Param }
}
fn field(f: &str, t: &str, rep: Rep) -> Var {
    Var { name: format!("v.{f}"), move_type: t.into(), rep, kind: Kind::Field { enclosing: "v".into(), field: f.into() } }
}
fn state(v: &Vault) -> Vec<(Var, Value)> {
    vec![
        (field("owner", "address", Rep::Str), Value::Address(v.owner.into())),
        (field("balance", "u64", Rep::Int), Value::Int(v.balance as i128)),
        (field("cap", "u64", Rep::Int), Value::Int(v.cap as i128)),
    ]
}

fn main() {
    const OWNERS: [&str; 3] = ["0xa11ce", "0xb0b", "0xca401"];
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let mut w = DtraceWriter::new();
    let mut vaults: Vec<Vault> = Vec::new();

    for _ in 0..4000 {
        match rng.below(10) {
            // new(cap): a fresh vault owned by the sender.
            0 if vaults.len() < 8 => {
                let cap = 1 + rng.below(10_000);
                let owner = OWNERS[rng.below(3) as usize];
                let v = Vault { owner, balance: 0, cap };
                let cap_var = param("cap", "u64", Rep::Int);
                let sender = param("sender", "address", Rep::Str);
                let pre = vec![(cap_var.clone(), Value::Int(cap as i128)), (sender.clone(), Value::Address(owner.into()))];
                let ret = |f: &str, t: &str, rep| Var { name: format!("return0.{f}"), move_type: t.into(), rep, kind: Kind::Return };
                let returns = vec![
                    (ret("owner", "address", Rep::Str), Value::Address(v.owner.into())),
                    (ret("balance", "u64", Rep::Int), Value::Int(0)),
                    (ret("cap", "u64", Rep::Int), Value::Int(cap as i128)),
                ];
                w.record_return("toy_vault::vault", "new", &pre, &pre, &returns).unwrap();
                vaults.push(v);
            }
            n if !vaults.is_empty() => {
                let i = rng.below(vaults.len() as u64) as usize;
                let v = &mut vaults[i];
                // Amounts lean small but sometimes overshoot, so both success and abort paths show up.
                let amount = if rng.below(4) == 0 { rng.below(20_000) } else { rng.below(500) };
                let amount_var = param("amount", "u64", Rep::Int);
                if n % 2 == 0 {
                    let mut pre = vec![(amount_var.clone(), Value::Int(amount as i128))];
                    pre.extend(state(v));
                    if amount <= v.cap - v.balance {
                        v.balance += amount;
                        let mut post = vec![(amount_var, Value::Int(amount as i128))];
                        post.extend(state(v));
                        w.record_return("toy_vault::vault", "deposit", &pre, &post, &[]).unwrap();
                    } else {
                        w.record_abort("toy_vault::vault", "deposit", &pre, Some(1)).unwrap();
                    }
                } else {
                    let sender = OWNERS[rng.below(3) as usize];
                    let sender_var = param("sender", "address", Rep::Str);
                    let mut pre = vec![(amount_var.clone(), Value::Int(amount as i128)), (sender_var.clone(), Value::Address(sender.into()))];
                    pre.extend(state(v));
                    if sender != v.owner {
                        w.record_abort("toy_vault::vault", "withdraw", &pre, Some(2)).unwrap();
                    } else if amount > v.balance {
                        w.record_abort("toy_vault::vault", "withdraw", &pre, Some(3)).unwrap();
                    } else {
                        v.balance -= amount;
                        let mut post = vec![(amount_var, Value::Int(amount as i128)), (sender_var, Value::Address(sender.into()))];
                        post.extend(state(v));
                        let ret = Var { name: "return0".into(), move_type: "u64".into(), rep: Rep::Int, kind: Kind::Return };
                        w.record_return("toy_vault::vault", "withdraw", &pre, &post, &[(ret, Value::Int(amount as i128))]).unwrap();
                    }
                }
            }
            _ => {}
        }
    }
    print!("{}", w.finish());
}
