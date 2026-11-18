//! A credential minted without the root seed: from the cluster seed.
use identity::{Credential, Names, Root, Seed};

fn main() {
    let cluster = Seed::<Root>::generate().child(&"dev".parse().unwrap());
    let log = cluster.child(&"dev-1".parse().unwrap()).id();
    let names = Names {
        cluster: "dev".parse().unwrap(),
        host: "dev-3".parse().unwrap(),
    };
    let _ = Credential::new(&cluster, names, log, None);
}
