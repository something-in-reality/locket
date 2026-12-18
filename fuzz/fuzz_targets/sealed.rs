//! Decodes arbitrary bytes as sealed bytes: the bytes either are refused or are the sealed
//! bytes' one encoding.

#![no_main]

use identity::{Format as _, Sealed};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    if let Ok(sealed) = Sealed::decode(bytes) {
        assert_eq!(
            sealed.encode(),
            bytes,
            "sealed bytes decode only from their encoding"
        );
    }
});
