//! A darwin host given a credential: a credential is minted for a NixOS host alone.
fn credential(
    declaration: &lock::Declaration,
    root: &identity::Seed<identity::Root>,
    laptop: &lock::darwin::Host,
) -> lock::Result<identity::Credential> {
    declaration.credential(root, laptop)
}

fn main() {}
