//! The table of principal and action: each row of `Admission`'s table, asked of an operator, a
//! host, a store host, a builder, a unit with a grant, a unit without one, and a stranger; and the
//! topologies `Topology::new` refuses: each topic with one writer, and each relation held.

use std::collections::BTreeMap;

use control::admission::{self, Admission};
use control::{Declaration, Error, Grant, Prefix, Roles, Topology, Unit};
use identity::{EndpointId, Format as _, Host, Locket, Name, Root, Seed};
use log::{Authorizer as _, Topic};
use net::{Admit as _, Alpn};
use tokio::sync::watch;

/// An action of the table, asked of an admission for a principal.
type Action = dyn Fn(&Admission, &EndpointId) -> bool;

/// The principals, in the order of each row's answers.
const PRINCIPALS: [&str; 7] = [
    "operator",
    "host",
    "store",
    "builder",
    "unit",
    "idle unit",
    "stranger",
];

/// The ALPN the granted unit serves.
const HTTP: Alpn = Alpn::from_static("locket/http/1");

/// The ALPN of SSH, which a host serves to operators and hosts alone.
const SSH: Alpn = Alpn::from_static("locket/ssh/1");

/// The protocols a host's endpoint serves to units.
const OPEN: [Alpn; 3] = [log::ALPN, blob::ALPN, blob::TAG];

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn topic(text: &str) -> Topic {
    text.parse().expect("a topic")
}

/// A locket of `server`, the log's store host, which runs the unit `builder`, and a host, `dev`,
/// which runs `runner`, granted `runner` to append and `feed` to read and serving [`HTTP`], and
/// `idle`, granted nothing; with an admitted operator.
struct Fixture {
    admission: Admission,
    principals: [EndpointId; 7],
    runner: Unit,
}

impl Fixture {
    fn new() -> Fixture {
        let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
        let host = |text: &str| locket.child(&name(text));
        let (server, dev) = (host("server"), host("dev"));
        let unit = |on: &Seed<Host>, text: &str, grant| Unit {
            host: on.id(),
            name: name(text),
            id: on.unit(&name(text)).id(),
            grant,
        };
        let runner = unit(
            &dev,
            "runner",
            Grant {
                append: vec![Prefix::from_static("runner")],
                read: vec![Prefix::from_static("feed")],
                serves: vec![HTTP],
            },
        );
        let idle = unit(&dev, "idle", Grant::default());
        let builder = unit(&server, Unit::BUILDER, Grant::default());
        let roles = Roles::new(vec![name("server")]).expect("the roles");
        let hosts = BTreeMap::from([(name("server"), server.id()), (name("dev"), dev.id())]);
        let units = vec![runner.clone(), idle.clone(), builder.clone()];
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
                endpoint(builder.id),
                endpoint(runner.id),
                endpoint(idle.id),
                stranger,
            ],
            runner,
        }
    }

    /// Returns whether each principal, in [`PRINCIPALS`]' order, is admitted to `action`.
    fn row(&self, action: impl Fn(&Admission, &EndpointId) -> bool) -> [bool; 7] {
        self.principals
            .map(|principal| action(&self.admission, &principal))
    }
}

// Every row of the admission table, by principal: connecting; reaching each protocol of a host's
// endpoint; appending to each core topic by its rule; appending to and tagging under a granted
// prefix, and outside it, and tagging under a core topic by its rule; reading any topic, the
// core's, `declaration`, a granted one and another; fetching a blob; and connecting to a unit on
// an ALPN its grant serves and on another.
#[test]
fn each_principal_is_admitted_to_its_rows_alone() {
    let locket = Fixture::new();
    let runner = locket.runner.id;
    let (yes, no) = (true, false);
    let rows: Vec<(&str, [bool; 7], Box<Action>)> = vec![
        (
            "connect",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.connects(p)),
        ),
        (
            "reach the handshake",
            [yes, yes, yes, yes, yes, yes, yes],
            Box::new(|a, p| a.reaches(p, &admission::ALPN, &OPEN)),
        ),
        (
            "reach the log",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.reaches(p, &log::ALPN, &OPEN)),
        ),
        (
            "reach blobs",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.reaches(p, &blob::ALPN, &OPEN)),
        ),
        (
            "reach tags",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.reaches(p, &blob::TAG, &OPEN)),
        ),
        (
            "reach ssh",
            [yes, yes, yes, no, no, no, no],
            Box::new(|a, p| a.reaches(p, &SSH, &OPEN)),
        ),
        (
            "reach the journal",
            [yes, yes, yes, no, no, no, no],
            Box::new(|a, p| a.reaches(p, &Alpn::from_static("locket/journal/1"), &OPEN)),
        ),
        (
            "append declaration",
            [yes, no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("declaration"))),
        ),
        (
            "append job",
            [yes, no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("job"))),
        ),
        (
            "append run",
            [no, no, no, yes, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("run"))),
        ),
        (
            "append status",
            [no, yes, yes, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("status"))),
        ),
        (
            "append progress",
            [no, yes, yes, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("progress"))),
        ),
        (
            "append diagnostic",
            [no, yes, yes, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("diagnostic"))),
        ),
        (
            "append granted",
            [no, no, no, no, yes, no, no],
            Box::new(|a, p| a.appends(p, &topic("runner/site/notes"))),
        ),
        (
            "append read grant",
            [no, no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("feed/items"))),
        ),
        (
            "append other",
            [no, no, no, no, no, no, no],
            Box::new(|a, p| a.appends(p, &topic("runners"))),
        ),
        (
            "tag granted",
            [no, no, no, no, yes, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("runner/site"))),
        ),
        (
            "tag other",
            [no, no, no, no, no, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("feed"))),
        ),
        (
            "tag declaration",
            [yes, no, no, no, no, no, no],
            Box::new(|a, p| a.tags(p, &control::CLOSURES)),
        ),
        (
            "tag run",
            [no, no, no, yes, no, no, no],
            Box::new(|a, p| a.tags(p, &control::RUNS)),
        ),
        (
            "tag under run",
            [no, no, no, no, no, no, no],
            Box::new(|a, p| a.tags(p, &Prefix::from_static("run/logs"))),
        ),
        (
            "read declaration",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.reads(p, &topic("declaration"))),
        ),
        (
            "read status",
            [yes, yes, yes, no, no, no, no],
            Box::new(|a, p| a.reads(p, &topic("status"))),
        ),
        (
            "read job",
            [yes, yes, yes, yes, no, no, no],
            Box::new(|a, p| a.reads(p, &topic("job"))),
        ),
        (
            "read granted",
            [yes, no, no, no, yes, no, no],
            Box::new(|a, p| a.reads(p, &topic("runner/site/notes"))),
        ),
        (
            "read read grant",
            [yes, no, no, no, yes, no, no],
            Box::new(|a, p| a.reads(p, &topic("feed/items"))),
        ),
        (
            "read other",
            [yes, no, no, no, no, no, no],
            Box::new(|a, p| a.reads(p, &topic("mail/inbox"))),
        ),
        (
            "fetch",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(|a, p| a.fetches(p)),
        ),
        (
            "serve served",
            [yes, yes, yes, yes, yes, yes, no],
            Box::new(move |a, p| a.serves(runner, p, &HTTP)),
        ),
        (
            "serve other",
            [no, no, no, no, no, no, no],
            Box::new(move |a, p| a.serves(runner, p, &SSH)),
        ),
    ];
    for (action, expected, admitted) in rows {
        let found = locket.row(admitted);
        let named = |row: [bool; 7]| {
            let admitted = PRINCIPALS.iter().zip(row).filter(|(_, admitted)| *admitted);
            admitted
                .map(|(principal, _)| *principal)
                .collect::<Vec<_>>()
        };
        assert_eq!(named(found), named(expected), "{action}");
    }
}

// A store host follows the log, and no other principal does. A host's endpoint admits as the
// admission it watches has each principal reach each protocol.
#[test]
fn followers_and_endpoints_admit_by_the_table() {
    let locket = Fixture::new();
    let follows = locket.row(Admission::follows);
    assert_eq!(follows, [false, false, true, false, false, false, false]);
    let (_admission, admitted) = watch::channel(locket.admission.clone());
    let host = admission::host(admitted, OPEN);
    for alpn in [admission::ALPN, log::ALPN, blob::TAG, SSH] {
        let admits = locket.row(|_, p| host.admits(p, &alpn));
        assert_eq!(
            admits,
            locket.row(|a, p| a.reaches(p, &alpn, &OPEN)),
            "{alpn}"
        );
    }
}

// A `Declaration` names its first store host to lead the log; a record of another topic, and
// bytes that are no `Declaration`, name none.
#[test]
fn a_declaration_names_its_first_store_host_to_lead_the_log() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let (server, dev): (Seed<Host>, Seed<Host>) =
        (locket.child(&name("server")), locket.child(&name("dev")));
    let roles = Roles::new(vec![name("dev"), name("server")]).expect("the roles");
    let hosts = BTreeMap::from([(name("server"), server.id()), (name("dev"), dev.id())]);
    let topology = Topology::new(hosts, roles, Vec::new()).expect("a topology");
    let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
    let admission = Admission::new(locket.id());
    let bytes = declaration.encode();
    let named = admission.leader(&topic("declaration"), &bytes);
    assert_eq!(named, Some(EndpointId::from(dev.id())));
    assert_eq!(admission.leader(&topic("status"), &bytes), None);
    assert_eq!(admission.leader(&topic("declaration"), b"none"), None);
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

// A topic has one writer: two units granted one prefix, a prefix within another unit's, a core
// topic granted for appending, and the unit `builder` granted any append are refused, naming the
// units and prefixes; a prefix beside another's, and a read grant of anything, are not.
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
        let roles = Roles::new(vec![name("dev")]).expect("the roles");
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
            "prefix `status` of unit `a` overlaps a core topic",
        ),
        (
            vec![unit("a", &["run/logs"], &[])],
            "prefix `run/logs` of unit `a` overlaps a core topic",
        ),
        (
            vec![unit(Unit::BUILDER, &["builds"], &[])],
            "unit `builder` of host `{dev}` granted append to `builds`",
        ),
    ] {
        let refusal = refusal.replace("{dev}", &dev.id().to_string());
        let refusal = refusal.as_str();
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

// A topology's relations hold: a store host outside the hosts, a unit of a host outside them, two
// units of one name on a host or of one id, and a `store` that is empty or names a host twice are
// refused, naming what breaks.
#[test]
fn a_topology_of_broken_relations_is_refused() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let (dev, ghost) = (locket.child(&name("dev")), locket.child(&name("ghost")));
    let unit = |host: &Seed<Host>, text: &str, seed: &str| Unit {
        host: host.id(),
        name: name(text),
        id: host.unit(&name(seed)).id(),
        grant: Grant::default(),
    };
    let hosts = BTreeMap::from([(name("dev"), dev.id())]);
    let roles = |store: &[&str]| Roles::new(store.iter().map(|host| name(host)).collect());
    let dev_store = || roles(&["dev"]).expect("the roles");

    let refused = Topology::new(hosts.clone(), roles(&["ghost"]).expect("the roles"), vec![]);
    let refused = refused.expect_err("an unknown store host");
    assert!(
        matches!(&refused, Error::Host { found } if found.as_str() == "ghost"),
        "{refused}"
    );
    assert_eq!(refused.to_string(), "unknown host `ghost` in `store`");

    let units = vec![unit(&ghost, "runner", "runner")];
    let refused = Topology::new(hosts.clone(), dev_store(), units).expect_err("an unknown host");
    assert!(
        matches!(&refused, Error::UnitHost { unit, found } if unit.as_str() == "runner" && *found == ghost.id()),
        "{refused}"
    );
    assert_eq!(
        refused.to_string(),
        format!("unit `runner` of unknown host `{}`", ghost.id())
    );

    for units in [
        vec![unit(&dev, "runner", "a"), unit(&dev, "runner", "b")],
        vec![unit(&dev, "runner", "a"), unit(&dev, "other", "a")],
    ] {
        let refused = Topology::new(hosts.clone(), dev_store(), units).expect_err("a unit twice");
        assert!(matches!(&refused, Error::UnitTwice { .. }), "{refused}");
    }
    let refused = Topology::new(
        hosts.clone(),
        dev_store(),
        vec![unit(&dev, "runner", "a"), unit(&dev, "runner", "b")],
    );
    assert_eq!(
        refused.expect_err("a unit twice").to_string(),
        "duplicate unit `runner`"
    );

    let refused = roles(&[]).expect_err("no store host");
    assert!(matches!(refused, Error::NoStore), "{refused}");
    assert_eq!(refused.to_string(), "missing host in `store`");
    let refused = roles(&["dev", "a", "dev"]).expect_err("a store host twice");
    assert!(
        matches!(&refused, Error::Twice { found } if found.as_str() == "dev"),
        "{refused}"
    );
    let decoded = toml::from_str::<Roles>("store = []").expect_err("no store host");
    assert!(
        decoded.to_string().contains("missing host in `store`"),
        "{decoded}"
    );
}

// The store hosts keep their order, the first holding the log, whether built or decoded.
#[test]
fn store_hosts_put_the_log_first() {
    let roles = Roles::new(vec![name("c"), name("b"), name("a")]).expect("the roles");
    assert_eq!(roles.log().as_str(), "c");
    let store: Vec<_> = roles.store().iter().map(Name::as_str).collect();
    assert_eq!(store, ["c", "b", "a"]);
    let decoded: Roles = toml::from_str("store = [\"l\", \"a\"]").expect("the roles");
    assert_eq!(decoded.log().as_str(), "l");
    let store: Vec<_> = decoded.store().iter().map(Name::as_str).collect();
    assert_eq!(store, ["l", "a"]);
}
