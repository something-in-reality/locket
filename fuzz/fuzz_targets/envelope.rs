//! Decodes arbitrary bytes as the declarations a kernel stores, each an envelope and its body, and
//! opens each under the locket's key. Then opens the bytes as the body of an envelope the locket
//! signed, which reaches the declaration's decoder. The bytes either are refused or decode, a
//! body the locket signed opens as the declaration it decodes as, and a value decodes from its
//! encoding as itself.

#![no_main]

use std::collections::BTreeMap;
use std::sync::LazyLock;

use identity::{Id, Locket, Name, Root, Seed};
use libfuzzer_sys::fuzz_target;
use schema::declaration::{Declaration, Envelope, FORMAT};

/// The locket's seed: the child `test` of the root seed whose bytes are all 7.
static LOCKET: LazyLock<Seed<Locket>> = LazyLock::new(|| {
    let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("64 hex characters are a seed");
    root.child(&Name::from_static("test"))
});

/// The locket's id, under which a kernel opens a declaration.
static ID: LazyLock<Id<Locket>> = LazyLock::new(|| LOCKET.id());

/// Opens `envelope`'s declaration, whose body is `body`, and returns it.
fn open(envelope: &Envelope, body: &[u8]) -> Option<Declaration> {
    let declaration = envelope.open(body, &ID).ok()?;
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
    if let Ok(stored) = schema::decode::<Vec<(Envelope, Vec<u8>)>>(bytes) {
        assert_eq!(
            schema::decode::<Vec<(Envelope, Vec<u8>)>>(&schema::encode(&stored))
                .ok()
                .as_ref(),
            Some(&stored),
            "the stored declarations decode from their encoding as themselves"
        );
        for (envelope, body) in &stored {
            open(envelope, body);
        }
    }
    let decoded = schema::decode::<Declaration>(bytes).ok();
    let (serial, systems) = decoded
        .as_ref()
        .map_or((0, BTreeMap::new()), |declaration| {
            (declaration.serial, declaration.systems())
        });
    let envelope = Envelope::sign(serial, systems, FORMAT, bytes, &LOCKET);
    assert_eq!(
        open(&envelope, bytes),
        decoded,
        "a body the locket signed opens as the declaration it decodes as"
    );
});
