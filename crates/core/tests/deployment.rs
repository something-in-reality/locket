//! What a host accepts and what a signature covers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use locket_core::{
    Accepted, Deployment, Digest, Event, HostName, Json, Key, LocketKey, Member, Members, Prefix,
    Rejected, RootKey, SecretKey, Signed, Timestamp, accept,
};
use proptest::prelude::*;
use proptest::sample::{Index, select};

/// The hosts of the test, of which each deployment has some as members.
const HOSTS: [&str; 3] = ["laptop", "server", "workstation"];

struct Keys {
    locket: SecretKey,
    hosts: BTreeMap<&'static str, (SecretKey, Member)>,
}

static KEYS: LazyLock<Keys> = LazyLock::new(|| {
    let words = "abandon ".repeat(23) + "art";
    let root: RootKey = words.parse().expect("24 words");
    let locket: LocketKey = root.locket(&"home".parse().expect("a name"));
    let host = |name: &'static str| {
        let key = locket.host(&name.parse().expect("a name"));
        let member = Member {
            endpoint_id: key.secret_key().public(),
            recipient: key.identity().to_public(),
            deploy: false,
        };
        (name, (key.secret_key(), member))
    };
    Keys {
        locket: locket.secret_key(),
        hosts: HOSTS.map(host).into(),
    }
});

/// The locket's key, or that of a host.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Signer {
    Locket,
    Host(&'static str),
}

impl Signer {
    fn key(self) -> &'static SecretKey {
        match self {
            Signer::Locket => &KEYS.locket,
            Signer::Host(name) => &KEYS.hosts[name].0,
        }
    }
}

fn signer() -> impl Strategy<Value = Signer> {
    prop_oneof![
        2 => Just(Signer::Locket),
        3 => select(&HOSTS[..]).prop_map(Signer::Host),
    ]
}

/// A deployment that a host receives.
#[derive(Debug, Clone)]
struct Received {
    version: u64,
    signer: Signer,
    members_version: u64,
    members_signer: Signer,
    /// The members, and whether each one's `deploy` is true.
    members: BTreeMap<&'static str, bool>,
}

fn received() -> impl Strategy<Value = Received> {
    let members = proptest::collection::btree_map(select(&HOSTS[..]), any::<bool>(), 0..=3);
    let members_signer = prop_oneof![9 => Just(Signer::Locket), 1 => signer()];
    (0..12_u64, signer(), 0..5_u64, members_signer, members).prop_map(
        |(version, signer, members_version, members_signer, members)| Received {
            version,
            signer,
            members_version,
            members_signer,
            members,
        },
    )
}

impl Received {
    fn event(&self) -> Signed<Event> {
        let member = |(name, deploy): (&&str, &bool)| {
            let member = KEYS.hosts[name].1.clone();
            let deploy = *deploy;
            (host_name(name), Member { deploy, ..member })
        };
        let members = Members {
            version: self.members_version,
            hosts: self.members.iter().map(member).collect(),
        };
        let deployment = Deployment {
            members: Signed::sign(&members, self.members_signer.key()).expect("members encode"),
            log: host_name("server"),
            builder: host_name("workstation"),
            systems: BTreeMap::new(),
            deletions: BTreeSet::new(),
        };
        let event = Event {
            key: Key::Deployment,
            version: self.version,
            value: Some(serde_json::to_value(&deployment).expect("a deployment encodes")),
            blob: Some(Digest::of(b"configuration")),
            time: Timestamp::UNIX_EPOCH,
        };
        Signed::sign(&event, self.signer.key()).expect("an event encodes")
    }

    /// Returns whether the rules allow the deployment after `newest`.
    fn is_allowed(&self, newest: Option<&Accepted>) -> bool {
        let authorized = match self.signer {
            Signer::Locket => true,
            Signer::Host(name) => self.members.get(name) == Some(&true),
        };
        authorized
            && self.members_signer == Signer::Locket
            && newest.is_none_or(|newest| {
                self.version > newest.version && self.members_version >= newest.members.version
            })
    }
}

fn host_name(name: &str) -> HostName {
    name.parse().expect("a name")
}

fn receive(event: Signed<Event>, newest: Option<&Accepted>) -> Result<Accepted, Rejected> {
    accept(event, &KEYS.locket.public(), newest)
}

fn event() -> impl Strategy<Value = Event> {
    let key = select(vec!["deployment", "host/server/system", "notes/note/1"]);
    let value = select(vec![
        "null",
        "{\"b\": 1, \"a\":[1e2]}",
        "\"\\u0000 text\"",
        "12",
    ]);
    let value = proptest::option::of(value.prop_map(|json| json.parse::<Json>().expect("JSON")));
    let blob = proptest::option::of(any::<[u8; 8]>().prop_map(|contents| Digest::of(&contents)));
    let time = (0..4_000_000_000_i64)
        .prop_map(|second| Timestamp::from_second(second).expect("a time before 2100"));
    (key, any::<u64>(), value, blob, time).prop_map(|(key, version, value, blob, time)| Event {
        key: key.parse().expect("a key"),
        version,
        value,
        blob,
        time,
    })
}

proptest! {
    //@ reference: deployment.authorized
    //@ reference: deployment.monotonic
    #[test]
    fn a_host_accepts_authorized_deployments_in_increasing_order(
        sequence in proptest::collection::vec(received(), 1..16),
    ) {
        let mut newest: Option<Accepted> = None;
        for received in sequence {
            let allowed = received.is_allowed(newest.as_ref());
            let accepted = receive(received.event(), newest.as_ref());
            prop_assert_eq!(accepted.is_ok(), allowed, "{:?}", accepted);
            if let Ok(accepted) = accepted {
                if let Some(newest) = &newest {
                    prop_assert!(accepted.version > newest.version);
                    prop_assert!(accepted.members.version >= newest.members.version);
                }
                newest = Some(accepted);
            }
        }
    }

    //@ reference: deployment.authorized
    #[test]
    fn a_host_rejects_a_deployment_with_a_changed_bit(at in any::<Index>(), bit in 0..8_u8) {
        let received = Received {
            version: 1,
            signer: Signer::Host("laptop"),
            members_version: 1,
            members_signer: Signer::Locket,
            members: BTreeMap::from([("laptop", true)]),
        };
        let mut bytes = postcard::to_stdvec(&received.event()).unwrap();
        let at = at.index(bytes.len());
        bytes[at] ^= 1 << bit;
        if let Ok(changed) = postcard::from_bytes(&bytes) {
            prop_assert!(receive(changed, None).is_err());
        }
    }

    #[test]
    fn a_signed_event_is_read_as_it_was_written(event in event()) {
        let key = &KEYS.locket;
        let signed = Signed::sign(&event, key).unwrap();
        let verified = signed.verify().unwrap();
        prop_assert_eq!((verified.signer, verified.value), (key.public(), event));

        let json = serde_json::to_string(&signed).unwrap();
        prop_assert_eq!(&serde_json::from_str::<Signed<Event>>(&json).unwrap(), &signed);
        let postcard = postcard::to_stdvec(&signed).unwrap();
        prop_assert_eq!(&postcard::from_bytes::<Signed<Event>>(&postcard).unwrap(), &signed);
    }
}

//@ reference: deployment.stable
#[test]
fn the_layout_of_a_signed_event_is_fixed() {
    let event = Event {
        key: "host/server/system".parse().unwrap(),
        version: 3,
        value: Some("{\"confirmed\":true}".parse().unwrap()),
        blob: Some(Digest::of(b"")),
        time: Timestamp::UNIX_EPOCH,
    };
    let key = &KEYS.locket;
    let json = "{\"key\":\"host/server/system\",\"version\":3,\"value\":{\"confirmed\":true},\
                \"blob\":\"af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262\",\
                \"time\":\"1970-01-01T00:00:00Z\"}";
    let signature = key.sign(format!("locket 2026-12-26 event{json}").as_bytes());
    let length = [0xab, 0x01];
    assert_eq!(json.len(), 0x2b + (1 << 7));
    let public = key.public();
    let layout = [
        &length,
        json.as_bytes(),
        public.as_bytes(),
        &signature.to_bytes(),
    ];
    let signed = Signed::sign(&event, key).unwrap();
    assert_eq!(postcard::to_stdvec(&signed).unwrap(), layout.concat());
}

//@ reference: deployment.stable
#[test]
fn the_layout_of_a_deployment_is_fixed() {
    let members = Members {
        version: 1,
        hosts: BTreeMap::new(),
    };
    let deployment = Deployment {
        members: Signed::sign(&members, &KEYS.locket).unwrap(),
        log: host_name("server"),
        builder: host_name("workstation"),
        systems: [(
            host_name("server"),
            "/nix/store/00000000000000000000000000000000-nixos"
                .parse()
                .unwrap(),
        )]
        .into(),
        deletions: [("example.org".to_owned().into(), "17".to_owned().into())].into(),
    };
    let signed = serde_json::to_string(&deployment.members).unwrap();
    let encoded = postcard::to_stdvec(&deployment.members).unwrap();
    assert!(encoded.starts_with(b"\x18{\"version\":1,\"hosts\":{}}"));
    assert!(signed.starts_with("{\"bytes\":\"eyJ2ZXJzaW9uIjoxLCJob3N0cyI6e319\",\"signer\":\""));
    assert_eq!(
        serde_json::to_string(&deployment).unwrap(),
        format!(
            "{{\"members\":{signed},\"log\":\"server\",\"builder\":\"workstation\",\
             \"systems\":{{\"server\":\"/nix/store/00000000000000000000000000000000-nixos\"}},\
             \"deletions\":[[\"example.org\",\"17\"]]}}"
        )
    );
    let member = Member {
        deploy: true,
        ..KEYS.hosts["server"].1.clone()
    };
    assert_eq!(
        serde_json::to_string(&member).unwrap(),
        format!(
            "{{\"endpoint_id\":\"{}\",\"recipient\":\"{}\",\"deploy\":true}}",
            member.endpoint_id, member.recipient
        )
    );
}

//@ reference: log.signed
#[test]
fn an_event_of_a_host_requires_its_own_signature() {
    let received = Received {
        version: 1,
        signer: Signer::Locket,
        members_version: 1,
        members_signer: Signer::Locket,
        members: BTreeMap::from([("laptop", true), ("server", false)]),
    };
    let accepted = receive(received.event(), None).unwrap();
    let signers = [
        Signer::Locket,
        Signer::Host("laptop"),
        Signer::Host("server"),
        Signer::Host("workstation"),
    ];
    for (key, allowed) in [
        ("deployment", [true, true, false, false]),
        ("host/server/system", [false, false, true, false]),
        ("notes/note/1", [true, true, true, false]),
    ] {
        let key = key.parse().unwrap();
        let authorizes = |signer: Signer| accepted.authorizes(&signer.key().public(), &key);
        assert_eq!(signers.map(authorizes), allowed, "{key}");
    }
}

#[test]
fn a_key_has_one_of_three_forms() {
    let longest = format!("notes/{}", "a".repeat(506));
    for key in ["deployment", "host/server/system", "notes/note/1", &longest] {
        assert_eq!(key.parse::<Key>().unwrap().to_string(), key);
    }
    let long = format!("{longest}a");
    for text in [
        "",
        "notes",
        "/note",
        "Notes/1",
        "host/server",
        "host/-/a",
        &long,
    ] {
        assert!(text.parse::<Key>().is_err(), "{text}");
    }
}

#[test]
fn a_prefix_without_a_slash_is_one_key() {
    let requested = |prefix: &str| {
        let prefix: Prefix = prefix.parse().unwrap();
        let keys = [
            "deployment",
            "deployments/1",
            "notes/note/1",
            "notes/note/10",
        ];
        keys.map(|key| prefix.contains(&key.parse().unwrap()))
    };
    assert_eq!(requested(""), [true, true, true, true]);
    assert_eq!(requested("deployment"), [true, false, false, false]);
    assert_eq!(requested("notes/"), [false, false, true, true]);
    assert_eq!(requested("notes/note/1"), [false, false, true, false]);
    assert!("deploy".parse::<Prefix>().is_err());
}
