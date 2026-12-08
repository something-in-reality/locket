//! Admission: a component is admitted exactly by its routes, and a kernel holds a declaration
//! exactly where the locket's key signed it with a higher serial. A kernel with no declaration
//! admits nothing but one.

use echo::{Echo, Said, Say};
use identity::{Credential, EndpointId, Names, SecretKey};
use kernel::test::{EPOCH, Locket, NAME, Paused};
use kernel::wire::Request;
use kernel::{Kernel, Wire as _};
use locket::declaration::{Declaration, Host, Platform, Signed};
use locket::kernel::Declare;
use locket::native::{self, Client as _};
use locket::{Client as _, Error, Event as _, Import, Interface, Package as _, decode, encode};
use tests::{applied, at, client, locket, start, wasm};

/// The seed of each locket here.
const SEED: u64 = 2;

/// Returns a started locket of `one`, which runs `caller`, a client of `acme:echo@1`, and
/// `stranger`, which imports nothing; and of `two`, which runs `echo`.
async fn echoed() -> Locket {
    let builder = locket(SEED, &["one", "two"]).component("echo", wasm("echo"), &["two"]);
    let builder = client(
        builder,
        "caller",
        &["one"],
        &[(Echo::NAME, Interface::Client)],
    );
    start(client(builder, "stranger", &["one"], &[])).await
}

/// Returns the wire request of `sender` to `echo` on `interface` of `acme:echo@1`.
fn say(sender: &str, interface: Interface) -> Request {
    Request {
        sender: sender.to_owned(),
        target: "echo".to_owned(),
        import: Import {
            package: Echo::NAME.to_owned(),
            interface,
        },
        bytes: encode(&Echo::from(Say("hi".into()))),
    }
}

/// Returns `declaration` with its serial `serial`.
fn with_serial(declaration: &Declaration, serial: u64) -> Declaration {
    Declaration {
        serial,
        ..declaration.clone()
    }
}

#[tokio::test(start_paused = true)]
async fn a_component_sends_only_on_the_imports_of_its_world() {
    let locket = echoed().await;
    let one = locket.host("one");
    let said = one.native("caller").send(Say("hi".into())).await;
    assert_eq!(
        said,
        Ok(Said {
            text: "hi".into(),
            principal: at("caller", "one")
        })
    );
    let refused = one.native("stranger").send(Say("hi".into())).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    let reader = one.native("caller").get::<Signed>(&()).await;
    assert!(matches!(reader, Err(Error::Reject(_))), "{reader:?}");
}

#[tokio::test(start_paused = true)]
async fn a_request_on_the_wire_is_admitted_exactly_where_the_declaration_routes_it() {
    let locket = echoed().await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let from = |id: EndpointId| locket.network().wire(id);

    let said = from(one).send(two, say("caller", Interface::Client)).await;
    let said = said.and_then(|bytes| decode::<Said>(&bytes));
    assert_eq!(
        said,
        Ok(Said {
            text: "hi".into(),
            principal: at("caller", "one")
        })
    );

    let unlisted: EndpointId = SecretKey::from_bytes(&[5; 32]).public();
    let refusals = [
        (
            "a component with no such import",
            from(one).send(two, say("stranger", Interface::Client)),
        ),
        (
            "a component the sending host does not run",
            from(two).send(two, say("caller", Interface::Client)),
        ),
        (
            "a component that does not import the package",
            from(two).send(two, say("echo", Interface::Client)),
        ),
        (
            "an import of another interface",
            from(one).send(two, say("caller", Interface::Reader)),
        ),
        (
            "a peer the declaration does not list",
            from(unlisted).send(two, say("caller", Interface::Client)),
        ),
    ];
    for (what, refused) in refusals {
        let refused = refused.await;
        assert!(
            matches!(refused, Err(Error::Reject(_))),
            "{what}: {refused:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_handed_declaration_is_applied_where_the_lockets_key_signed_it_with_a_higher_serial() {
    let locket = echoed().await;
    let other = Locket::builder().seed(SEED + 1).host("one").build().await;
    let (one, two) = (locket.host("one"), locket.host("two"));
    let kernel = &one.native(native::KERNEL);
    let hand = move |signed: Signed| {
        kernel.send_to::<Declare>(native::KERNEL, Some("two"), Declare(signed))
    };
    let first = locket.declaration().clone();

    let forged = other.sign(&with_serial(&first, 2));
    assert!(matches!(two.declare(forged.clone()), Err(Error::Reject(_))));
    let handed = hand(forged).await;
    assert!(
        matches!(handed, Err(Error::Reject(_))),
        "another key's: {handed:?}"
    );
    for serial in [0, 1] {
        let mut stale = with_serial(&first, serial);
        stale.components.remove("stranger");
        let handed = hand(locket.sign(&stale)).await;
        assert!(
            matches!(handed, Err(Error::Reject(_))),
            "serial {serial}: {handed:?}"
        );
    }
    assert_eq!(
        two.declaration().map(|declaration| declaration.serial),
        Some(1)
    );

    let next = with_serial(&first, 3);
    assert_eq!(hand(locket.sign(&next)).await, Ok(()));
    assert_eq!(two.declaration().as_deref(), Some(&next));
    assert_eq!(hand(locket.sign(&next)).await, Ok(()), "the one held");
    let mut other = next.clone();
    other.components.remove("stranger");
    let handed = hand(locket.sign(&other)).await;
    assert!(
        matches!(handed, Err(Error::Reject(_))),
        "another of the same serial: {handed:?}"
    );
    assert_eq!(two.declaration().as_deref(), Some(&next));
}

#[tokio::test(start_paused = true)]
async fn a_kernel_with_no_declaration_refuses_requests_and_applies_one_handed_to_it() {
    let locket = echoed().await;
    let four = start_host(&locket, "four").await;
    assert_eq!(four.declaration(), None);

    let one = locket.host("one").id();
    let refused = locket
        .network()
        .wire(one)
        .send(four.id(), say("caller", Interface::Client))
        .await;
    assert!(refused.is_err(), "{refused:?}");

    let mut next = with_serial(locket.declaration(), 2);
    let host = Host {
        id: *four.id().as_bytes(),
        platform: Platform::X86_64Linux,
        system: None,
        machine: None,
    };
    next.hosts.insert("four".into(), host);
    for name in [native::KERNEL, native::BLOB] {
        let component = next
            .components
            .get_mut(name)
            .expect("every host runs the kernel and `blob`");
        component.hosts.push("four".into());
    }
    locket.declare(&next);
    applied(&locket, &["one", "two"], 2).await;
    let kernel = locket.host("one").native(native::KERNEL);
    let handed = kernel
        .send_to::<Declare>(native::KERNEL, Some("four"), Declare(locket.sign(&next)))
        .await;
    assert_eq!(handed, Ok(()));
    assert_eq!(
        four.declaration().map(|declaration| declaration.serial),
        Some(2)
    );
}

#[tokio::test(start_paused = true)]
async fn a_kernel_applies_a_declaration_published_on_the_log() {
    let builder = client(
        locket(SEED, &["one", "two"]),
        "deploy",
        &["one"],
        &[(Signed::TOPIC, Interface::Producer)],
    );
    let locket = start(builder).await;
    let next = with_serial(locket.declaration(), 2);
    let deploy = locket.host("one").native("deploy");
    let published = deploy.publish(&locket.sign(&next)).await;
    assert!(published.is_ok(), "{published:?}");
    applied(&locket, &["one", "two"], 2).await;
    for host in ["one", "two"] {
        assert_eq!(locket.host(host).declaration().as_deref(), Some(&next));
    }
}

/// Starts the kernel of the host `name` of `locket`'s key, on its network, holding no
/// declaration.
async fn start_host(locket: &Locket, name: &str) -> Kernel {
    let names = Names {
        locket: NAME.parse().expect("the test locket's name is a name"),
        host: name.parse().expect("a host's name is a name"),
    };
    let credential = Credential::new(locket.root(), names, None);
    let wire = locket
        .network()
        .wire(EndpointId::from(credential.seed().id()));
    Kernel::host(credential, wire, locket.directories(name))
        .memory()
        .clock(Paused::new(EPOCH))
        .seed(SEED)
        .start()
        .await
        .unwrap_or_else(|error| panic!("`{name}` does not start: {error}"))
}
