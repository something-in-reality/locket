//! Decodes arbitrary bytes as each value a member of the database reads from another member or
//! from its store. The bytes either are refused or decode, and the encoding of a value decoded
//! decodes as a value of the same encoding.

#![no_main]

use database::fuzz;
use libfuzzer_sys::fuzz_target;

/// The decoders, each of which returns the encoding of the value it decodes.
const DECODERS: [fn(&[u8]) -> Option<Vec<u8>>; 14] = [
    fuzz::forwarded_append,
    fuzz::forwarded_subscribe,
    fuzz::forwarded_read,
    fuzz::follow,
    fuzz::delivery,
    fuzz::appending,
    fuzz::stored,
    fuzz::position,
    fuzz::format,
    fuzz::logged,
    fuzz::newest,
    fuzz::reference,
    fuzz::body,
    fuzz::released,
];

fuzz_target!(|bytes: &[u8]| {
    for decode in DECODERS {
        if let Some(encoding) = decode(bytes) {
            assert_eq!(
                decode(&encoding).as_ref(),
                Some(&encoding),
                "a value decodes from its encoding to the same encoding"
            );
        }
    }
});
