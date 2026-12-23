//! [`Step`]: a thing that an owner does or that goes wrong. A step can be taken in any state of a
//! life, and does nothing where it has no meaning, so a run that fails still means something with
//! any of its steps taken out.

use std::fmt;
use std::time::Duration;

use rand::rngs::StdRng;
use rand::seq::IndexedRandom as _;
use rand::{RngExt as _, SeedableRng as _};

use crate::files::{ALICE, App, BOB, CLOUD, Files, Host, LAPTOP, SPARE, VM, ZONE};
use crate::life::Life;

/// Each host that a file may declare.
const HOSTS: [&str; 4] = [LAPTOP, VM, CLOUD, SPARE];

/// The app that comes and goes.
const DIARY: &str = "diary";

/// A step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// The owner edits the files.
    Edit(Edit),
    /// The owner deploys from a host, and goes on after so many minutes if it has not ended.
    Deploy(&'static str, u64),
    /// A user runs a program on the second host from the first.
    Login(&'static str, &'static str, &'static str),
    /// Somebody writes so many notes to an app.
    Write(&'static str, u8),
    /// So many minutes pass.
    Wait(u64),
    /// A host is turned off.
    Stop(&'static str),
    /// A host that is off is turned on.
    Start(&'static str),
    /// The power of a host fails, while so many more writes reach its disk, of the last of which so
    /// much is torn. It comes back after so many minutes.
    PowerCut(&'static str, usize, u8, u64),
    /// A host loses its disk.
    Lose(&'static str),
    /// The database is backed up.
    BackUp,
    /// The database's host loses its disk, and the backup is restored.
    Restore,
    /// The network is cut between two hosts.
    Split(&'static str, &'static str),
    /// The network heals between two hosts.
    Heal(&'static str, &'static str),
    /// The network loses so many in a hundred messages, and delays each for up to so many
    /// milliseconds.
    Weather(u8, u64),
    /// The next configuration of a host does not build.
    BreakBuild(&'static str),
    /// Activations fail on a host, or work again.
    Activations(&'static str, bool),
    /// The vendors fail now and then, or work again.
    Vendors(bool),
    /// Somebody hands a host the oldest declaration again.
    Replay(&'static str),
    /// Somebody hands a host a declaration that they signed with a key of their own.
    Forge(&'static str),
}

/// An edit of the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Edit {
    /// A host's configuration changes.
    Host(&'static str),
    /// An app has a new revision.
    App(&'static str),
    /// The app `diary` is added to a host, moved to it, or removed.
    Diary(Option<&'static str>),
    /// The guest `spare` is added, or removed.
    Spare(bool),
    /// A hostname has a text record, or none.
    Record(&'static str, Option<u8>),
    /// Bob's secret has a new value.
    Secret(u8),
    /// Bob is a user of a host, or is not.
    Bob(&'static str, bool),
    /// The files are again what they were so many deploys ago.
    Undo(usize),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Edit(edit) => write!(f, "the owner {edit}"),
            Step::Deploy(host, minutes) => {
                write!(
                    f,
                    "the owner deploys from {host}, and waits {minutes} min at most"
                )
            }
            Step::Login(user, from, to) => write!(f, "{user} logs in to {to} from {from}"),
            Step::Write(app, notes) => write!(f, "{notes} notes are written to {app}"),
            Step::Wait(minutes) => write!(f, "{minutes} min pass"),
            Step::Stop(host) => write!(f, "{host} is turned off"),
            Step::Start(host) => write!(f, "{host} is turned on"),
            Step::PowerCut(host, steps, torn, minutes) => write!(
                f,
                "{host} loses power after {steps} more writes, {torn}/256 of the rest torn, for \
                 {minutes} min"
            ),
            Step::Lose(host) => write!(f, "{host} loses its disk"),
            Step::BackUp => write!(f, "the database is backed up"),
            Step::Restore => write!(f, "{CLOUD} loses its disk, and the backup is restored"),
            Step::Split(a, b) => write!(f, "the network is cut between {a} and {b}"),
            Step::Heal(a, b) => write!(f, "the network heals between {a} and {b}"),
            Step::Weather(percent, delay) => {
                write!(
                    f,
                    "the network loses {percent}% and delays by up to {delay} ms"
                )
            }
            Step::BreakBuild(host) => write!(f, "the next configuration of {host} does not build"),
            Step::Activations(host, true) => write!(f, "activations on {host} work"),
            Step::Activations(host, false) => write!(f, "activations on {host} fail"),
            Step::Vendors(true) => write!(f, "the vendors work"),
            Step::Vendors(false) => write!(f, "the vendors fail now and then"),
            Step::Replay(host) => write!(f, "{host} is handed the oldest declaration again"),
            Step::Forge(host) => write!(f, "{host} is handed a declaration signed by another key"),
        }
    }
}

impl fmt::Display for Edit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Edit::Host(host) => write!(f, "changes {host}"),
            Edit::App(app) => write!(f, "releases {app}"),
            Edit::Diary(Some(host)) => write!(f, "puts {DIARY} on {host}"),
            Edit::Diary(None) => write!(f, "removes {DIARY}"),
            Edit::Spare(true) => write!(f, "adds {SPARE}"),
            Edit::Spare(false) => write!(f, "removes {SPARE}"),
            Edit::Record(name, Some(text)) => write!(f, "gives {name} the text {text}"),
            Edit::Record(name, None) => write!(f, "removes the text of {name}"),
            Edit::Secret(value) => write!(f, "seals the secret {value}"),
            Edit::Bob(host, true) => write!(f, "lists {BOB} on {host}"),
            Edit::Bob(host, false) => write!(f, "no longer lists {BOB} on {host}"),
            Edit::Undo(deploys) => write!(f, "takes the files of {deploys} deploys ago"),
        }
    }
}

/// Draws the steps of a day from `seed`: `edits` of the files, each deployed, and what happens
/// around them.
pub(crate) fn drawn(seed: u64, edits: usize) -> Vec<Step> {
    let mut random = StdRng::seed_from_u64(seed ^ 0x6461_7973);
    let mut steps = vec![Step::Deploy(LAPTOP, 60)];
    for _ in 0..edits {
        for _ in 0..random.random_range(0..3) {
            steps.push(fault(&mut random));
        }
        for _ in 0..random.random_range(1..3) {
            steps.push(Step::Edit(edit(&mut random)));
        }
        let host = any(&mut random, &[LAPTOP, LAPTOP, VM, CLOUD]);
        steps.push(Step::Deploy(host, *any(&mut random, &[0, 1, 5, 30])));
        for _ in 0..random.random_range(0..3) {
            steps.push(use_of_it(&mut random));
        }
    }
    steps
}

/// Draws the last edits of a day from `seed`, for a time when everything works.
pub(crate) fn last(seed: u64) -> Vec<Step> {
    let mut random = StdRng::seed_from_u64(seed ^ 0x6c61_7374);
    let edits = random.random_range(1..5);
    (0..edits).map(|_| Step::Edit(edit(&mut random))).collect()
}

/// Draws the steps of a short day from `seed`: a change is deployed while the network is cut between
/// two hosts, one host restarts, and notes are written throughout.
pub(crate) fn short(seed: u64) -> Vec<Step> {
    let mut random = StdRng::seed_from_u64(seed ^ 0x7368_6f72);
    let (a, b) = *any(&mut random, &[(LAPTOP, CLOUD), (LAPTOP, VM), (VM, CLOUD)]);
    let host = *any(&mut random, &[LAPTOP, VM, CLOUD]);
    let changed = *any(&mut random, &[LAPTOP, VM, CLOUD]);
    let mut wait = || Step::Wait(random.random_range(0..10));
    vec![
        Step::Deploy(LAPTOP, 60),
        // The app's certificate is ordered once its name resolves.
        Step::Wait(5),
        Step::Write("notes", 3),
        Step::Split(a, b),
        Step::Edit(Edit::Host(changed)),
        Step::Edit(Edit::App("notes")),
        Step::Deploy(LAPTOP, 5),
        Step::Stop(host),
        Step::Write("notes", 2),
        wait(),
        Step::Start(host),
        Step::Write("notes", 2),
        wait(),
        Step::Heal(a, b),
    ]
}

/// Returns one of `from`.
fn any<'a, T>(random: &mut StdRng, from: &'a [T]) -> &'a T {
    from.choose(random).expect("something to choose from")
}

/// Draws something that goes wrong, or comes right again.
fn fault(random: &mut StdRng) -> Step {
    let host = *any(random, &HOSTS);
    let pair = *any(
        random,
        &[(LAPTOP, CLOUD), (LAPTOP, VM), (VM, CLOUD), (CLOUD, SPARE)],
    );
    let minutes = random.random_range(0..40);
    match random.random_range(0..22) {
        0 | 1 => Step::Stop(host),
        2 | 3 => Step::Start(host),
        4..=7 => Step::PowerCut(
            any(random, &[CLOUD, CLOUD, VM, LAPTOP]),
            random.random_range(0..6),
            random.random(),
            minutes,
        ),
        8 => Step::Lose(any(random, &[LAPTOP, VM, SPARE, CLOUD])),
        9 => Step::BackUp,
        10 => Step::Restore,
        11 | 12 => Step::Split(pair.0, pair.1),
        13 | 14 => Step::Heal(pair.0, pair.1),
        15 => Step::Weather(random.random_range(0..10), random.random_range(0..2000)),
        16 => Step::BreakBuild(host),
        17 => Step::Activations(host, false),
        18 => Step::Activations(host, true),
        19 => Step::Replay(host),
        20 => Step::Forge(host),
        _ => Step::Vendors(random.random()),
    }
}

/// Draws an edit of the files.
fn edit(random: &mut StdRng) -> Edit {
    let host = *any(random, &HOSTS);
    match random.random_range(0..14) {
        0..=3 => Edit::Host(host),
        4 | 5 => Edit::App(any(random, &["notes", DIARY])),
        6 => Edit::Diary(Some(*any(random, &[CLOUD, VM]))),
        7 => Edit::Diary(None),
        8 => Edit::Spare(random.random()),
        9 => Edit::Record("mail", random.random::<bool>().then(|| random.random())),
        10 => Edit::Secret(random.random()),
        11 => Edit::Bob(host, random.random()),
        _ => Edit::Undo(random.random_range(1..4)),
    }
}

/// Draws a use of what is deployed.
fn use_of_it(random: &mut StdRng) -> Step {
    match random.random_range(0..5) {
        0 | 1 => Step::Write(any(random, &["notes", DIARY]), random.random_range(1..6)),
        2 => {
            let user = any(random, &[ALICE, BOB]);
            Step::Login(user, any(random, &[LAPTOP, VM]), any(random, &HOSTS))
        }
        3 => Step::BackUp,
        _ => Step::Wait(random.random_range(1..90)),
    }
}

impl Step {
    /// Takes the step.
    pub(crate) async fn take(&self, life: &Life) {
        let world = &life.world;
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let known = |host: &str| world.exists(host);
        match self {
            Step::Edit(edit) => {
                let earlier = life.deployed.borrow().clone();
                world.edit(|files| edit.make(files, &earlier)).await;
            }
            Step::Deploy(host, limit) => {
                if world.runs(host) {
                    drop(life.deploy(host, minutes(*limit)).await);
                }
            }
            Step::Login(user, from, to) => {
                if world.runs(from) {
                    let login = world.command.login(user, from, to, "whoami");
                    let login = tokio::time::timeout(minutes(1), login).await;
                    life.tell(format!("  {login:?}"));
                }
            }
            Step::Write(app, notes) => {
                let mut acknowledged = 0;
                for _ in 0..*notes {
                    acknowledged += u8::from(life.note(app).await);
                }
                life.tell(format!("  {acknowledged} acknowledged"));
            }
            Step::Wait(limit) => life.pass(minutes(*limit)).await,
            Step::Stop(host) => world.stop(host).await,
            Step::Start(host) => {
                if known(host) && !world.runs(host) {
                    world.start(host).await;
                }
            }
            Step::PowerCut(host, steps, torn, limit) => {
                if world.runs(host) {
                    world.cut_power(host, *steps, *torn).await;
                    life.pass(minutes(*limit)).await;
                    if !world.runs(host) {
                        world.start(host).await;
                    }
                }
            }
            Step::Lose(host) => {
                if known(host) {
                    life.lose(host).await;
                }
            }
            Step::BackUp => {
                if known(CLOUD) {
                    life.back_up().await;
                }
            }
            Step::Restore => {
                if !life.restore().await {
                    life.tell("  there is no backup, so nothing happens");
                }
            }
            Step::Split(a, b) => world.split(a, b),
            Step::Heal(a, b) => world.heal(a, b),
            Step::Weather(percent, delay) => {
                world.weather(*percent, Duration::from_millis(*delay));
            }
            Step::BreakBuild(host) => {
                if let Some(declared) = world.files().hosts.get(*host) {
                    world.break_build(host, declared.revision + 1);
                }
            }
            Step::Activations(host, work) => {
                if known(host) {
                    world.break_activation(host, !work);
                }
            }
            Step::Vendors(work) => world.vendors(!work),
            Step::Replay(host) => world.replay(host),
            Step::Forge(host) => world.forge(host),
        }
    }
}

impl Edit {
    /// Makes the edit in `files`, where `earlier` are those of each deploy so far.
    fn make(&self, files: &mut Files, earlier: &[Files]) {
        match self {
            Edit::Host(host) => {
                if let Some(host) = files.hosts.get_mut(*host) {
                    host.revision += 1;
                }
            }
            Edit::App(app) => {
                if let Some(app) = files.apps.get_mut(*app) {
                    app.revision += 1;
                }
            }
            Edit::Diary(Some(host)) => {
                let revision = files.apps.get(DIARY).map_or(1, |diary| diary.revision);
                let host = (*host).to_owned();
                files.apps.insert(DIARY.to_owned(), App { revision, host });
            }
            Edit::Diary(None) => drop(files.apps.remove(DIARY)),
            Edit::Spare(true) => drop(
                files
                    .hosts
                    .entry(SPARE.to_owned())
                    .or_insert_with(Host::new),
            ),
            Edit::Spare(false) => drop(files.hosts.remove(SPARE)),
            Edit::Record(name, text) => {
                let name = format!("{name}.{ZONE}");
                match text {
                    Some(text) => files.records.insert(name, format!("text {text}")),
                    None => files.records.remove(&name),
                };
            }
            Edit::Secret(value) => files.secret = Some(format!("secret {value}")),
            Edit::Bob(host, listed) => {
                if let Some(host) = files.hosts.get_mut(*host) {
                    match listed {
                        true => host.users.insert(BOB.to_owned()),
                        false => host.users.remove(BOB),
                    };
                }
            }
            Edit::Undo(deploys) => {
                if let Some(index) = earlier.len().checked_sub(deploys + 1) {
                    *files = earlier[index].clone();
                }
            }
        }
    }
}

/// Makes everything work again: each machine is on, the network is whole, and the next
/// configurations build.
pub(crate) async fn mend(life: &Life) {
    let world = &life.world;
    world.vendors(false);
    world.weather(0, Duration::ZERO);
    for a in HOSTS {
        for b in HOSTS {
            world.heal(a, b);
        }
    }
    for host in HOSTS.into_iter().filter(|host| world.exists(host)) {
        world.break_activation(host, false);
        if !world.runs(host) {
            world.start(host).await;
        }
    }
    // A configuration that did not build has a successor that does.
    let broken = world.broken();
    let mend = |files: &mut Files| {
        for (host, declared) in &mut files.hosts {
            while broken.contains(&(host.clone(), declared.revision)) {
                declared.revision += 1;
            }
        }
    };
    world.edit(mend).await;
}
