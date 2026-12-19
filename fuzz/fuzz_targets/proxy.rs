//! Reads arbitrary bytes as each message a client of the proxy for host software sends: a SOCKS5
//! greeting, a username and password, and a request, and the head of an HTTP `CONNECT` request.
//! A message read from the bytes is read again from its own bytes alone, and from none of fewer.

#![no_main]

use std::fmt::Debug;

use edge::fuzz::{Read, connect, credentials, greeting, request};
use libfuzzer_sys::fuzz_target;

/// Reads `bytes` with `parse`, and a message it reads again from the bytes it took, and from
/// those bytes less the last.
fn check<T: PartialEq + Debug>(parse: fn(&[u8]) -> Read<T>, bytes: &[u8]) {
    let Ok(Some((message, used))) = parse(bytes) else {
        return;
    };
    assert!(
        (1..=bytes.len()).contains(&used),
        "a message takes some of the bytes"
    );
    assert_eq!(
        parse(&bytes[..used]),
        Ok(Some((message, used))),
        "a message is read from its own bytes"
    );
    assert_eq!(
        parse(&bytes[..used - 1]),
        Ok(None),
        "a message is not read from fewer bytes"
    );
}

fuzz_target!(|bytes: &[u8]| {
    check(greeting, bytes);
    check(credentials, bytes);
    check(request, bytes);
    check(connect, bytes);
});
