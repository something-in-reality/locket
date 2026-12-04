//! A system made from a store path no build produced: a system comes from its derivation, a
//! record or a link.
use nix::{Derivation, Output, StorePath, System};

fn main() {
    let path: StorePath = "/nix/store/00000000000000000000000000000000-anything"
        .parse()
        .expect("a store path");
    let from = System::from(path.clone());
    let output = <System as Output>::from_out_path(path.clone());
    let derivation = Derivation::<System>::new(path.clone(), path);
}
