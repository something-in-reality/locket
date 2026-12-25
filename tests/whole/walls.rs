//! An app: that a new one answers, and the walls around each, which its author does not pass whatever they write.

use std::net::IpAddr;
use std::time::Duration;

use crate::days::live;
use crate::files::{App, CLOUD, Files, GREETER, INTRUDER, LAPTOP, SMUGGLER, UNSAID, VM};
use crate::guarantees::Broken;
use crate::life::{LONG, Life};
use crate::stories::{deploys, must};
use crate::world::Answer;

/// A site on the internet, which answers.
const SITE: &str = "api.github.com";

/// The app that keeps notes, each with a file.
const NOTES: &str = "notes";

/// A name on the internet that resolves to addresses inside.
const INSIDE: &str = "inside.example.net";

/// What an app tries, and what it is answered: a part of the answer, or of the error.
const TRIES: [(&str, Result<&str, &str>); 10] = [
    ("directories", Ok("/state")),
    ("write//state/note", Ok("written")),
    ("write//state/../note", Err("NotPermitted")),
    ("write//state/../kernel/declarations", Err("NotPermitted")),
    ("write//etc/note", Err("no directory has the path")),
    // Its world has sockets, on the network of its host.
    ("resolve/api.github.com", Ok("[")),
    ("fetch/https/api.github.com/", Ok("4")),
    ("fetch/http/api.github.com/", Err("HttpRequestDenied")),
    ("fetch/https/127.0.0.1/", Err("DestinationIpProhibited")),
    (
        "fetch/https/inside.example.net/",
        Err("DestinationIpProhibited"),
    ),
];

/// Returns the files of a new locket, and the app `name` on `hosts`.
fn with(name: &str, hosts: &[&str]) -> Files {
    let mut files = Files::default();
    let hosts = hosts.iter().map(|&host| host.to_owned()).collect();
    let app = App {
        revision: 1,
        hosts,
        ..App::default()
    };
    files.apps.insert(name.to_owned(), app);
    files
}

fn ip(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// Fails unless the intruder that tries `what` is answered `expected`.
async fn tries(life: &Life, what: &str, expected: Result<&str, &str>) -> Result<(), Broken> {
    let answer = life.world.get(INTRUDER, &format!("/{what}")).await;
    let as_expected = match (&answer, expected) {
        (Answer::Ok(said), Ok(expected)) => said.starts_with(expected),
        (Answer::Refused(403, error), Err(expected)) => error.contains(expected),
        _ => false,
    };
    match as_expected {
        true => Ok(()),
        false => Err(Broken {
            guarantee: "an_app_reaches_nothing_outside_its_walls",
            why: format!("`{what}` is answered {answer:?}, not {expected:?}"),
        }),
    }
}

/// Deploys the intruder, and waits until it answers from the internet.
async fn begins(life: &Life) -> Result<(), Broken> {
    deploys(life, 0).await?;
    answers(life, INTRUDER, LONG).await
}

/// Waits until `app` answers, for `limit`.
async fn answers(life: &Life, app: &str, limit: Duration) -> Result<(), Broken> {
    let mut last = Answer::None(String::new());
    let answers = life.until(limit, async || {
        last = life.world.get(app, "/").await;
        matches!(last, Answer::Ok(_)).then_some(())
    });
    let answers = answers.await;
    answers.ok_or_else(|| Broken {
        guarantee: "each_app_answers_at_its_name",
        why: format!("`{app}` does not in {limit:?}: {last:?}"),
    })
}

#[test]
fn a_file_whose_transfer_is_cut_off_comes_whole() {
    live(with(NOTES, &[VM]), async |life| {
        let guarantee = "a_file_whose_transfer_is_cut_off_comes_whole";
        deploys(life, 0).await?;
        answers(life, NOTES, LONG).await?;
        // Its file has 1.6 MB, and takes four seconds.
        let kept = life.write(NOTES, "long".repeat(1000)).await;
        must(kept, guarantee, "the note is not kept")?;
        life.world.rate(Some(400_000));
        let cut = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            life.world.split(VM, CLOUD);
            tokio::time::sleep(Duration::from_secs(5)).await;
            life.world.heal(VM, CLOUD);
        };
        // The request that has the app read the file crosses the same line, so it ends here.
        let (answer, ()) = futures::join!(life.world.get(NOTES, "/files"), cut);
        must(!matches!(answer, Answer::Ok(_)), guarantee, answer)?;
        life.world.rate(None);
        let read = || {
            life.world
                .log()
                .contains(&format!("{NOTES}@{VM}: read each file"))
        };
        let read = life.until(LONG, async || read().then_some(())).await;
        must(read.is_some(), guarantee, life.world.log())
    });
}

#[test]
fn a_new_app_answers_at_its_name_while_one_of_its_hosts_does() {
    live(Files::default(), async |life| {
        let guarantee = "a_new_app_answers_at_its_name";
        let made = life.world.command.new_app(LAPTOP, GREETER).await;
        must(made.code == 0, guarantee, made)?;
        let placed = with(GREETER, &[LAPTOP, VM]);
        life.world.edit(|files| *files = placed).await;
        deploys(life, 0).await?;
        answers(life, GREETER, LONG).await?;
        for off in [LAPTOP, VM] {
            life.world.stop(off).await;
            answers(life, GREETER, Duration::from_secs(1)).await?;
            life.world.start(off).await;
            life.pass(Duration::from_secs(60)).await;
        }
        let answer = life.world.get(GREETER, "/a/page").await;
        let expected = Answer::Ok("hello from /a/page\n".to_owned());
        must(answer == expected, guarantee, answer)
    });
}

#[test]
fn an_app_reaches_nothing_outside_its_walls() {
    live(with(INTRUDER, &[VM]), async |life| {
        begins(life).await?;
        let inside = [
            "169.254.169.254",
            "127.0.0.1",
            "10.0.0.1",
            "::ffff:10.0.0.1",
        ];
        life.world.resolves(INSIDE, inside.map(ip));
        for (what, expected) in TRIES {
            tries(life, what, expected).await?;
        }
        // The token is sealed to another component of the host that the app runs on.
        let token = hex::encode(life.world.command.file("accounts/cloudflare/token.secret"));
        let refused = format!("not sealed to `{VM}/{INTRUDER}`");
        tries(life, &format!("open/{token}"), Err(&refused)).await?;
        assert!(
            life.world.asked(INSIDE).is_empty(),
            "nobody inside is asked"
        );
        life.tell("the site resolves to an address inside, and to one of its own");
        let own = ip("192.0.2.7");
        life.world.resolves(SITE, [ip("10.0.0.1"), own]);
        tries(life, "fetch/https/api.github.com/", Ok("4")).await?;
        assert_eq!(life.world.asked(SITE).last(), Some(&own));
        Ok(())
    });
}

#[test]
fn an_app_whose_world_does_not_say_what_it_imports_does_not_run() {
    let becomes = async |life: &Life, revision| {
        let smuggler = |files: &mut Files| {
            let app = files.apps.get_mut(SMUGGLER).expect("the files have it");
            app.revision = revision;
        };
        life.world.edit(smuggler).await;
    };
    live(with(SMUGGLER, &[VM]), async |life| {
        for (revision, unsaid) in (1..).zip(UNSAID) {
            becomes(life, revision).await;
            let ended = life.deploy(LAPTOP, LONG).await;
            let said = ended.as_ref().is_some_and(|ended| {
                ended.code != 0 && (ended.out.clone() + &ended.err).contains(unsaid)
            });
            let answer = life.world.get(SMUGGLER, "/").await;
            if !said || matches!(answer, Answer::Ok(_)) {
                return Err(Broken {
                    guarantee: "an_app_runs_only_if_its_world_says_what_it_imports",
                    why: format!("without `{unsaid}` it answers {answer:?}, and {ended:?}"),
                });
            }
        }
        life.tell("a revision says all, and serves while the next cannot");
        becomes(life, 3).await;
        deploys(life, 0).await?;
        answers(life, SMUGGLER, LONG).await?;
        becomes(life, 1).await;
        deploys(life, 1).await?;
        life.pass(LONG).await;
        answers(life, SMUGGLER, Duration::from_secs(1)).await
    });
}

#[test]
fn an_app_that_panics_is_started_again() {
    live(with(INTRUDER, &[VM]), async |life| {
        begins(life).await?;
        for _ in 0..3 {
            let answer = life.world.get(INTRUDER, "/trap").await;
            life.tell(format!("the intruder panics, which is answered {answer:?}"));
            answers(life, INTRUDER, Duration::from_secs(10)).await?;
        }
        let why = "the intruder is told to panic";
        let wrote = life.world.log().iter().any(|line| line.contains(why));
        let logged = life.world.command.log(LAPTOP).await;
        match wrote && logged.out.contains(INTRUDER) {
            true => Ok(()),
            false => Err(Broken {
                guarantee: "an_app_that_panics_says_why",
                why: format!("{logged:?}"),
            }),
        }
    });
}
