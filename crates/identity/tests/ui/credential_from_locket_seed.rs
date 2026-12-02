//! A credential minted without the root seed: from the locket seed.
use identity::{Credential, Names, Root, Seed};

fn main() {
    let locket = Seed::<Root>::generate().child(&"dev".parse().unwrap());
    let names = Names {
        locket: "dev".parse().unwrap(),
        host: "dev-3".parse().unwrap(),
    };
    let _ = Credential::new(&locket, names, None);
}
