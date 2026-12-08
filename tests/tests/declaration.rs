//! The declaration: one of a higher serial, published on the log, replaces a component whose
//! statement changed and stops one it drops; each kernel publishes its status, which goes stale
//! for a host partitioned from the log.

use std::collections::BTreeMap;
use std::time::Duration;

use echo::{Echo, Setting};
use kernel::test::Locket;
use locket::declaration::{Setting as Value, Signed};
use locket::kernel::{State, Status};
use locket::native::Client as _;
use locket::{Client as _, Error, Event as _, Interface, Package as _};
use tests::{applied, client, locket, retried, start, state, until, wasm};

/// The setting `greeter` answers.
const GREETING: &str = "greeting";

/// Returns the setting of `value` named [`GREETING`].
fn greeting(value: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([(GREETING.to_owned(), Value::Value(value.to_owned()))])
}

#[tokio::test(start_paused = true)]
async fn a_higher_serial_replaces_a_changed_component_and_stops_a_dropped_one() {
    let imports = [
        (Echo::NAME, Interface::Client),
        (Signed::TOPIC, Interface::Producer),
    ];
    let builder = locket(21, &["one", "two"])
        .component("greeter", wasm("echo"), &["two"])
        .edit("greeter", |greeter| greeter.settings = greeting("hello"))
        .component("spare", wasm("echo"), &["two"]);
    let locket = start(client(builder, "deploy", &["one"], &imports)).await;
    let deploy = &locket.host("one").native("deploy");
    let ask =
        move |component: &'static str| deploy.send_to(component, None, Setting(GREETING.into()));
    assert_eq!(ask("greeter").await, Ok(Some("hello".into())));
    assert_eq!(ask("spare").await, Ok(None));

    let mut next = locket.declaration().clone();
    next.serial = 2;
    next.components.remove("spare");
    let greeter = next
        .components
        .get_mut("greeter")
        .expect("`greeter` is declared");
    greeter.settings = greeting("goodbye");
    deploy
        .publish(&locket.sign(&next))
        .await
        .expect("the declaration is published");
    applied(&locket, &["one", "two"], 2).await;

    let two = locket.host("two");
    let replaced = retried("`greeter`'s setting", move || {
        deploy.send(Setting(GREETING.into()))
    })
    .await;
    assert_eq!(replaced, Some("goodbye".into()));
    assert_eq!(state(two, "greeter"), Some(State::Running));
    assert_eq!(state(two, "spare"), None);
    let stopped = ask("spare").await;
    assert!(matches!(stopped, Err(Error::Reject(_))), "{stopped:?}");
}

/// Returns the newest status of each host on `locket:status`, read by `watcher` on `one`.
async fn statuses(locket: &Locket) -> BTreeMap<String, (u64, Status)> {
    let watcher = locket.host("one").native("watcher");
    let records = watcher
        .list::<Status>(None, 16)
        .await
        .expect("the statuses read");
    let status = |record: locket::Record<Status>| Some((record.key, (record.time, record.value?)));
    records.into_iter().filter_map(status).collect()
}

#[tokio::test(start_paused = true)]
async fn each_host_publishes_its_status_and_a_partitioned_hosts_goes_stale() {
    let hosts = ["one", "two", "three"];
    let builder = locket(22, &hosts).component("echo", wasm("echo"), &["three"]);
    let locket = start(client(
        builder,
        "watcher",
        &["one"],
        &[(Status::TOPIC, Interface::Reader)],
    ))
    .await;

    let locket = &locket;
    let published = until(
        "each host's status, running all it is declared",
        move || async move {
            let published = statuses(locket).await;
            let current = |host: &str| {
                published.get(host).is_some_and(|(_, status)| {
                    let running = status
                        .components
                        .values()
                        .all(|state| *state == State::Running);
                    status.serial == Some(1) && running
                })
            };
            hosts.iter().all(|host| current(host)).then_some(published)
        },
    )
    .await;
    for host in hosts {
        let (_, status) = &published[host];
        assert_eq!(status.host, host);
        assert_eq!(status.serial, Some(1));
        assert_eq!(status.components, locket.host(host).status().components);
    }
    assert_eq!(
        published["three"].1.components.get("echo"),
        Some(&State::Running)
    );

    let (one, three) = (locket.host("one").id(), locket.host("three").id());
    locket.network().partition(one, three);
    let partitioned = statuses(locket).await;
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    let later = statuses(locket).await;
    for host in ["one", "two"] {
        assert!(
            later[host].0 > partitioned[host].0,
            "`{host}`'s status is not published again"
        );
    }
    assert_eq!(
        later["three"].0, partitioned["three"].0,
        "a partitioned host's status is published"
    );
}
