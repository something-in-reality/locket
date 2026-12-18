//! Decodes arbitrary bytes as a host's credential: the bytes either are refused or are the
//! credential's one encoding.

#![no_main]

use identity::{Credential, Host};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    if let Ok(credential) = Credential::<Host>::try_from(bytes) {
        assert_eq!(
            credential.to_bytes().as_slice(),
            bytes,
            "a credential decodes only from its encoding"
        );
    }
});
