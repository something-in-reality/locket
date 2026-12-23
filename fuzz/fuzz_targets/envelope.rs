//! Decodes arbitrary bytes as the declarations a kernel stores and hands on, and opens each under
//! the locket's key. Then opens the bytes as the body of an envelope the locket
//! signed, which reaches the declaration's decoder. The bytes either are refused or decode, a
//! body the locket signed opens as the declaration it decodes as, and a value decodes from its
//! encoding as itself.

#![no_main]

use std::sync::LazyLock;

use identity::{Id, Locket, Name, Root, Seed};
use libfuzzer_sys::fuzz_target;
use schema::database::Hash;
use schema::declaration::{Declaration, Signed};

/// The locket's seed: the child `test` of the root seed whose bytes are all 7.
static LOCKET: LazyLock<Seed<Locket>> = LazyLock::new(|| {
    let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("64 hex characters are a seed");
    root.child(&Name::from_static("test"))
});

/// The locket's id, under which a kernel opens a declaration.
static ID: LazyLock<Id<Locket>> = LazyLock::new(|| LOCKET.id());

/// Opens `signed` and returns its declaration.
fn open(signed: &Signed) -> Option<Declaration> {
    let declaration = signed.open(&ID, None).ok()?;
    assert_eq!(
        schema::decode::<Declaration>(&schema::encode(&declaration))
            .ok()
            .as_ref(),
        Some(&declaration),
        "a declaration decodes from its encoding as itself"
    );
    Some(declaration)
}

fuzz_target!(|bytes: &[u8]| {
    if let Ok(stored) = schema::decode::<Vec<Signed>>(bytes) {
        assert_eq!(
            schema::decode::<Vec<Signed>>(&schema::encode(&stored))
                .ok()
                .as_ref(),
            Some(&stored),
            "the stored declarations decode from their encoding as themselves"
        );
        for signed in &stored {
            open(signed);
        }
    }
    if let Ok(declaration) = schema::decode::<Declaration>(bytes) {
        let Signed { envelope, .. } = Signed::draft(&declaration, None, 0);
        let mut signed = Signed {
            envelope,
            body: bytes.to_vec(),
        };
        signed.envelope.digest = Hash::of(bytes).0.to_vec();
        signed.envelope = signed.envelope.sign(None, &LOCKET);
        assert_eq!(
            open(&signed),
            Some(declaration),
            "a body the locket signed opens as the declaration it decodes as"
        );
    }
});
