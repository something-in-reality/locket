//! Known answers, computed with Python's `blake3`, `cryptography` and `mnemonic`. A change of one
//! makes a new host of each host, or a stored file, a backup or a person's words unreadable.

use std::assert_matches;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zeroize::Zeroizing;

use crate::{Component, Credential, Error, Host, Id, Locket, Name, Names, Root, Seed};

const LOCKET: Name = Name::from_static("home");
const HOST: Name = Name::from_static("server");

/// The bytes 0 to 31.
fn root() -> Seed<Root> {
    let bytes = std::array::from_fn(|at| u8::try_from(at).expect("at most 31"));
    Seed::new(Zeroizing::new(bytes))
}

fn host() -> Seed<Host> {
    root().child(&LOCKET).child(&HOST)
}

fn component(name: &'static str) -> Seed<Component> {
    host().component(&Name::from_static(name))
}

#[test]
fn each_level_has_its_id() {
    let ids = [
        root().child(&LOCKET).id().to_string(),
        host().id().to_string(),
        component("runner").id().to_string(),
    ];
    let known = [
        "a33ceb4a8b6661f792dd3cd0c207e9b3dcf32a53426b043b7dfff37c5e3a32b9",
        "63f69c3c1b369c1ce170120581afb57b17c6a9f897174591464c04e20d379881",
        "959a8a3483ae269b6bf0b711d47f76b32ad4bfe02ec3c8fae2b33533e5176e23",
    ];
    assert_eq!(ids, known);
}

#[test]
fn a_seed_has_its_age_identity() {
    let known = [
        "AGE-SECRET-KEY-PQ-1A0GNLEVXRCQF593JSWRPZ38UJQL2J0MV8NAHG9U0GTPA275MD3QSJGHUV2",
        "AGE-SECRET-KEY-PQ-1DKKQCNEZNM8X4Q3VYZKSQVFN568RY2SPG3FWCJJUAQ044GC7EE3S8HD2TZ",
    ];
    let locket = root().child(&LOCKET);
    assert_eq!([&*locket.age_identity(), &*host().age_identity()], known);
}

#[test]
fn each_kind_of_secret_is_derived_as_ever() {
    let proxy = component("proxy");
    let secrets = [
        hex::encode(proxy.p256_key().to_bytes()),
        hex::encode(proxy.named_p256_key("example.org").to_bytes()),
        hex::encode(*proxy.named_ed25519_key("builds")),
        (*host().password("rustic-password")).clone(),
    ];
    let known = [
        "3e4b0451ed46bd6e283546f7e5a2f797595994173b0ef22ad912c1d690edcf31",
        "532ca2fa4528c07871fa5e5a86f24037876aec5b007562d6f550978610265887",
        "43729c31261218902a42534f755e6ce3c5cac840efe02d0673607ed32990c9ea",
        "6ed364f7807f2111582c70962162d3e5c42fae04ba8f40d52d53f2c425d84075",
    ];
    assert_eq!(secrets, known);
}

#[test]
fn the_words_are_bip_39s() {
    let words = "abandon amount liar amount expire adjust cage candy arch gather drum bullet absurd \
                 math era live bid rhythm alien crouch range attend journey unaware";
    assert_eq!(*root().words(), words);
    assert_eq!(
        Seed::<Root>::from_words(words)
            .expect("the words")
            .as_bytes(),
        root().as_bytes()
    );
    let swapped = words.replace("abandon amount", "amount abandon");
    for refused in [
        swapped.as_str(),
        "abandon amount",
        &words.replace("liar", "locket"),
    ] {
        assert_matches!(Seed::<Root>::from_words(refused), Err(Error::Mnemonic(_)));
    }
}

#[test]
fn a_hosts_credential_is_written_as_ever() {
    let names = Names {
        locket: LOCKET,
        host: HOST,
    };
    let relay = "https://relay.example.org".parse().expect("a relay's URL");
    let head = "0004486f737416858828e69e426c92445a6d89831099569286cc7500a0a03a9eff9450d1f51c\
                04686f6d6506736572766572\
                a33ceb4a8b6661f792dd3cd0c207e9b3dcf32a53426b043b7dfff37c5e3a32b9";
    let relayed = "011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f";
    for (relay, tail) in [(Some(relay), relayed), (None, "00")] {
        let credential = Credential::new(&root(), names.clone(), relay);
        let bytes = credential.to_bytes();
        assert_eq!(hex::encode(&*bytes), format!("{head}{tail}"));
        let read = Credential::<Host>::try_from(bytes.as_slice()).expect("a credential");
        assert_eq!(read.seed().id(), host().id());
        assert_eq!(
            (read.names(), read.relay()),
            (credential.names(), credential.relay())
        );
        let read = Credential::<Component>::try_from(bytes.as_slice());
        assert_matches!(read, Err(Error::Level { .. }));
    }
}

#[test]
fn an_id_is_written_in_z_base_32() {
    let id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let id: Id<Locket> = id.parse().expect("RFC 8032's first public key");
    let known = "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy";
    assert_eq!(id.to_z32(), known);
    assert_eq!(Id::from_z32(known).expect("an id"), id);
}

/// The key of RFC 7515, appendix A.3, and its thumbprint by RFC 7638.
#[test]
fn a_public_key_has_its_thumbprint() {
    let scalar = URL_SAFE_NO_PAD.decode("jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI");
    let key = p256::ecdsa::SigningKey::from_slice(&scalar.expect("base64url")).expect("a key");
    let thumbprint = r#""kid":"oKIywvGUpTVTyxMQ3bwIIeQUudfr_CkLMjCE19ECD-U""#;
    assert!(crate::jwk(&key).contains(thumbprint));
}
