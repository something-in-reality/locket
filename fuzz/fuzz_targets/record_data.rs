//! Parses arbitrary text as the data of a record of each type, as the provider `cloudflare` reads
//! a declared record: the text either is refused or parses, and data that parses parses again
//! from its display as itself.

#![no_main]

use cloudflare::fuzz::RecordData;
use libfuzzer_sys::fuzz_target;
use schema::provider::dns::Kind;

fuzz_target!(|bytes: &[u8]| {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    for kind in Kind::ALL {
        if let Some(data) = RecordData::parse(kind, text) {
            assert_eq!(
                RecordData::parse(kind, &data.to_string()),
                Some(data),
                "record data parses from its display as itself"
            );
        }
    }
});
