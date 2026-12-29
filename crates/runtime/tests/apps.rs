//! The guarantees that an app has.

mod stand;

use std::{collections::BTreeMap, io, pin::pin, time::Duration};

use bytes::Bytes;
use futures::future::{join_all, pending, try_join_all};
use locket_core::{
    Answer, AppendError, Argument, Author, Batch, Blob, Call, Command, Connected, Digest, Event,
    Failed, FailedUnit, Input, Key, Log, Outcome, Output, Page, Position, Record, Request,
    Switched, contract,
};
use locket_runtime::{App, KEPT, Result, Runtime, World, begin, link};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, duplex},
    time::{Instant, sleep, timeout},
};

use stand::{
    Comment, Due, File, Job, Locket, Memory, Note, Order, Probe, Receipt, Sale, Script, Stock,
    Tally, Timer, account, app, component, host, key, repeat,
};

/// Returns the contents of a blob.
async fn contents(locket: &Locket, blob: Blob) -> Vec<u8> {
    let mut contents = Vec::new();
    let mut reader = pin!(locket.log.load(blob.digest, 0).await.expect("it is stored"));
    reader.read_to_end(&mut contents).await.expect("memory can be read");
    assert_eq!(contents.len() as u64, blob.size);
    contents
}

// r[deploy.linked]
#[test]
fn an_import_without_a_source_is_an_error() -> Result<()> {
    let world = |name: &str| World::of(component(name));
    let apps = BTreeMap::from([
        (app("alerts"), (world("alerts")?, BTreeMap::new())),
        (app("blog"), (world("comments")?, BTreeMap::new())),
        (app("clock"), (world("clock")?, BTreeMap::new())),
        (app("connections"), (world("connections")?, BTreeMap::new())),
        (
            app("probe"),
            (world("probe")?, BTreeMap::from([("to".into(), Argument::Setting(String::new()))])),
        ),
        (app("supply"), (world("supply")?, BTreeMap::new())),
    ]);
    let errors = link(&apps, &BTreeMap::new()).expect_err("the arguments are missing");
    let errors = errors.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            "app `alerts` needs the account `resend`: set `resend` to its origin, and add \
             `apps/alerts/resend.secret`",
            "app `alerts` needs the setting `to`: set `to` to a text",
            "app `blog` answers HTTP: set `address`",
            "app `probe` needs the account `service`: set `service` to its origin, and add \
             `apps/probe/service.secret`",
            "app `probe` has no parameter `to`",
            "app `probe` handles `task@1`, which nothing publishes",
            "app `supply` handles `sale@1`, which nothing publishes",
        ]
    );
    Ok(())
}

// r[event.shape]
#[test]
fn a_shape_is_published_once_and_never_changes() -> Result<()> {
    let address = BTreeMap::from([("address".into(), Argument::Setting("example.org".into()))]);
    let apps = BTreeMap::from([(app("comments"), (World::of(component("comments"))?, address))]);
    let mut published = link(&apps, &BTreeMap::new()).expect("every import has a source");
    assert_eq!(published.keys().collect::<Vec<_>>(), ["comment@1"]);
    assert_eq!(link(&apps, &published), Ok(BTreeMap::new()));

    published.insert("comment@1".into(), locket_runtime::Shape::core()["failed@1"].clone());
    let errors = link(&apps, &published).expect_err("the shape differs");
    assert_eq!(
        errors[0].to_string(),
        "app `comments` declares another shape of `comment@1` than the locket has"
    );
    Ok(())
}

// r[effect.retry] r[effect.credential]
#[tokio::test(start_paused = true)]
async fn a_request_is_repeated_until_it_is_answered() -> Result<()> {
    let locket = Locket::new();
    let arguments = [
        ("resend", account(&["server", "workstation"])),
        ("to", Argument::Setting("alice@example.org".into())),
    ];
    let alerts = locket.app("alerts", &["server", "workstation"], arguments).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("alerts"), alerts.clone())])).await;
    let service = Script::new(&[None, Some(503), Some(429), Some(422)]);
    let server = locket
        .runtime("server", service.clone())
        .load(app("alerts"), &alerts, &configuration)
        .await?;
    let workstation = locket.runtime("workstation", service.clone());
    let workstation = workstation.load(app("alerts"), &alerts, &configuration).await?;
    let test = async {
        locket.publish("server", Some(&Connected::Connected)).await;
        locket.publish("workstation", Some(&Connected::Connected)).await;
        let outcome = Outcome::CameBack("no network".into());
        locket.publish("workstation", Some(&Switched { number: 1, outcome })).await;
        // r[log.conflict]
        // A compaction while the request is sent is a conflict of the answer, and does not lose it.
        locket.wait::<Request>("alerts/resend/workstation").await;
        locket.publish("laptop", Some(&Connected::Connected)).await;
        locket.log.compact();
        locket.wait::<Answer>("alerts/resend/workstation").await
    };
    let answer = tokio::select! {
        answer = test => answer,
        () = server.run() => unreachable!(),
        () = workstation.run() => unreachable!(),
    };

    assert_eq!((answer.status, contents(&locket, answer.body).await), (422, b"done".to_vec()));
    assert_eq!(answer.headers, [("x-id".to_owned(), "7".to_owned())]);
    assert_eq!(locket.current::<Request>("alerts/resend/workstation").await, None);
    let sent = service.sent();
    let intervals = sent.windows(2).map(|it| (it[1].0 - it[0].0).as_secs());
    assert_eq!(intervals.collect::<Vec<_>>(), [1, 2, 4]);
    let key = &sent[0].1.headers()["idempotency-key"];
    assert!(sent.iter().all(|(_, request)| request.headers()["idempotency-key"] == key));
    let request = &sent[0].1;
    assert_eq!(request.uri(), "https://service.example/emails");
    assert_eq!(request.headers()["authorization"], "Bearer token");
    let body = String::from_utf8_lossy(request.body());
    assert!(body.contains("alice@example.org") && body.contains("no network"), "{body}");
    Ok(())
}

// r[effect.sender]
#[tokio::test(start_paused = true)]
async fn another_host_sends_a_request_whose_publisher_is_gone() -> Result<()> {
    let locket = Locket::new();
    let hosts = ["server", "workstation"];
    let probe = locket.app("probe", &hosts, [("service", account(&hosts))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let load = async |host, service| {
        locket.runtime(host, service).load(app("probe"), &probe, &configuration).await
    };
    let server = load("server", Script::new(&[None; 9])).await?;
    locket.publish("1", Some(&Probe::Send("/".into()))).await;
    tokio::select! {
        _ = locket.wait::<Request>("probe/service/1") => {}
        () = server.run() => unreachable!(),
    }
    let start = Instant::now();
    let workstation = load("workstation", Script::default()).await?;
    tokio::select! {
        _ = locket.wait::<Answer>("probe/service/1") => {}
        () = workstation.run() => unreachable!(),
    }
    assert_eq!(start.elapsed().as_secs(), 100);
    Ok(())
}

// r[effect.root]
#[tokio::test(start_paused = true)]
async fn a_command_runs_on_the_host_that_the_configuration_names() -> Result<()> {
    let locket = Locket::new();
    let machine = Argument::Root(host("workstation"));
    let operator = locket.app("operator", &["server"], [("machine", machine)]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("operator"), operator.clone())])).await;
    let (own, other) = (Script::default(), Script::default());
    let server = locket.runtime("server", other.clone());
    assert!(server.commands(app("operator"), operator.clone()).is_none());
    let server = server.load(app("operator"), &operator, &configuration).await?;
    let workstation = locket.runtime("workstation", own.clone());
    let commands = workstation.commands(app("operator"), operator).expect("it is permitted");

    // A host that does not run the app publishes a command.
    let forged = Command { program: "sh".into(), arguments: Vec::new(), input: Vec::new() };
    let mut batch = Batch::after(locket.log.events().last().expect("an event").position);
    batch.publish("operator/workstation/0", Some(&forged));
    let call = Call {
        app: app("operator"),
        configuration: configuration.position,
        input: Input::Event(configuration.position),
    };
    batch.call = Some(call);
    locket.log("laptop").append(batch).await.expect("the log accepts it");

    locket.publish("1", Some(&Order { item: "tea".into(), quantity: 1 })).await;
    tokio::select! {
        receipt = locket.wait::<Receipt>("operator/workstation/1") => assert_eq!(receipt.status, 3),
        () = server.run() => unreachable!(),
        () = commands => unreachable!(),
    }
    assert_eq!(locket.current::<Command>("operator/workstation/1").await, None);
    let command =
        Command { program: "pack".into(), arguments: vec!["tea".into()], input: b"paper".into() };
    assert_eq!(*own.commands.lock().expect("no panic"), [command]);
    assert!(other.commands.lock().expect("no panic").is_empty());
    Ok(())
}

// r[effect.size]
#[tokio::test(start_paused = true)]
async fn an_output_is_cut_and_the_body_of_an_answer_is_not() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let machine = Argument::Root(host("server"));
    let operator = locket.app("operator", &["server"], [("machine", machine)]).await;
    let apps = [(app("probe"), probe.clone()), (app("operator"), operator.clone())];
    let configuration = locket.deploy(&BTreeMap::from(apps)).await;
    let runtime = locket.runtime("server", Script::default());
    let commands = runtime.commands(app("operator"), operator.clone()).expect("it is permitted");
    let probe = runtime.load(app("probe"), &probe, &configuration).await?;
    let operator = runtime.load(app("operator"), &operator, &configuration).await?;
    locket.publish("1", Some(&Probe::Send("/long".into()))).await;
    locket.publish("1", Some(&Order { item: "long".into(), quantity: 1 })).await;
    let outcomes = async {
        let answer = locket.wait::<Answer>("probe/service/1").await;
        (answer, locket.wait::<Output>("operator/server/1").await)
    };
    let (answer, output) = tokio::select! {
        outcomes = outcomes => outcomes,
        () = probe.run() => unreachable!(),
        () = commands => unreachable!(),
        // It does not expect this output.
        ((), ()) = async { tokio::join!(operator.run(), pending::<()>()) } => unreachable!(),
    };
    assert_eq!((answer.body.size, output.stdout.len()), (3_000_000, KEPT));
    assert_eq!(contents(&locket, answer.body).await.len(), 3_000_000);
    assert_eq!(locket.current::<Request>("probe/service/1").await, None);
    assert_eq!(locket.current::<Command>("operator/server/1").await, None);
    Ok(())
}

// r[step.publisher]
#[test]
fn one_app_publishes_the_steps() {
    let world = World::of(component("locket_switch")).expect("a component");
    let link = |names: &[&str]| {
        let app = |name: &&str| (app(name), (world.clone(), BTreeMap::new()));
        let errors = link(&names.iter().map(app).collect(), &BTreeMap::new()).err();
        errors.iter().flatten().map(ToString::to_string).collect::<Vec<_>>()
    };
    assert_eq!(link(&["switch"]), [""; 0]);
    let expected = [
        "app `mine` publishes `step@1`, which app `switch` publishes",
        "app `mine` publishes `switched@1`, which app `switch` publishes",
        "app `switch` publishes `step@1`, which app `mine` publishes",
        "app `switch` publishes `switched@1`, which app `mine` publishes",
    ];
    assert_eq!(link(&["mine", "switch"]), expected);
}

// r[effect.credential]
#[tokio::test(start_paused = true)]
async fn a_request_has_the_origin_of_its_account() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let service = Script::default();
    let probe = locket
        .runtime("server", service.clone())
        .load(app("probe"), &probe, &configuration)
        .await?;
    locket.publish("server", Some(&Connected::Connected)).await;
    locket.publish("1", Some(&Probe::Send("//evil.example/a?b".into()))).await;
    locket.publish("2", Some(&Probe::Send("@evil.example".into()))).await;
    let failed = tokio::select! {
        failed = async {
            locket.wait::<Answer>("probe/service/1").await;
            locket.wait::<Failed>("probe/task@1").await
        } => failed,
        () = probe.run() => unreachable!(),
    };
    assert_eq!(
        failed.reason,
        "sending to @evil.example\nthe path `@evil.example` does not start with `/`"
    );
    let [(_, request)] = &service.sent()[..] else { panic!("one request is valid") };
    let printed = request.uri().to_string().parse::<http::Uri>().expect("a URL");
    assert_eq!(printed.host(), Some("service.example"));
    Ok(())
}

// r[app.consistent] r[log.durable]
#[tokio::test(start_paused = true)]
async fn web_requests_at_the_same_time_have_one_order() -> Result<()> {
    let locket = Locket::new();
    let address = Argument::Setting("example.org".into());
    let comments = locket.app("comments", &["server"], [("address", address)]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("comments"), comments.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let comments = runtime.load(app("comments"), &comments, &configuration).await?;
    let request = |method: &str, body: String| {
        let request = http::Request::builder().method(method).uri("https://example.org/hello");
        request.body(Bytes::from(body)).expect("a request")
    };
    let post =
        |n: i32| comments.respond(request("POST", format!(r#"{{"author":"a{n}","text":"t{n}"}}"#)));
    let responses = join_all((0..8).map(post)).await;
    assert!(responses.iter().all(|response| response.status() == 201), "{responses:?}");

    let page = comments.respond(request("GET", String::new())).await;
    let mut lines = std::str::from_utf8(page.body()).expect("text").lines().collect::<Vec<_>>();
    lines.sort_unstable();
    assert_eq!(lines, (0..8).map(|n| format!("a{n}: t{n}")).collect::<Vec<_>>());
    assert!(locket.current::<Comment>("hello/000007").await.is_some());
    assert_eq!(comments.respond(request("POST", "{".into())).await.status(), 400);
    // r[app.repeatable]: the requests are in the log, except for those that only read.
    assert_eq!(repeat(&locket.log).await?, 8);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_call_observes_the_time_of_its_event_and_its_own_events() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let app = locket
        .runtime("server", Script::default())
        .load(app("probe"), &probe, &configuration)
        .await?;
    let position = locket.publish("inputs", Some(&Probe::Inputs)).await;
    locket.publish("notes", Some(&Probe::Notes)).await;
    let (inputs, notes) = tokio::select! {
        notes = async { (locket.wait::<Note>("inputs").await, locket.wait::<Note>("notes").await) } => notes,
        () = app.run() => unreachable!(),
    };
    let events = locket.log.events();
    let event = events.iter().find(|event| event.position == position).expect("it is published");
    let time = event.time.as_millisecond().to_string();
    assert_eq!(inputs.text.split(' ').next(), Some(time.as_str()));
    assert_eq!(notes.text, "second; list/a");
    Ok(())
}

// r[app.failure]
#[tokio::test(start_paused = true)]
async fn an_app_stops_at_the_event_at_which_it_panics() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let apps = BTreeMap::from([(app("probe"), probe.clone())]);
    let configuration = locket.deploy(&apps).await;
    let runtime = locket.runtime("server", Script::default());
    let declared = probe;
    let probe = runtime.load(app("probe"), &declared, &configuration).await?;
    let position = locket.publish("1", Some(&Probe::Panic)).await;
    locket.publish("2", Some(&Probe::Inputs)).await;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe/task@1") => failed,
        () = probe.run() => unreachable!(),
    };
    assert!(failed.reason.contains("asked to"), "{}", failed.reason);
    let events = locket.log.events();
    let Author::App(call, _) = &events.last().expect("the failure").author else { panic!() };
    assert_eq!(call.input, Input::Event(position));
    assert_eq!(repeat(&locket.log).await?, 1);

    // The same configuration doesn't repeat the call. A later one does.
    let length = locket.log.events().len();
    tokio::select! {
        () = sleep(Duration::from_secs(60)) => {}
        () = probe.run() => unreachable!(),
    }
    assert_eq!(locket.log.events().len(), length);
    locket.publish::<Probe>("1", None).await;
    let configuration = locket.deploy(&apps).await;
    let probe = runtime.load(app("probe"), &declared, &configuration).await?;
    tokio::select! {
        () = sleep(Duration::from_secs(60)) => {}
        () = probe.run() => unreachable!(),
    }
    let again = locket.log.events();
    let failures = again.iter().filter(|event| event.key.type_name() == "failed@1");
    assert_eq!(
        failures.map(|event| event.value.is_some()).collect::<Vec<_>>(),
        [true, false, true]
    );
    Ok(())
}

#[tokio::test]
async fn the_log_of_the_tests_has_the_guarantees_of_a_log() {
    contract::test(async || Memory::new()).await;
}

/// Runs an app for a minute.
macro_rules! run {
    ($($app:expr);+) => {
        tokio::select! {
            () = sleep(Duration::from_secs(60)) => {}
            $(() = $app.run() => unreachable!(),)+
        }
    };
}

// r[app.position]
/// `supply` handles `sale`, and its next version, `buyer`, also `order`.
#[tokio::test(start_paused = true)]
async fn a_type_that_is_new_to_an_app_is_handled_from_its_configuration() -> Result<()> {
    let locket = Locket::new();
    let (old, new) =
        (locket.app("supply", &["a", "b"], []).await, locket.app("buyer", &["a", "b"], []).await);
    let first = locket.deploy(&BTreeMap::from([(app("supply"), old.clone())])).await;
    let old = locket.runtime("a", Script::default()).load(app("supply"), &old, &first).await?;
    let order = Order { item: "apple".into(), quantity: 1 };
    let sale = Sale { item: "apple".into(), quantity: 1 };
    run!(old);
    locket.publish("early", Some(&order)).await;

    let second = locket.deploy(&BTreeMap::from([(app("supply"), new.clone())])).await;
    let new = locket.runtime("b", Script::default()).load(app("supply"), &new, &second).await?;
    run!(old; new);
    assert_eq!(locket.current::<Tally>("apple").await, None, "the order is an earlier event");

    // The old version runs again, and handles nothing under the later configuration.
    locket.publish("late", Some(&order)).await;
    locket.publish("late", Some(&sale)).await;
    run!(old);
    assert_eq!(locket.current::<Stock>("apple").await, None);
    run!(new);
    assert_eq!(locket.current::<Tally>("apple").await, Some(Tally { orders: 1 }));
    assert_eq!(locket.current::<Stock>("apple").await, Some(Stock { quantity: 5 }));
    Ok(())
}

// r[app.failure]
/// The host has the name of the app, and a unit of it has failed.
#[tokio::test(start_paused = true)]
async fn the_next_version_is_not_stopped_by_a_failure_of_the_previous_one() -> Result<()> {
    let locket = Locket::new();
    let hosts = ["supply", "workstation"];
    let (old, new) =
        (locket.app("supply", &hosts, []).await, locket.app("buyer", &hosts, []).await);
    locket.publish("supply/mail.service", Some(&FailedUnit { reason: "broken".into() })).await;
    let first = locket.deploy(&BTreeMap::from([(app("supply"), old.clone())])).await;
    let old = locket.runtime("supply", Script::default()).load(app("supply"), &old, &first).await?;
    run!(old);
    locket.publish("1", Some(&Sale { item: "apple".into(), quantity: 3 })).await;
    run!(old);
    assert!(locket.current::<Failed>("supply/sale@1").await.is_some());

    let second = locket.deploy(&BTreeMap::from([(app("supply"), new.clone())])).await;
    let runtime = locket.runtime("workstation", Script::default());
    let new = runtime.load(app("supply"), &new, &second).await?;
    // The host of the old version has not read the configuration yet.
    let length = locket.log.events().len();
    run!(old);
    assert_eq!(locket.log.events().len(), length);

    run!(new);
    assert_eq!(locket.current::<Failed>("supply/sale@1").await, None);
    assert_eq!(locket.current::<Stock>("apple").await, Some(Stock { quantity: 5 }));
    assert!(locket.current::<FailedUnit>("supply/mail.service").await.is_some());
    Ok(())
}

// r[app.position]
/// Otherwise what the call publishes would remain after its app or its account is removed.
#[tokio::test]
async fn a_deployment_conflicts_with_a_call_that_it_has_not_observed() {
    let locket = Locket::new();
    let log = locket.log.of(Author::Locket);
    let deployment = async || {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        begin(&log, &mut batch, &BTreeMap::new(), &BTreeMap::new()).await;
        batch
    };
    let batch = deployment().await;
    let (method, path) = ("POST".to_owned(), "/".to_owned());
    let body = Blob { digest: log.store(&[][..]).await.expect("a blob"), size: 0 };
    let request = Request { method, path, headers: Vec::new(), body };
    locket.publish("probe/service/1", Some(&request)).await;
    assert!(matches!(log.append(batch).await, Err(AppendError::Conflict)));

    let batch = deployment().await;
    let failed = Failed { reason: "asked to".into() };
    locket.publish("probe/task@1", Some(&failed)).await;
    assert!(matches!(log.append(batch).await, Err(AppendError::Conflict)));
    log.append(deployment().await).await.expect("nothing has been published since");
    assert_eq!(locket.current::<Request>("probe/service/1").await, None);
}

// r[app.failure]
/// The other host publishes again and again that it can't load the apps.
#[tokio::test(start_paused = true)]
async fn a_host_that_can_not_load_an_app_does_not_affect_the_others() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["a", "b"], [("service", account(&["a", "b"]))]).await;
    let address = Argument::Setting("example.org".into());
    let counter = locket.app("counter", &["a", "b"], [("address", address)]).await;
    let apps = [(app("probe"), probe.clone()), (app("counter"), counter.clone())];
    let configuration = locket.deploy(&apps.into()).await;
    let runtime = locket.runtime("a", Script::default());
    let load = async || runtime.load(app("probe"), &probe, &configuration).await;
    let failure = Failed { reason: "the import is unknown".into() };
    let other = async {
        loop {
            for id in ["probe/b", "counter/b"] {
                locket.publish(id, Some(&failure)).await;
            }
            sleep(Duration::from_millis(1)).await;
        }
    };
    let calls = async {
        for number in 0..20 {
            locket.publish(&number.to_string(), Some(&Probe::Inputs)).await;
        }
        locket.publish("last", Some(&Probe::Panic)).await;
        for _ in 0..2 {
            let probe = load().await?;
            let _ = timeout(Duration::from_secs(1), probe.run()).await;
        }
        let counter = runtime.load(app("counter"), &counter, &configuration).await?;
        for _ in 0..2 {
            let request = http::Request::builder().uri("https://example.org/panic");
            let request = request.body(Bytes::new()).expect("a request");
            assert_eq!(counter.respond(request).await.status(), 500);
        }
        Ok::<_, locket_runtime::Error>(())
    };
    tokio::select! { result = calls => result?, () = other => unreachable!() }

    let events = locket.log.events();
    let is_call = |event: &&Event| matches!(event.author, Author::App(..));
    let keys = events.iter().filter(is_call).map(|event| event.key.to_string());
    let failures = keys.filter(|key| key.starts_with("failed@1/")).collect::<Vec<_>>();
    assert_eq!(failures, ["failed@1/probe/task@1", "failed@1/counter"]);
    assert_eq!(locket.log.conflicts(), 0, "a call is repeated");
    Ok(())
}

// r[effect.key]
/// The log is restored as it was before the first request.
#[tokio::test(start_paused = true)]
async fn requests_before_and_after_a_restore_have_different_keys() -> Result<()> {
    let locket = Locket::new();
    let declared = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), declared.clone())])).await;
    let older = Locket { log: locket.log.before(locket.log.events().len()) };
    let mut keys = Vec::new();
    for locket in [&locket, &older] {
        let service = Script::default();
        let runtime = locket.runtime("server", service.clone());
        let probe = runtime.load(app("probe"), &declared, &configuration).await?;
        locket.publish("1", Some(&Probe::Send("/".into()))).await;
        let _ = timeout(Duration::from_secs(1), probe.run()).await;
        let [(_, request)] = &service.sent()[..] else { panic!("there is one request") };
        keys.push(request.headers()["idempotency-key"].clone());
    }
    assert_ne!(keys[0], keys[1]);
    Ok(())
}

// r[app.failure]
#[tokio::test]
async fn a_call_has_a_limit_of_fuel() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &probe, &configuration).await?;
    locket.publish("1", Some(&Probe::Endless)).await;
    let mut turns = 0;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe/task@1") => failed,
        () = probe.run() => unreachable!(),
        () = async { loop { sleep(Duration::from_millis(1)).await; turns += 1; } } => unreachable!(),
    };
    assert!(failed.reason.contains("fuel"), "{}", failed.reason);
    assert!(turns > 100, "other tasks had {turns} turns");
    Ok(())
}

// r[app.failure]
#[tokio::test(start_paused = true)]
async fn a_call_has_a_limit_of_memory() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &probe, &configuration).await?;
    locket.publish("1", Some(&Probe::Memory)).await;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe/task@1") => failed,
        () = probe.run() => unreachable!(),
    };
    assert!(failed.reason.contains("memory allocation"), "{}", failed.reason);
    Ok(())
}

// r[app.repeatable] r[app.wait]
/// The expected numbers are constants, so the test fails on a processor that has others.
#[tokio::test(start_paused = true)]
async fn numbers_and_waiting_are_the_same_on_every_host() -> Result<()> {
    let locket = Locket::new();
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &probe, &configuration).await?;
    locket.publish("1", Some(&Probe::Numbers)).await;
    let start = Instant::now();
    let numbers = tokio::select! {
        numbers = locket.wait::<Note>("1") => numbers,
        () = probe.run() => unreachable!(),
    };
    assert_eq!(start.elapsed().as_secs(), 600, "a call waits");
    assert_eq!(repeat(&locket.log).await?, 1);
    assert_eq!(numbers.text, "7fc00000 [7fc00000, 7fc00000, 7fc00000, 7fc00000] 7fffffff 33800000");
    Ok(())
}

/// Deploys an app without arguments, and loads it on the host `server`.
async fn load(locket: &Locket, name: &str) -> Result<App<Memory, Script>> {
    let declared = locket.app(name, &["server"], []).await;
    let configuration = locket.deploy(&BTreeMap::from([(app(name), declared.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    runtime.load(app(name), &declared, &configuration).await
}

// r[app.wait]
#[tokio::test(start_paused = true)]
async fn a_call_that_waits_begins_again_when_something_that_it_has_read_changes() -> Result<()> {
    let locket = Locket::new();
    let clock = load(&locket, "clock").await?;
    let timer = |seconds: u64| Timer { time: seconds * 1000 };
    let due_at = async |id: &str| {
        let events = locket.log.events();
        let due = events.iter().filter(|event| event.key == format!("due@1/{id}").into());
        due.map(|event| event.time.as_second()).collect::<Vec<_>>()
    };
    let people = async {
        locket.publish("late", Some(&timer(1000))).await;
        locket.publish("cancelled", Some(&timer(500))).await;
        sleep(Duration::from_secs(100)).await;
        locket.log.compact();
        locket.publish("early", Some(&timer(300))).await;
        locket.publish("past", Some(&timer(1))).await;
        locket.publish("moved", Some(&timer(400))).await;
        sleep(Duration::from_secs(250)).await;
        locket.publish::<Timer>("cancelled", None).await;
        locket.publish("moved", Some(&timer(600))).await;
    };
    tokio::select! {
        ((), ()) = async { tokio::join!(people, sleep(Duration::from_secs(700))) } => {}
        () = clock.run() => unreachable!(),
    }
    // The app begins again after a restart. Its batch is older than the last compaction.
    let compact = async {
        sleep(Duration::from_secs(100)).await;
        locket.log.compact();
        sleep(Duration::from_mins(15)).await;
    };
    tokio::select! {
        () = compact => {}
        () = clock.run() => unreachable!(),
    }
    assert_eq!(due_at("past").await, [100]);
    assert_eq!(due_at("early").await, [300]);
    assert_eq!(due_at("moved").await, [600]);
    assert_eq!(due_at("late").await, [1000]);
    assert_eq!(due_at("cancelled").await, [0; 0]);
    assert_eq!(locket.current::<Due>("late").await, Some(Due { time: 1_000_000 }));
    // An app handles its own events, which are the removals of the timers.
    assert_eq!(repeat(&locket.log).await?, 11);
    Ok(())
}

/// `nix/tests/browser` tests the same components in browsers.
#[tokio::test(start_paused = true)]
async fn the_widgets_run_on_a_host() -> Result<()> {
    let locket = Locket::new();
    let mut apps = BTreeMap::new();
    for name in ["forecast", "simulation"] {
        let address = Argument::Setting(format!("example.org/{name}"));
        apps.insert(app(name), locket.app(name, &["server"], [("address", address)]).await);
    }
    let configuration = locket.deploy(&apps).await;
    let runtime = locket.runtime("server", Script::default());
    let load = async |name| runtime.load(app(name), &apps[&app(name)], &configuration).await;
    let (forecast, simulation) = (load("forecast").await?, load("simulation").await?);
    let respond = async |app: &App<_, _>, method: &str, path: &str, fields: &str| {
        let request = http::Request::builder().method(method);
        let request = request.uri(format!("https://example.org/{path}"));
        let request = request.body(Bytes::from(fields.to_owned())).expect("a request");
        let (head, body) = app.respond(request).await.into_parts();
        (head.status.as_u16(), String::from_utf8(body.to_vec()).expect("text"))
    };

    let (status, document) = respond(&forecast, "GET", "forecast?growth=2.5", "").await;
    assert!(status == 200 && document.contains("<output>2.5×</output>"), "{document}");

    let visitor = async {
        let day = async || {
            let (_, document) = respond(&simulation, "GET", "simulation", "").await;
            let day = document.split("Day ").nth(1).and_then(|text| text.split(':').next());
            day.and_then(|day| day.parse::<u32>().ok()).expect("a day")
        };
        assert_eq!(day().await, 0);
        assert_eq!(respond(&simulation, "POST", "simulation", "do=start").await.0, 303);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(respond(&simulation, "POST", "simulation", "do=stop").await.0, 303);
        let stopped = day().await;
        assert!((10..=20).contains(&stopped), "{stopped}");
        sleep(Duration::from_secs(1)).await;
        assert_eq!(day().await, stopped);
    };
    tokio::select! {
        () = visitor => {}
        () = simulation.run() => unreachable!(),
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_long_computation_is_a_sequence_of_events() -> Result<()> {
    let locket = Locket::new();
    let worker = load(&locket, "worker").await?;
    locket.publish("1", Some(&Job { parts: 100, sum: 0 })).await;
    // Each run ends within a call.
    while locket.current::<Job>("1").await.is_some_and(|job| job.parts > 0) {
        let _ = timeout(Duration::from_nanos(1), worker.run()).await;
    }
    assert_eq!(locket.current("1").await, Some(Job { parts: 0, sum: 5050 }));
    Ok(())
}

/// A log whose blobs arrive in parts of a size, each of which takes a time.
#[derive(Clone)]
struct Slow(Memory, usize, BTreeMap<Digest, Duration>);

impl Log for Slow {
    fn ordered(&self) -> Self {
        self.clone()
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.0.read(prefixes, after).await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        self.0.append(batch).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.0.store(contents).await
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        let mut contents = Vec::new();
        pin!(self.0.load(digest, offset).await?).read_to_end(&mut contents).await.ok()?;
        let (reader, mut writer) = duplex(1 << 20);
        let (size, time) = (self.1, self.2.get(&digest).copied().unwrap_or_default());
        tokio::spawn(async move {
            for part in contents.chunks(size) {
                sleep(time).await;
                let _ = writer.write_all(part).await;
            }
        });
        Some(reader)
    }
}

// r[app.repeatable]
#[tokio::test(start_paused = true)]
async fn a_blob_has_the_same_parts_and_order_on_every_host() -> Result<()> {
    let blob = async |log: &Memory, byte: u8, size: usize| {
        let digest = log.store(&vec![byte; size][..]).await.expect("a blob");
        Blob { digest, size: size as u64 }
    };
    let mut results = Vec::new();
    for (size, one, other) in [(1 << 20, 0, 1), (777, 1, 0), (100_000, 0, 2000)] {
        let locket = Locket::new();
        let declared = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
        let apps = BTreeMap::from([(app("probe"), declared.clone())]);
        let configuration = locket.deploy(&apps).await;
        let blobs = [blob(&locket.log, 1, 200_000).await, blob(&locket.log, 2, 100_000).await];
        let times = [(blobs[0].digest, one), (blobs[1].digest, other)];
        let times = times.map(|(digest, time)| (digest, Duration::from_millis(time))).into();
        let log = Slow(locket.log("server"), size, times);
        let runtime = Runtime::new(host("server"), key(&host("server")), log, Script::default());
        let probe = runtime.load(app("probe"), &declared, &configuration).await?;
        locket.publish("copy", Some(&Probe::Copy(blobs[0]))).await;
        locket.publish("race", Some(&Probe::Race(blobs[0], blobs[1]))).await;
        tokio::select! {
            _ = locket.wait::<Note>("race") => {}
            () = probe.run() => unreachable!(),
        }
        let copy = locket.current::<File>("copy").await.expect("it is published");
        assert_eq!(copy.contents, blobs[0]);
        assert_eq!(contents(&locket, copy.contents).await, vec![1; 200_000]);
        assert_eq!(repeat(&locket.log).await?, 2);
        let notes = [locket.current::<Note>("copy").await, locket.current::<Note>("race").await];
        results.push(notes.map(|note| note.expect("it is published").text));
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0], results[2]);
    let [copy, race] = &results[0];
    assert_eq!(copy, "100000 [1, 1000, 64535, 1, 1000, 64535, 1, 1000, 64535, 1, 1000, 2391, 0]");
    assert!(race.ends_with(" wait"), "{race}");
    Ok(())
}

// r[log.blobs] r[app.failure]
#[tokio::test(start_paused = true)]
async fn a_blob_that_is_not_stored_is_a_failure() -> Result<()> {
    let locket = Locket::new();
    let declared = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), declared.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &declared, &configuration).await?;
    locket.publish("1", Some(&Probe::Forge)).await;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe/task@1") => failed,
        () = probe.run() => unreachable!(),
    };
    assert_eq!(failed.reason, format!("the blob {} is not stored", "0".repeat(64)));
    Ok(())
}

// r[app.failure]
#[tokio::test(start_paused = true)]
async fn a_damaged_blob_is_a_failure() -> Result<()> {
    let locket = Locket::new();
    let mut declared = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), declared.clone())])).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &declared, &configuration).await?;
    let digest = locket.log.store(&b"photo"[..]).await?;
    locket.publish("1", Some(&Probe::Copy(Blob { digest, size: 5 }))).await;
    locket.log.damage(digest);
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe/task@1") => failed,
        () = probe.run() => unreachable!(),
    };
    let reason = format!("the blob {digest} is damaged");
    assert_eq!(failed.reason, reason);

    declared.component = digest;
    let error = runtime.load(app("probe"), &declared, &configuration).await.err();
    assert_eq!(error.map(|error| error.to_string()), Some(reason));
    Ok(())
}

/// The apps run in one task, so that they use up the budget that tokio gives to it.
#[tokio::test(start_paused = true)]
async fn many_calls_wait_at_the_same_time() -> Result<()> {
    let locket = Locket::new();
    let declared = locket.app("clock", &["server"], []).await;
    let names = (0..150).map(|number| app(&format!("clock-{number}"))).collect::<Vec<_>>();
    let apps = names.iter().map(|name| (name.clone(), declared.clone())).collect();
    let configuration = locket.deploy(&apps).await;
    let runtime = locket.runtime("server", Script::default());
    let loads = names.iter().map(|name| runtime.load(name.clone(), &declared, &configuration));
    let apps = try_join_all(loads).await?;
    locket.publish("1", Some(&Timer { time: 60_000 })).await;
    tokio::select! {
        _ = join_all(apps.iter().map(App::run)) => unreachable!("an app runs until it is stopped"),
        () = sleep(Duration::from_secs(90)) => {}
    }
    let events = locket.log.events();
    let failed = events.iter().filter_map(|event| event.decode::<Failed>().ok()?);
    assert_eq!(failed.collect::<Vec<_>>(), []);
    assert_eq!(events.iter().filter(|event| event.key == Due::key("1")).count(), 1);
    Ok(())
}
