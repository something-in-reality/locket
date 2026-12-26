//! The guarantees that an app has.

mod stand;

use std::{collections::BTreeMap, time::Duration};

use bytes::Bytes;
use futures::future::join_all;
use locket_core::{Answer, Argument, Connected, Failed, Handled, Outcome, Request, Switched};
use locket_runtime::{Result, World, link};
use tokio::time::sleep;

use stand::{Comment, Locket, Note, Probe, Script, account, app, component, names};

// r[deploy.linked]
#[test]
fn an_import_without_a_source_is_an_error() -> Result<()> {
    let world = |name: &str| World::of(component(name));
    let apps = BTreeMap::from([
        (app("alerts"), (world("alerts")?, BTreeMap::new())),
        (app("blog"), (world("comments")?, BTreeMap::new())),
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
            "app `probe` handles `command@1`, which nothing publishes",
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
    let mut locket = Locket::new().await;
    let arguments = [
        ("resend", account(&["server", "workstation"])),
        ("to", Argument::Setting("alice@example.org".into())),
    ];
    let alerts = locket.app("alerts", &["server", "workstation"], arguments).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("alerts"), alerts.clone())])).await;
    let service = Script::new(&[None, Some(503), Some(429), Some(422)]);
    let server = locket.runtime("server", service.clone()).load(app("alerts"), &alerts).await?;
    let idle = Script::default();
    let workstation = locket.runtime("workstation", idle.clone());
    let workstation = workstation.load(app("alerts"), &alerts).await?;
    let test = async {
        locket.publish("server", Some(&Connected::Connected)).await;
        locket.publish("workstation", Some(&Connected::Connected)).await;
        let outcome = Outcome::CameBack("no network".into());
        locket.publish("workstation", Some(&Switched { number: 1, outcome })).await;
        locket.wait::<Answer>("alerts/resend/workstation").await
    };
    let answer = tokio::select! {
        answer = test => answer,
        () = server.run(configuration) => unreachable!(),
        () = workstation.run(configuration) => unreachable!(),
    };

    assert_eq!((answer.status, answer.body), (422, b"done".to_vec()));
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
    assert!(idle.sent().is_empty(), "only the first host performs requests");
    Ok(())
}

// r[effect.credential]
#[tokio::test(start_paused = true)]
async fn a_request_has_the_origin_of_its_account() -> Result<()> {
    let mut locket = Locket::new().await;
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let service = Script::default();
    let probe = locket.runtime("server", service.clone()).load(app("probe"), &probe).await?;
    locket.publish("server", Some(&Connected::Connected)).await;
    locket.publish("1", Some(&Probe::Send("//evil.example/a?b".into()))).await;
    locket.publish("2", Some(&Probe::Send("@evil.example".into()))).await;
    let failed = tokio::select! {
        failed = async {
            locket.wait::<Answer>("probe/service/1").await;
            locket.wait::<Failed>("probe").await
        } => failed,
        () = probe.run(configuration) => unreachable!(),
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
    let locket = Locket::new().await;
    let address = Argument::Setting("example.org".into());
    let comments = locket.app("comments", &["server"], [("address", address)]).await;
    let runtime = locket.runtime("server", Script::default());
    let comments = runtime.load(app("comments"), &comments).await?;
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
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_call_observes_the_time_of_its_event_and_its_own_events() -> Result<()> {
    let mut locket = Locket::new().await;
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let app = locket.runtime("server", Script::default()).load(app("probe"), &probe).await?;
    let position = locket.publish("inputs", Some(&Probe::Inputs)).await;
    locket.publish("notes", Some(&Probe::Notes)).await;
    let (inputs, notes) = tokio::select! {
        notes = async { (locket.wait::<Note>("inputs").await, locket.wait::<Note>("notes").await) } => notes,
        () = app.run(configuration) => unreachable!(),
    };
    let events = locket.events().await;
    let event = events.iter().find(|event| event.position == position).expect("it is published");
    let time = event.time.as_millisecond().to_string();
    assert_eq!(inputs.text.split(' ').next(), Some(time.as_str()));
    assert_eq!(notes.text, "second; list/a");
    Ok(())
}

// r[app.failure]
#[tokio::test(start_paused = true)]
async fn an_app_stops_at_the_event_at_which_it_panics() -> Result<()> {
    let mut locket = Locket::new().await;
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let apps = BTreeMap::from([(app("probe"), probe.clone())]);
    let configuration = locket.deploy(&apps).await;
    let runtime = locket.runtime("server", Script::default());
    let probe = runtime.load(app("probe"), &probe).await?;
    let position = locket.publish("1", Some(&Probe::Panic)).await;
    locket.publish("2", Some(&Probe::Inputs)).await;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe") => failed,
        () = probe.run(configuration) => unreachable!(),
    };
    assert_eq!(failed.event, Some(position.into()));
    assert!(failed.reason.contains("asked to"), "{}", failed.reason);

    // The same configuration doesn't repeat the call. A later one does.
    let length = locket.events().await.len();
    tokio::select! {
        () = sleep(Duration::from_secs(60)) => {}
        () = probe.run(configuration) => unreachable!(),
    }
    assert_eq!(locket.events().await.len(), length);
    locket.publish::<Probe>("1", None).await;
    let configuration = locket.deploy(&apps).await;
    tokio::select! {
        () = sleep(Duration::from_secs(60)) => {}
        () = probe.run(configuration) => unreachable!(),
    }
    let again = locket.events().await;
    let failures = again.iter().filter(|event| event.key.type_name() == "failed@1");
    assert_eq!(
        failures.map(|event| event.value.is_some()).collect::<Vec<_>>(),
        [true, false, true]
    );

    // Removing the app removes its state.
    runtime.retain(configuration, &names(&apps)).await;
    assert!(locket.current::<Handled>("probe").await.is_some());
    runtime.retain(position, &names(&BTreeMap::new())).await;
    assert!(locket.current::<Handled>("probe").await.is_some(), "the configuration is not current");
    runtime.retain(configuration, &names(&BTreeMap::new())).await;
    assert_eq!(locket.current::<Handled>("probe").await, None);
    assert_eq!(locket.current::<Failed>("probe").await, None);
    Ok(())
}

// r[app.failure]
#[tokio::test]
async fn a_call_has_a_limit_of_processor_time() -> Result<()> {
    let mut locket = Locket::new().await;
    let probe = locket.app("probe", &["server"], [("service", account(&["server"]))]).await;
    let configuration = locket.deploy(&BTreeMap::from([(app("probe"), probe.clone())])).await;
    let probe = locket.runtime("server", Script::default()).load(app("probe"), &probe).await?;
    locket.publish("1", Some(&Probe::Endless)).await;
    let mut turns = 0;
    let failed = tokio::select! {
        failed = locket.wait::<Failed>("probe") => failed,
        () = probe.run(configuration) => unreachable!(),
        () = async { loop { sleep(Duration::from_millis(1)).await; turns += 1; } } => unreachable!(),
    };
    assert!(failed.reason.contains("processor time"), "{}", failed.reason);
    assert!(turns > 100, "other tasks had {turns} turns");
    Ok(())
}
