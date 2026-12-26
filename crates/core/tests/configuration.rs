//! The guarantees of a signed configuration.

use std::collections::{BTreeMap, BTreeSet};

use locket_core::{
    App, Archive, Configuration, Declared, DecodeError, Digest, Encoded, HostName, InvalidName,
    SecretKey, Signed, System,
};

fn configuration(archive: Digest, component: Digest) -> Result<Configuration, InvalidName> {
    let server: HostName = "server".parse()?;
    let app =
        App { hosts: BTreeSet::from([server.clone()]), component, arguments: BTreeMap::new() };
    let system = System {
        id: SecretKey::generate().public(),
        path: "/nix/store/system".into(),
        cached: Vec::new(),
        archives: vec![Archive { path: "/nix/store/system".into(), contents: archive }],
        secrets: BTreeMap::new(),
    };
    Ok(Configuration {
        number: 1,
        hosts: BTreeMap::from([(server, system)]),
        declared: Encoded::new(&Declared {
            apps: [("alerts".parse()?, app)].into(),
            ..Default::default()
        }),
        commit: "3f2a91c".into(),
    })
}

// r[key.authority]
#[test]
fn only_the_signer_is_accepted() {
    let locket = SecretKey::generate();
    let configuration = configuration([1; 32].into(), [2; 32].into()).unwrap();
    let signed: Signed<Configuration> =
        Encoded::new(&Signed::new(&configuration, &locket)).decode().unwrap();

    assert_eq!(signed.verify(&locket.public()), Ok(configuration));
    let other = SecretKey::generate().public();
    assert_eq!(signed.verify(&other), Err(DecodeError::Signature));
}

// r[log.blobs]
#[test]
fn every_digest_is_a_blob_of_the_event() {
    let (archive, component) = (Digest::from([1; 32]), Digest::from([2; 32]));
    let signed = Signed::new(&configuration(archive, component).unwrap(), &SecretKey::generate());

    assert_eq!(*Encoded::new(&signed).blobs(), BTreeSet::from([archive, component]));
}
