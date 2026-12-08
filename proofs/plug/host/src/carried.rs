//! [`carried`]: the types a built component carries, as a deploy tool reads them.
//!
//! `component!` writes a record of each type a component answers or handles to the custom
//! section [`locket::SECTION`], and a marked record of each it asks, publishes or reads to its
//! data, where the generic `ask`, `publish` and `get` keep it.

use locket::{MARK, MARKED_NAME, SECTION};
use wasmparser::{BinaryReaderError, Parser, Payload};

/// A type a component carries: how, the name of its component or topic, and its schema hash.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Carried {
    pub kind: u8,
    pub name: String,
    pub hash: [u8; 8],
}

impl Carried {
    /// Returns the record of a type carried as `kind`.
    pub fn new(kind: locket::Carried, name: &str, hash: [u8; 8]) -> Carried {
        Carried {
            kind: kind as u8,
            name: name.to_owned(),
            hash,
        }
    }
}

/// Returns each type the component `wasm` carries, in order, once each.
pub fn carried(wasm: &[u8]) -> Result<Vec<Carried>, BinaryReaderError> {
    let mut found = Vec::new();
    for payload in Parser::new(0).parse_all(wasm) {
        match payload? {
            Payload::CustomSection(section) if section.name() == SECTION => {
                let mut data = section.data();
                while let [kind, rest @ ..] = data {
                    let (hash, rest) = rest.split_at(8);
                    let (length, rest) = rest.split_first().expect("a record holds its name's length");
                    let (name, rest) = rest.split_at(usize::from(*length));
                    found.push(Carried {
                        kind: *kind,
                        name: String::from_utf8_lossy(name).into_owned(),
                        hash: hash.try_into().expect("eight bytes"),
                    });
                    data = rest;
                }
            }
            Payload::DataSection(section) => {
                for data in section {
                    let data = data?.data;
                    let mut at = 0;
                    while let Some(offset) = find(&data[at..], &MARK) {
                        let record = &data[at + offset + MARK.len()..];
                        let name = &record[9..9 + MARKED_NAME];
                        let end = name.iter().position(|&b| b == 0).unwrap_or(MARKED_NAME);
                        found.push(Carried {
                            kind: record[0],
                            name: String::from_utf8_lossy(&name[..end]).into_owned(),
                            hash: record[1..9].try_into().expect("eight bytes"),
                        });
                        at += offset + 1;
                    }
                }
            }
            _ => {}
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}
