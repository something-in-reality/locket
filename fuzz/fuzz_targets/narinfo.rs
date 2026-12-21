//! Parses arbitrary text as a builder's description of its store objects: a narinfo, as its binary
//! cache serves one, and the registrations its store prints. The text either is refused or
//! parses, and each narinfo parsed parses from its display as itself.

#![no_main]

use libfuzzer_sys::fuzz_target;
use schema::nix::narinfo::NarInfo;

/// Asserts that `narinfo` parses from its display as itself.
fn check(narinfo: NarInfo) {
    assert_eq!(
        narinfo.to_string().parse::<NarInfo>().ok(),
        Some(narinfo),
        "a narinfo parses from its display as itself"
    );
}

fuzz_target!(|bytes: &[u8]| {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    if let Ok(narinfo) = text.parse::<NarInfo>() {
        check(narinfo);
    }
    for narinfo in schema::fuzz::registered(text).into_iter().flatten() {
        check(narinfo);
    }
});
