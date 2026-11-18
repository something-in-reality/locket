//! A host's rekeyed secret opened with a seed other than the host's: a root seed.
fn open(secret: &protocol::process::RekeyedSecret, root: &identity::Seed<identity::Root>) {
    let _ = secret.open(root);
}

fn main() {}
