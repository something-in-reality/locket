//! [`Step`]: a thing that an owner does or that goes wrong. A step can be taken in any state of a
//! life, and does nothing where it has no meaning, so a run that fails still means something with
//! any of its steps taken out.

use std::fmt;
use std::time::Duration;

use rand::rngs::StdRng;
use rand::seq::{IndexedRandom as _, SliceRandom as _};
use rand::{RngExt as _, SeedableRng as _};

use crate::files::{ALICE, App, BOB, CLOUD, Files, HOSTS, Host, LAPTOP, SPARE, VM, ZONE};
use crate::guarantees::Broken;
use crate::life::Life;
use crate::ports;
use crate::stories::{STORIES, Story};

/// The app that comes and goes.
const DIARY: &str = "diary";

/// A step.
#[derive(Debug, Clone)]
pub(crate) enum Step {
    /// Something happens while nothing else is wrong.
    Story(Story),
    /// The owner edits the files.
    Edit(Edit),
    /// The owner deploys from a host, and goes on after so many minutes if it has not ended.
    Deploy(&'static str, u64),
    /// The owner deploys from the laptop, and interrupts it after so many milliseconds.
    Interrupt(u64),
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
    /// `locketd` restarts on a host, and its machine does not.
    Restart(&'static str),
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
    /// The mail server is on a host, or on none.
    Mail(Option<&'static str>),
    /// `cloud` has a bucket for its backups from now on.
    Backups,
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
            Step::Story((told, _)) => write!(f, "{told}"),
            Step::Edit(edit) => write!(f, "the owner {edit}"),
            Step::Deploy(host, minutes) => {
                write!(
                    f,
                    "the owner deploys from {host}, and waits {minutes} min at most"
                )
            }
            Step::Interrupt(after) => write!(f, "the owner interrupts a deploy after {after} ms"),
            Step::Login(user, from, to) => write!(f, "{user} logs in to {to} from {from}"),
            Step::Write(app, notes) => write!(f, "{notes} notes are written to {app}"),
            Step::Wait(minutes) => write!(f, "{minutes} min pass"),
            Step::Stop(host) => write!(f, "{host} is turned off"),
            Step::Start(host) => write!(f, "{host} is turned on"),
            Step::Restart(host) => write!(f, "locketd restarts on {host}"),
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
            Edit::Mail(Some(host)) => write!(f, "puts the mail server on {host}"),
            Edit::Mail(None) => write!(f, "removes the mail server"),
            Edit::Backups => write!(f, "has {CLOUD} back up"),
            Edit::Secret(value) => write!(f, "seals the secret {value}"),
            Edit::Bob(host, true) => write!(f, "lists {BOB} on {host}"),
            Edit::Bob(host, false) => write!(f, "no longer lists {BOB} on {host}"),
            Edit::Undo(deploys) => write!(f, "takes the files of {deploys} deploys ago"),
        }
    }
}

/// What a deploy says on a machine without the locket's key, if a host is new.
pub(crate) const KEYLESS: &str = "is new, which takes the locket's key";

/// How often the owner deploys in half a day.
const DEPLOYS: usize = 3;

/// Draws the two halves of a day from `seed`. It has each of [`FAULTS`] and of [`USES`], and what
/// [`STORIES`] and [`EDITS`] have for each half.
pub(crate) fn drawn(seed: u64) -> [Vec<Step>; 2] {
    let random = &mut StdRng::seed_from_u64(seed ^ 0x6461_7973);
    let (faults, uses) = (dealt(random, &FAULTS), dealt(random, &USES));
    let mut half = |number: usize| {
        let edits = dealt(random, EDITS[number]);
        let mut steps = vec![Step::Deploy(LAPTOP, 60)];
        let mut stories: Vec<Step> = STORIES[number].iter().copied().map(Step::Story).collect();
        stories.shuffle(random);
        steps.append(&mut stories);
        for round in 0..DEPLOYS {
            let now = number * DEPLOYS + round;
            steps.extend_from_slice(share(&faults, now, 2 * DEPLOYS));
            steps.extend_from_slice(share(&edits, round, DEPLOYS));
            let host = any(random, &[LAPTOP, LAPTOP, VM, CLOUD]);
            steps.push(Step::Deploy(host, *any(random, &[0, 1, 5, 30])));
            steps.extend_from_slice(share(&uses, now, 2 * DEPLOYS));
        }
        steps
    };
    [half(0), half(1)]
}

/// Returns a step of each of `kinds`, in an order drawn from `random`.
fn dealt(random: &mut StdRng, kinds: &[Kind]) -> Vec<Step> {
    let mut steps: Vec<Step> = kinds.iter().map(|kind| kind(random)).collect();
    steps.shuffle(random);
    steps
}

/// Returns the share `number` of `steps`, which is parted into `shares`.
fn share(steps: &[Step], number: usize, shares: usize) -> &[Step] {
    &steps[number * steps.len() / shares..(number + 1) * steps.len() / shares]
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

/// Returns one of the hosts.
fn host(random: &mut StdRng) -> &'static str {
    any(random, &HOSTS)
}

/// Returns two hosts that talk to each other.
fn pair(random: &mut StdRng) -> (&'static str, &'static str) {
    let pairs = [(LAPTOP, CLOUD), (LAPTOP, VM), (VM, CLOUD), (CLOUD, SPARE)];
    *any(random, &pairs)
}

/// Draws a power cut of the host `of`.
fn power(random: &mut StdRng, of: &'static str) -> Step {
    let (writes, torn) = (random.random_range(0..6), random.random());
    Step::PowerCut(of, writes, torn, random.random_range(0..40))
}

/// A kind of step, whose particulars are drawn.
type Kind = fn(&mut StdRng) -> Step;

/// What goes wrong in a day, and comes right again.
const FAULTS: [Kind; 20] = [
    |random| Step::Interrupt(random.random_range(0..8000)),
    |random| Step::Restart(host(random)),
    |random| Step::Stop(host(random)),
    |random| Step::Start(host(random)),
    |random| power(random, CLOUD),
    |random| power(random, VM),
    |random| power(random, LAPTOP),
    |random| Step::Lose(host(random)),
    |_| Step::BackUp,
    |_| Step::Restore,
    |random| {
        let (a, b) = pair(random);
        Step::Split(a, b)
    },
    |random| {
        let (a, b) = pair(random);
        Step::Heal(a, b)
    },
    |random| Step::Weather(random.random_range(0..10), random.random_range(0..2000)),
    |random| Step::BreakBuild(host(random)),
    |random| Step::Activations(host(random), false),
    |random| Step::Activations(host(random), true),
    |random| Step::Replay(host(random)),
    |random| Step::Forge(host(random)),
    |_| Step::Vendors(false),
    |_| Step::Vendors(true),
];

/// What the owner edits in each half of a day: what comes in the first goes in the second.
const EDITS: [&[Kind]; 2] = [
    &[
        |random| Step::Edit(Edit::Host(host(random))),
        |_| Step::Edit(Edit::App("notes")),
        |random| Step::Edit(Edit::Diary(Some(*any(random, &[CLOUD, VM])))),
        |_| Step::Edit(Edit::Spare(true)),
        |random| Step::Edit(Edit::Record("mail", Some(random.random()))),
        |_| Step::Edit(Edit::Mail(Some(VM))),
        |_| Step::Edit(Edit::Backups),
        |random| Step::Edit(Edit::Secret(random.random())),
        |_| Step::Edit(Edit::Bob(VM, true)),
    ],
    &[
        |random| Step::Edit(Edit::Host(host(random))),
        |_| Step::Edit(Edit::App(DIARY)),
        |_| Step::Edit(Edit::Diary(None)),
        |_| Step::Edit(Edit::Spare(false)),
        |random| {
            Step::Edit(Edit::Record(
                "mail",
                random.random::<bool>().then(|| random.random()),
            ))
        },
        |random| Step::Edit(Edit::Mail(random.random::<bool>().then_some(CLOUD))),
        |random| Step::Edit(Edit::Secret(random.random())),
        |random| Step::Edit(Edit::Bob(host(random), random.random())),
        |random| Step::Edit(Edit::Undo(random.random_range(1..4))),
    ],
];

/// What is used in a day of what is deployed.
const USES: [Kind; 6] = [
    |random| Step::Write("notes", random.random_range(1..6)),
    |random| Step::Write(DIARY, random.random_range(1..6)),
    |random| Step::Login(ALICE, any(random, &[LAPTOP, VM]), host(random)),
    |random| Step::Login(BOB, any(random, &[LAPTOP, VM]), host(random)),
    |_| Step::BackUp,
    |random| Step::Wait(random.random_range(1..90)),
];

impl Step {
    /// Takes the step.
    ///
    /// # Errors
    ///
    /// Returns the guarantee that a story finds broken.
    pub(crate) async fn take(&self, life: &Life) -> Result<(), Broken> {
        let world = &life.world;
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let known = |host: &str| world.exists(host);
        match self {
            Step::Story((_, story)) => story(life).await?,
            Step::Edit(edit) => {
                let earlier = life.deployed.borrow().clone();
                world.edit(|files| edit.make(files, &earlier)).await;
            }
            Step::Deploy(host, limit) => {
                if world.runs(host) {
                    let ended = life.deploy(host, minutes(*limit)).await;
                    let refused = ended.is_some_and(|it| it.err.contains(KEYLESS));
                    if refused && world.runs(LAPTOP) {
                        drop(life.deploy(LAPTOP, minutes(*limit)).await);
                    }
                }
            }
            Step::Interrupt(after) => {
                if world.runs(LAPTOP) {
                    life.deploy(LAPTOP, Duration::ZERO).await;
                    tokio::time::sleep(Duration::from_millis(*after)).await;
                    life.interrupt(LAPTOP);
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
            Step::Restart(host) => {
                if world.runs(host) {
                    world.restart(host).await;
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
        Ok(())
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
            Edit::Mail(host) => files.ports = host.map(ports::mail).unwrap_or_default(),
            Edit::Backups => files.backups = true,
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
