//! Decodes arbitrary bytes as each value a kernel decodes first from another kernel's message: a
//! request, an answer, and the heads of an HTTP request and response. The bytes either are
//! refused or decode, and a value decodes from its encoding as itself.

#![no_main]

use std::fmt::Debug;

use libfuzzer_sys::fuzz_target;
use schema::wire::{Answer, HttpRequestHead, HttpResponseHead, Request};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Decodes `bytes` as a `T`, and a value decoded again from its encoding.
fn check<T: Serialize + DeserializeOwned + PartialEq + Debug>(bytes: &[u8]) {
    if let Ok(value) = schema::decode::<T>(bytes) {
        assert_eq!(
            schema::decode::<T>(&schema::encode(&value)).ok(),
            Some(value),
            "a value decodes from its encoding as itself"
        );
    }
}

fuzz_target!(|bytes: &[u8]| {
    check::<Request>(bytes);
    check::<Answer>(bytes);
    check::<HttpRequestHead>(bytes);
    check::<HttpResponseHead>(bytes);
});
