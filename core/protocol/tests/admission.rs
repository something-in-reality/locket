//! The table of principal and action: each row of `Admission`'s table, asked of an operator, a
//! host, a builder, a unit with a grant, a unit without one, and a stranger; and the topologies
//! `Topology::new` refuses so that each topic has one writer.

use std::collections::BTreeMap;

use identity::{EndpointId, Host, Locket, Name, Root, Seed};
use log::{Follower, Topic};
use net::{Admit as _, Alpn};
use protocol::admission::{self, Admission};
use protocol::{Declaration, Error, Grant, Prefix, Roles, Topology, Unit};

/// An action of the table, asked of an admission for a principal.
type Action = dyn Fn(&Admission, &EndpointId) -> bool;

/// The principals, in the order of each row's answers.
const PRINCIPALS: [&str; 6] = [
    "operator",
    "host",
    "builder",
    "unit",
    "idle unit",
    "stranger",
];

/// The ALPN the granted unit serves.
const HTTP: Alpn = Alpn::from_static("locket/http/1");

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn topic(text: &str) -> Topic {
    text.parse().expect("a topic")
}

/// A locket of a builder, `server`, the log's host, and a host, `dev`, which runs `runner`,
/// granted `runner` to append and `feed` to read and serving [`HTTP`], and `idle`, granted
/// nothing; with an admitted operator.
struct Fixture {
    admission: Admission,
    principals: [EndpointId; 6],
    runner: Unit,
}

impl Fixture {
    fn new() -> Fixture {
        let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
        let host = |text: &str| locket.child(&name(text));
        let (server, dev) = (host("server"), host("dev"));
        let unit = |text: &str, grant| Unit {
            host: dev.id(),
            name: name(text),
            id: dev.unit(&name(text)).id(),
            grant,
        };
        let runner = unit(
            "runner",
            Grant {
                append: vec![Prefix::from_static("runner")],
                read: vec![Prefix::from_static("feed")],
                serves: vec![HTTP],
            },
        );
        let idle = unit("idle", Grant::default());
        let roles = Roles::new(vec![name("server")], vec![name("server")]).expect("the roles");
        let hosts = BTreeMap::from([(name("server"), server.id()), (name("dev"), dev.id())]);
        let units = vec![runner.clone(), idle.clone()];
        let topology = Topology::new(hosts, roles, units).expect("a topology");
        let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");

        let operator = identity::SecretKey::from_bytes(&[7; 32]).public();
        let stranger = identity::SecretKey::from_bytes(&[8; 32]).public();
        let mut admission = Admission::new(locket.id());
        admission.declare(&declaration);
        let signature = locket.sign(&operator);
        admission
            .insert_operator(operator, &signature)
            .expect("the locket's signature");
        let endpoint = |id: identity::Id<identity::Unit>| EndpointId::from(id);
        Fixture {
            admission,
            principals: [
                operator,
                EndpointId::from(dev.id()),
                EndpointId::from(server.id()),
                endpoint(runner.id),
                endpoint(idle.id),
                stranger,
            ],
            runner,
        }
    }

    /// Returns whether each principal, in [`PRINCIPALS`]' order, is admitted to `action`.
    fn row(&self, action: impl Fn(&Admission, &EndpointId) -> bool) -> [bool; 6] {
        self.principals
            .map(|principal| action(&self.admission, &principal))
    }
}

// Every row of the admission table, by principal: connecting; appending to each core topic by its
// rule; appending to and tagging under a granted prefix, and outside it; reading any topic, the
// core's, `declaration`, a granted one and another; fetching a blob; and connecting to a unit on
// an ALPN its grant serves and on another.
#[test]
fn each_principal_is_admitted_to_its_rows_alone() {
    let locket = Fixture::new();
    let runner = locket.runner.id;
    let (yes, no) = (true, false);
    let rows: Vec<(&str, [bool; 6], Box<Action>)> = vec![
        (
            "connect",
            [yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.connects(p)),
        ),
        (
            "append declaration",
            [yes, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("declaration"))),
        ),
        (
            "append job",
            [yes, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("job"))),
        ),
        (
            "append deploy",
            [no, no, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("deploy"))),
        ),
        (
            "append run",
            [no, no, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("run"))),
        ),
        (
            "append status",
            [no, yes, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("status"))),
        ),
        (
            "append progress",
            [no, yes, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("progress"))),
        ),
        (
            "append diagnostic",
            [no, yes, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("diagnostic"))),
        ),
        (
            "append granted",
            [no, no, no, yes, no, no],
            Box::new(|a, p| a.appends(p, &topic("runner/site/notes"))),
        ),
        (
            "append read grant",
            [no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("feed/items"))),
        ),
        (
            "append other",
            [no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("runners"))),
        ),
        (
            "tag granted",
            [no, no, no, yes, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("runner/site"))),
        ),
        (
            "tag other",
            [no, no, no, no, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("feed"))),
        ),
        (
            "tag core",
            [no, no, no, no, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("deploy"))),
        ),
        (
            "read declaration",
            [yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.reads(p, &topic("declaration"))),
        ),
        (
            "read status",
            [yes, yes, yes, no, no, no],
            Box::new(|a, p| a.reads(p, &topic("status"))),
        ),
        (
            "read granted",
            [yes, no, no, yes, no, no],
            Box::new(|a, p| a.reads(p, &topic("runner/site/notes"))),
        ),
        (
            "read read grant",
            [yes, no, no, yes, no, no],
            Box::new(|a, p| a.reads(p, &topic("feed/items"))),
        ),
        (
            "read other",
            [yes, no, no, no, no, no],
            Box::new(|a, p| a.reads(p, &topic("mail/inbox"))),
        ),
        (
            "fetch",
            [yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.fetches(p)),
        ),
        (
            "serve served",
            [yes, yes, yes, yes, yes, no],
            Box::new(move |a, p| a.serves(runner, p, &HTTP)),
        ),
        (
            "serve other",
            [no, no, no, no, no, no],
            Box::new(move |a, p| a.serves(runner, p, &Alpn::from_static("locket/ssh/1"))),
        ),
    ];
    for (action, expected, admitted) in rows {
        let found = locket.row(admitted);
        let named = |row: [bool; 6]| {
            let admitted = PRINCIPALS.iter().zip(row).filter(|(_, admitted)| *admitted);
            admitted
                .map(|(principal, _)| *principal)
                .collect::<Vec<_>>()
        };
        assert_eq!(named(found), named(expected), "{action}");
    }
}

// The log's host's successor is the log's host; another store host follows as a replica; no other
// principal follows. Each endpoint admits a principal on any protocol, and any peer to the
// handshake alone.
#[test]
fn followers_and_endpoints_admit_by_the_table() {
    let locket = Fixture::new();
    let follows = locket.row(|a, p| a.follows(p) == Some(Follower::Successor));
    assert_eq!(follows, [false, false, true, false, false, false]);
    let log = Alpn::from_static("locket/log/1");
    let admits = locket.row(|a, p| a.admits(p, &log));
    assert_eq!(admits, [true, true, true, true, true, false]);
    let handshake = locket.row(|a, p| a.admits(p, &admission::ALPN));
    assert_eq!(handshake, [true; 6]);
}

// An operator is admitted by the locket's signature over its endpoint id alone, and no longer once
// removed; before a declaration, operators alone are principals.
#[test]
fn an_operator_is_admitted_by_the_lockets_signature() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let other: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let operator = identity::SecretKey::from_bytes(&[7; 32]).public();
    let mut admission = Admission::new(locket.id());
    let forged = admission.insert_operator(operator, &other.sign(&operator));
    assert!(matches!(forged, Err(Error::Signature(_))), "{forged:?}");
    let host: Seed<Host> = locket.child(&name("server"));
    assert!(!admission.connects(&EndpointId::from(host.id())));
    admission
        .insert_operator(operator, &locket.sign(&operator))
        .expect("signed");
    assert!(admission.reads(&operator, &topic("status")));
    admission.remove_operator(&operator);
    assert!(!admission.connects(&operator));
}

// A topic has one writer: two units granted one prefix, a prefix within another unit's, and a core
// topic granted for appending are refused, naming the units and prefixes; a prefix beside
// another's, and a read grant of anything, are not.
#[test]
fn a_topic_has_one_writer() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let dev = locket.child(&name("dev"));
    let unit = |text: &str, append: &[&'static str], read: &[&'static str]| Unit {
        host: dev.id(),
        name: name(text),
        id: dev.unit(&name(text)).id(),
        grant: Grant {
            append: append
                .iter()
                .map(|prefix| Prefix::from_static(prefix))
                .collect(),
            read: read
                .iter()
                .map(|prefix| Prefix::from_static(prefix))
                .collect(),
            serves: Vec::new(),
        },
    };
    let topology = |units| {
        let roles = Roles::new(vec![name("dev")], Vec::new()).expect("the roles");
        Topology::new(BTreeMap::from([(name("dev"), dev.id())]), roles, units)
    };
    for (units, refusal) in [
        (
            vec![unit("a", &["site"], &[]), unit("b", &["site"], &[])],
            "prefix `site` of unit `a` overlaps prefix `site` of unit `b`",
        ),
        (
            vec![unit("a", &["site/pages"], &[]), unit("b", &["site"], &[])],
            "prefix `site/pages` of unit `a` overlaps prefix `site` of unit `b`",
        ),
        (
            vec![unit("a", &["status"], &[])],
            "prefix `status` of unit `a` holds a core topic",
        ),
    ] {
        let refused = topology(units).expect_err(refusal);
        assert_eq!(refused.to_string(), refusal);
    }
    let beside = vec![
        unit("a", &["site"], &["mail"]),
        unit("b", &["sites", "mail"], &["site"]),
    ];
    topology(beside).expect("prefixes beside each other");
    let read = vec![unit("a", &[], &["status"])];
    topology(read).expect("a read grant of a core topic");
}
