//! Getting into a host: `locket:programs/login`, and the command `run`, which calls it.

use std::assert_matches;

use bytes::Bytes;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{StreamExt as _, future};
use kernel::Message;
use manifest::Locket;
use schema::declaration::{Envelope, FORMAT};
use schema::kernel::{Declare, Exit as Ended};
use schema::programs::{Login, Screen, Size};
use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET};
use schema::{Error, Name};
use tests::{Exit, Sim, User, Verb, each_seed, locket};

/// Returns the canonical locket with the user `alice` on the laptop, the guest and the cloud host,
/// and `carol` on the laptop alone.
fn shared() -> Locket {
    let mut locket = locket();
    for (user, host) in [
        ("alice", LAPTOP),
        ("alice", GUEST),
        ("alice", CLOUD),
        ("carol", LAPTOP),
    ] {
        let host = locket.hosts.get_mut(&host).expect("a host");
        host.users.push(user.parse().expect("a user's name"));
    }
    locket
}

/// A shell on a host, on a terminal.
struct Shell {
    typed: mpsc::UnboundedSender<schema::Result<Bytes>>,
    sizes: mpsc::UnboundedSender<schema::Result<Bytes>>,
    output: BoxStream<'static, schema::Result<Bytes>>,
    ended: BoxStream<'static, schema::Result<Bytes>>,
}

impl Shell {
    /// Opens the shell of `user` on `host`.
    async fn open(user: &User, host: &Name) -> schema::Result<Shell> {
        let size = Size {
            columns: 80,
            rows: 24,
        };
        let kind = "xterm-256color".to_owned();
        let (typed, input) = mpsc::unbounded();
        let (sizes, changes) = mpsc::unbounded();
        let request = Message {
            value: Login {
                program: Vec::new(),
                screen: Some(Screen { kind, size }),
            },
            streams: vec![input.boxed(), changes.boxed()],
        };
        let answer = user.request(Some(host), request).await?;
        let [output, _, ended] = <[_; 3]>::try_from(answer.streams)
            .ok()
            .expect("the output, the errors and the end");
        Ok(Shell {
            typed,
            sizes,
            output,
            ended,
        })
    }

    /// Types `keys`.
    fn types(&self, keys: &str) {
        let keys = Bytes::copy_from_slice(keys.as_bytes());
        self.typed.unbounded_send(Ok(keys)).expect("a terminal");
    }

    /// Returns the next that the shell writes.
    async fn reads(&mut self) -> String {
        let chunk = self.output.next().await.expect("output");
        String::from_utf8(chunk.expect("a chunk").to_vec()).expect("text")
    }

    /// Returns how the shell ended.
    async fn ends(mut self) -> Ended {
        let ended = self.ended.next().await.expect("an end");
        schema::decode(&ended.expect("the shell ends")).expect("an end")
    }
}

#[test]
fn a_user_is_the_same_user_on_each_host_that_lists_them() {
    each_seed(async || {
        let sim = Sim::new(shared()).await;
        for (from, to) in [(LAPTOP, GUEST), (GUEST, CLOUD), (CLOUD, LAPTOP)] {
            let mut shell = Shell::open(&sim.user("alice", &from), &to)
                .await
                .expect("a shell");
            assert_eq!(shell.reads().await, format!("alice@{to} 80x24$ "));
            shell.types("k");
            assert_eq!(shell.reads().await, "k");
            let size = Size {
                columns: 120,
                rows: 40,
            };
            let size = Bytes::from(schema::encode(&size));
            shell.sizes.unbounded_send(Ok(size)).expect("a terminal");
            assert_eq!(shell.reads().await, format!("alice@{to} 120x40$ "));
            shell.types("exit 7");
            assert_eq!(shell.ends().await, Ended::Exited(7));
        }
    });
}

#[test]
fn a_user_is_refused_where_they_are_not_listed() {
    each_seed(async || {
        let sim = Sim::new(shared()).await;
        for (user, from, to, unlisted) in [
            ("carol", LAPTOP, GUEST, GUEST),
            ("carol", GUEST, LAPTOP, GUEST),
            ("bob", LAPTOP, GUEST, LAPTOP),
            ("root", LAPTOP, GUEST, LAPTOP),
        ] {
            let opened = Shell::open(&sim.user(user, &from), &to).await;
            let reason = format!("`{unlisted}` has no user `{user}`");
            assert_matches!(opened.map(drop), Err(Error::Reject(said)) if said.contains(&reason));
        }
    });
}

#[test]
fn twenty_shells_open_at_once_and_each_is_its_own() {
    each_seed(async || {
        let sim = Sim::new(shared()).await;
        let alice = sim.user("alice", &LAPTOP);
        let guest = GUEST;
        let opened = (0..20).map(|_| Shell::open(&alice, &guest));
        let opened = future::try_join_all(opened).await;
        let mut shells = opened.expect("twenty shells");
        for (index, shell) in shells.iter().enumerate() {
            shell.types(&index.to_string());
        }
        for (index, shell) in shells.iter_mut().enumerate() {
            assert_eq!(shell.reads().await, "alice@guest 80x24$ ");
            assert_eq!(shell.reads().await, index.to_string());
        }
        for (status, shell) in (0..).zip(shells) {
            shell.types(&format!("exit {status}"));
            assert_eq!(shell.ends().await, Ended::Exited(status));
        }
    });
}

/// Returns `locket run <host> <program>`, with `--recover` or without.
fn run(recover: bool, host: Name, program: &[&str]) -> Verb {
    Verb::Run {
        recover,
        host,
        program: program.iter().map(|word| (*word).to_owned()).collect(),
    }
}

#[test]
fn the_command_runs_a_program_as_its_user_and_ends_as_the_program_does() {
    each_seed(async || {
        let sim = Sim::new(shared()).await;
        let named = sim.run(run(false, GUEST, &["whoami"])).await;
        assert_eq!(named.text, "alice\n");
        assert_matches!(named.exit, Ok(Exit::Program(Ended::Exited(0))));
        let failed = sim.run(run(false, GUEST, &["exit", "7"])).await;
        assert_matches!(failed.exit, Ok(Exit::Program(Ended::Exited(7))));
    });
}

#[test]
fn the_lockets_key_is_root_on_a_host_whatever_declaration_it_has() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let whoami = async || {
            let shown = sim.run(run(true, GUEST, &["whoami"])).await;
            assert_matches!(shown.exit, Ok(Exit::Program(Ended::Exited(0))));
            assert_eq!(shown.text, "root\n");
        };
        let running = sim.declaration();
        let body = b"a declaration of another format".to_vec();
        let key = schema::test::root(sim.seed()).child(&LOCKET);
        let (serial, systems) = (running.serial + 1, running.systems());
        let envelope = Envelope::sign(serial, systems, FORMAT + 1, &body, &key);
        let unread = Declare { envelope, body };
        let handed = sim.operator().call(&tests::kernel(GUEST), unread).await;
        assert_matches!(handed, Ok(_));
        whoami().await;
        sim.host(&GUEST).lose().await;
        assert_eq!(sim.host(&GUEST).serial(), None);
        whoami().await;
    });
}
