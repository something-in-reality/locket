use std::assert_matches;

use identity::Root;
use proptest::collection::{btree_set, vec};
use proptest::prelude::*;
use proptest::sample::Index;

use super::*;

/// The hosts of the locket.
const HOSTS: [&str; 3] = ["cloud", "laptop", "vm"];

/// The seed of the bytes 0 to 31, as in the known answers of `identity`.
fn locket() -> Seed<Locket> {
    let bytes: [u8; 32] = std::array::from_fn(|at| u8::try_from(at).expect("at most 31"));
    let root = Seed::<Root>::from_hex(&hex::encode(bytes)).expect("a seed");
    root.child(&Name::from_static("home"))
}

fn host(name: &'static str) -> (Name, Seed<Host>) {
    let name = Name::from_static(name);
    let seed = locket().child(&name);
    (name, seed)
}

fn recipients() -> Recipients {
    let hosts = HOSTS.map(host).into_iter();
    Recipients {
        locket: recipient(&locket()),
        hosts: hosts.map(|(name, seed)| (name, recipient(&seed))).collect(),
    }
}

fn paths<const N: usize>(texts: [&str; N]) -> BTreeSet<Path> {
    let paths = texts.map(|text| text.parse().expect("a path"));
    paths.into_iter().collect()
}

/// A host or a component of one, of few enough that two are often the same.
fn path() -> impl Strategy<Value = Path> {
    let component = prop_oneof![Just(None), Just(Some("nixos")), Just(Some("proxy"))];
    (prop::sample::select(&HOSTS[..]), component).prop_map(|(host, component)| Path {
        host: Name::from_static(host),
        component: component.map(Name::from_static),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_value_opens_for_its_readers_and_the_lockets_key_alone(
        value in vec(any::<u8>(), 0..256),
        readers in btree_set(path(), 0..5),
        caller in path(),
    ) {
        let sealed = recipients().seal(&value, &readers).expect("each host has a recipient");
        let sealed = Sealed::try_from(sealed.as_bytes().to_vec()).expect("an age file");
        prop_assert_eq!(sealed.readers(), &readers);
        prop_assert_eq!(&*sealed.open(&locket()).expect("it opens"), &value);

        let opened = sealed.open_for(&locket().child(&caller.host), &caller);
        if readers.iter().any(|reader| caller.contains(reader)) {
            prop_assert_eq!(&*opened.expect("it opens"), &value);
        } else {
            prop_assert!(matches!(opened, Err(Error::Unread(of)) if of == caller));
        }
        for (name, seed) in HOSTS.map(host) {
            let reads = readers.iter().any(|reader| reader.host == name);
            prop_assert_eq!(sealed.decrypt(&seed).is_ok(), reads);
        }
    }

    #[test]
    fn a_changed_file_does_not_open(at in any::<Index>(), bit in 0..8_u8) {
        let sealed = recipients().seal(b"hunter2", &paths(["vm/nixos"])).expect("sealed");
        let mut bytes = sealed.as_bytes().to_vec();
        let at = at.index(bytes.len());
        bytes[at] ^= 1 << bit;
        let opened = Sealed::try_from(bytes).and_then(|sealed| sealed.open(&locket()));
        prop_assert!(opened.is_err());
    }
}

#[test]
fn a_reader_cannot_be_renamed() {
    let sealed = recipients()
        .seal(b"hunter2", &paths(["vm/nixos"]))
        .expect("sealed");
    let mut bytes = sealed.as_bytes().to_vec();
    let at = bytes
        .windows(8)
        .position(|it| it == b"vm/nixos")
        .expect("the reader");
    bytes[at..at + 8].copy_from_slice(b"vm/proxy");
    let renamed = Sealed::try_from(bytes).expect("an age file");
    assert_eq!(renamed.readers(), &paths(["vm/proxy"]));
    let (name, seed) = host("vm");
    let opened = renamed.open_for(&seed, &name.into());
    assert_matches!(opened, Err(Error::Unopened(age::DecryptError::InvalidMac)));
}

/// A file of the first version of this crate, which age 1.3.2 in Go opens too.
#[test]
fn a_file_opens_as_ever() {
    let sealed = Sealed::try_from(include_bytes!("known.age").to_vec()).expect("an age file");
    assert_eq!(sealed.readers(), &paths(["vm/nixos"]));
    let (name, seed) = host("vm");
    let opened = sealed.open_for(&seed, &name.into()).expect("it opens");
    assert_eq!(&*opened, b"hunter2");
}

#[test]
fn what_cannot_be_sealed_or_read_is_refused() {
    let unknown = recipients().seal(b"hunter2", &paths(["elsewhere"]));
    assert_matches!(unknown, Err(Error::Unknown(name)) if name == "elsewhere");
    assert_matches!(
        Sealed::try_from(b"hunter2".to_vec()),
        Err(Error::Invalid(_))
    );
}
