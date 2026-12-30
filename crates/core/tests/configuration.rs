//! The guarantees of a signed configuration.

use std::collections::{BTreeMap, BTreeSet};

use locket_core::{
    App, AppName, Archive, Author, Configuration, Declared, DecodeError, Digest, Encoded, Event,
    HostName, InvalidName, Record, Route, SecretKey, Signed, System, Target,
};
use serde::Deserialize;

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

// r[key.authority]
#[test]
fn a_valid_configuration_is_signed_and_newer() {
    let (locket, other) = (SecretKey::generate(), SecretKey::generate());
    let accepted = |signer: &SecretKey, number| {
        let configuration = configuration([1; 32].into(), [2; 32].into()).unwrap();
        let signed = Signed::new(&Configuration { number, ..configuration }, signer);
        let event = Event {
            key: Signed::<Configuration>::key(""),
            value: Some(Encoded::new(&signed)),
            position: 1.into(),
            time: "2026-12-26T00:00:00Z".parse().unwrap(),
            author: Author::Locket,
        };
        Configuration::accept(&event, &locket.public(), 3).map(|accepted| accepted.number)
    };
    assert_eq!([2, 3, 4].map(|number| accepted(&locket, number)), [None, None, Some(4)]);
    assert_eq!(accepted(&other, 4), None);
}

// r[declared.append]
#[test]
fn the_previous_release_reads_what_is_declared() {
    /// `Declared` in 0.7.
    #[derive(Debug, PartialEq, Deserialize)]
    struct Previous {
        apps: BTreeMap<AppName, App>,
        public: BTreeSet<HostName>,
        routes: BTreeMap<String, Route>,
    }

    let server: HostName = "server".parse().unwrap();
    let hosts = BTreeSet::from([server]);
    let name: AppName = "switch".parse().unwrap();
    let app = App { hosts: hosts.clone(), component: [2; 32].into(), arguments: BTreeMap::new() };
    let route = Route { hosts: hosts.clone(), target: Target::App(name.clone()) };
    let declared = Declared {
        apps: [(name, app)].into(),
        public: hosts.clone(),
        routes: [("example.org".to_owned(), route)].into(),
        mirrors: hosts,
    };

    let previous: Previous = Encoded::new(&declared).decode().unwrap();
    let Declared { apps, public, routes, .. } = declared;
    assert_eq!(previous, Previous { apps, public, routes });
}
