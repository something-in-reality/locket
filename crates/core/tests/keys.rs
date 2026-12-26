//! Known answers for the keys, computed with Python's `blake3`, `cryptography` and `mnemonic`.

use age::secrecy::ExposeSecret as _;
use locket_core::{HostKey, RootKey};

/// The mnemonic of the bytes 0 to 31.
const WORDS: &str = "abandon amount liar amount expire adjust cage candy arch gather drum bullet \
                     absurd math era live bid rhythm alien crouch range attend journey unaware";

//@ reference: key.derived
#[test]
fn keys_are_derived_from_the_root_key_and_the_names() {
    let root: RootKey = WORDS.parse().unwrap();
    assert_eq!(*root.words(), WORDS);

    let locket = root.locket(&"home".parse().unwrap());
    let host = locket.host(&"server".parse().unwrap());
    let public = [locket.secret_key(), host.secret_key()].map(|key| key.public().to_string());
    assert_eq!(
        public,
        [
            "a33ceb4a8b6661f792dd3cd0c207e9b3dcf32a53426b043b7dfff37c5e3a32b9",
            "63f69c3c1b369c1ce170120581afb57b17c6a9f897174591464c04e20d379881",
        ]
    );
    assert_eq!(
        host.identity().to_string().expose_secret(),
        "AGE-SECRET-KEY-PQ-1DKKQCNEZNM8X4Q3VYZKSQVFN568RY2SPG3FWCJJUAQ044GC7EE3S8HD2TZ"
    );
    let read: HostKey = host.to_hex().parse().unwrap();
    assert_eq!(read.secret_key().public(), host.secret_key().public());
}

#[test]
fn a_mistyped_mnemonic_is_refused() {
    let swapped = WORDS.replace("abandon amount", "amount abandon");
    let twelve = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
                  abandon about";
    for words in [&swapped, &WORDS.replace("liar", "locket"), twelve] {
        assert!(words.parse::<RootKey>().is_err(), "{words}");
    }
}
