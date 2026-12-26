use std::sync::{Arc, Mutex};

use proptest::collection::vec;
use proptest::prelude::*;
use schema::test::path;
use schema::trial::Told;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

use super::*;

const LIMIT: Duration = Duration::from_secs(600);

fn asked(serial: u64, system: &str, restarts: bool) -> Asked {
    Asked {
        serial,
        system: path(system),
        restarts,
    }
}

fn trial(stage: Stage) -> Trial {
    Trial {
        asked: asked(1, "new", false),
        from: path("old"),
        stage,
    }
}

#[test]
fn a_switch_goes_on_from_what_is_found() {
    let is = |stage| Act::Write(trial(stage));
    let restarted = || is(Stage::Reverting(interrupted(&path("old"))));
    let after = |seconds| Some(Duration::from_secs(seconds));
    // The stage, the system that runs, whether that was answered, and since when.
    for (stage, runs, answered, since, expected) in [
        (Stage::Begun, "old", false, None, Act::Activate),
        (Stage::Begun, "new", false, None, is(Stage::Waiting)),
        (Stage::Waiting, "new", false, after(599), Act::Wait),
        (
            Stage::Waiting,
            "new",
            true,
            after(599),
            is(Stage::Keeping(None)),
        ),
        (
            Stage::Waiting,
            "new",
            false,
            after(600),
            is(Stage::Reverting(UNCONFIRMED.to_owned())),
        ),
        (Stage::Keeping(None), "new", true, after(1), Act::Keep),
        // The program or the host was stopped.
        (Stage::Activating, "old", false, None, restarted()),
        (Stage::Waiting, "new", false, None, restarted()),
        (Stage::Waiting, "new", true, None, is(Stage::Keeping(None))),
        (Stage::Waiting, "old", true, None, restarted()),
        (Stage::Keeping(None), "old", true, None, restarted()),
        (
            Stage::Reverting(String::new()),
            "new",
            false,
            None,
            Act::Revert(String::new()),
        ),
        // The boot is counted, so whether the system came up is seen by which one runs.
        (Stage::Restarting, "new", false, None, Act::Wait),
        (Stage::Restarting, "old", false, None, restarted()),
    ] {
        let (runs, trial) = (path(runs), trial(stage));
        let seen = Seen {
            runs: &runs,
            boots: &runs,
            asked: Some(&trial.asked),
            answered: answered.then_some(&runs),
            since,
        };
        assert_eq!(
            next(Some(&trial), &seen, LIMIT),
            expected,
            "{trial:?}, {seen:?}"
        );
    }
}

#[test]
fn a_newer_declaration_goes_on_with_a_switch_that_has_not_ended_and_begins_another() {
    let (new, old) = (path("new"), path("old"));
    let trial = trial(Stage::Waiting);
    let next = |asked: &Asked, trial: &Trial| {
        let seen = Seen {
            runs: &new,
            boots: &new,
            asked: Some(asked),
            answered: None,
            since: Some(Duration::ZERO),
        };
        next(Some(trial), &seen, LIMIT)
    };
    let same = asked(2, "new", false);
    let goes_on = Trial {
        asked: same.clone(),
        ..trial.clone()
    };
    assert_eq!(next(&same, &trial), Act::Write(goes_on));
    let other = asked(2, "other", false);
    let mut begins = Trial {
        asked: other.clone(),
        from: old,
        stage: Stage::Begun,
    };
    assert_eq!(next(&other, &trial), Act::Write(begins.clone()));
    // The host restarted: that ends it for the declaration before, and the newer one begins afresh.
    let restarted = Seen {
        runs: &path("old"),
        boots: &path("old"),
        asked: Some(&same),
        answered: None,
        since: None,
    };
    let ends = Trial {
        stage: Stage::Reverting(interrupted(&path("old"))),
        ..trial.clone()
    };
    let next_after = super::next(Some(&trial), &restarted, LIMIT);
    assert_eq!(next_after, Act::Write(ends));
    // Once it has ended, the host goes back to what it kept. The same may be asked for again, as after a boot of the
    // entry before.
    let ended = Trial {
        stage: Stage::Ended(None),
        ..trial
    };
    begins.from = path("new");
    assert_eq!(next(&other, &ended), Act::Write(begins));
    let mut seen = Seen {
        asked: Some(&ended.asked),
        ..restarted
    };
    let again = Trial {
        stage: Stage::Begun,
        from: path("old"),
        ..ended.clone()
    };
    assert_eq!(
        super::next(Some(&ended), &seen, LIMIT),
        Act::Write(again.clone())
    );
    // A person had it boot the system before, and it runs the kept one still.
    let runs = Seen { runs: &new, ..seen };
    let goes_on = Trial {
        from: path("new"),
        ..again
    };
    assert_eq!(super::next(Some(&ended), &runs, LIMIT), Act::Write(goes_on));
    let kept = Seen {
        boots: &new,
        ..runs
    };
    assert_eq!(super::next(Some(&ended), &kept, LIMIT), Act::Rest);
    seen.asked = None;
    assert_eq!(super::next(Some(&ended), &seen, LIMIT), Act::Rest);
}

/// How long after the one before something is asked for.
#[derive(Debug, Clone, Copy)]
enum After {
    Seconds(u64),
    /// While the program looks so many times which system runs, as it does between two steps.
    Looks(u32),
}

/// What befalls a host that switches.
#[derive(Debug, Clone)]
struct Life {
    /// Whether it is a Mac, whose profile is what it boots, or counts its boots.
    mac: bool,
    /// Whether the activation of `new` fails.
    fails: bool,
    /// Whether the boot entry cannot be written at first.
    full: bool,
    /// For how many seconds somebody else activates a system.
    busy: u64,
    /// Whether another host is reached, after so many seconds of a system.
    answers: Option<u64>,
    /// The systems that are asked for, and whether the host restarts into it.
    asks: Vec<(After, &'static str, bool)>,
    /// After how many seconds each program is killed, and whether the host is.
    stops: Vec<(u64, bool)>,
    /// What a person does once the first system is kept.
    hand: Option<Hand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hand {
    /// Switches the host to the system before, as `nixos-rebuild --rollback switch`.
    Switches,
    /// Has the host boot the system before, as `nixos-rebuild --rollback boot`.
    Boots,
    /// Starts the entry of the system before, once.
    Starts,
}

#[derive(Debug)]
struct Machine {
    life: Life,
    runs: StorePath,
    /// The system of the newest boot entry, and of the last that came up.
    boots: StorePath,
    good: StorePath,
    /// Those that were activated whole.
    whole: StorePath,
    full: bool,
    /// Since when it runs the system.
    since: Instant,
    activation: Option<AbortHandle>,
    looks: u32,
    /// Whether nothing else will be asked for.
    asked: bool,
    /// The system to which a person put it back.
    put_back: Option<StorePath>,
    /// Whether the program is killed.
    killed: bool,
}

#[derive(Clone)]
struct Platform {
    machine: Arc<Mutex<Machine>>,
    lock: Arc<tokio::sync::Mutex<()>>,
    restarted: Arc<Notify>,
    looked: Arc<Notify>,
}

/// A process of the program, which ends with it, but on a Mac where the program is killed.
struct Process(Platform, AbortHandle);

impl Drop for Process {
    fn drop(&mut self) {
        if !self.0.with(|machine| machine.killed && machine.life.mac) {
            self.1.abort();
        }
    }
}

impl Platform {
    fn with<T>(&self, act: impl FnOnce(&mut Machine) -> T) -> T {
        act(&mut self.machine.lock().expect("one thread"))
    }

    fn restart(&self) {
        self.with(|machine| {
            if let Some(activation) = machine.activation.take() {
                activation.abort();
            }
            // A boot that nobody confirms goes back to the entry before.
            if machine.life.mac || machine.life.answers.is_some() {
                machine.good = machine.boots.clone();
            }
            machine.boots = machine.good.clone();
            machine.runs = machine.boots.clone();
            if !machine.life.mac {
                machine.whole = machine.runs.clone();
            }
            machine.since = Instant::now();
        });
        self.restarted.notify_waiters();
    }

    /// Does what a person does, once the host has ended a switch and kept the system.
    fn by_hand(&self, trial: Option<&Trial>) {
        self.with(|machine| {
            let kept = trial.is_some_and(|trial| trial.stage == Stage::Ended(None));
            let Some(hand) = machine.life.hand.take_if(|_| kept) else {
                return;
            };
            let old = path("old");
            if hand != Hand::Starts {
                (machine.boots, machine.good) = (old.clone(), old.clone());
            }
            if hand != Hand::Boots {
                (machine.runs, machine.whole) = (old.clone(), old.clone());
                machine.since = Instant::now();
            }
            machine.put_back = Some(old);
        });
    }

    /// Runs `process` once no other does.
    async fn alone(
        &self,
        process: impl Future<Output = Result<(), String>> + Send + 'static,
    ) -> Result<(), String> {
        let lock = Arc::clone(&self.lock).lock_owned().await;
        let process = tokio::spawn(async move {
            let _lock = lock;
            process.await
        });
        let _process = Process(self.clone(), process.abort_handle());
        self.with(|machine| machine.activation = Some(process.abort_handle()));
        process.await.unwrap_or_else(|error| Err(error.to_string()))
    }
}

impl Host for Platform {
    async fn runs(&self) -> io::Result<StorePath> {
        self.with(|machine| machine.looks += 1);
        self.looked.notify_waiters();
        sleep(Duration::from_millis(100)).await;
        Ok(self.with(|machine| machine.runs.clone()))
    }

    async fn named(&self) -> io::Result<StorePath> {
        Ok(self.with(|machine| machine.boots.clone()))
    }

    async fn idle(&self) -> Result<(), String> {
        let busy = self.with(|machine| std::mem::take(&mut machine.life.busy));
        sleep(Duration::from_secs(busy)).await;
        Ok(())
    }

    async fn activate(&self, system: &StorePath) -> Result<(), String> {
        let (platform, system) = (self.clone(), system.clone());
        self.alone(async move {
            platform.with(|machine| {
                machine.whole = path("neither");
                if machine.life.mac {
                    machine.boots = system.clone();
                }
            });
            sleep(Duration::from_secs(20)).await;
            platform.with(|machine| {
                machine.runs = system.clone();
                machine.since = Instant::now();
                if machine.life.fails && system == path("new") {
                    return Err("a unit failed".to_owned());
                }
                machine.whole = system;
                Ok(())
            })
        })
        .await
    }

    async fn keep(&self, system: &StorePath) -> Result<(), String> {
        let (platform, system) = (self.clone(), system.clone());
        self.alone(async move {
            sleep(Duration::from_secs(2)).await;
            platform.with(|machine| {
                if !machine.life.mac && std::mem::take(&mut machine.full) {
                    return Err("no space left on device".to_owned());
                }
                machine.boots = system;
                Ok(())
            })
        })
        .await
    }

    async fn restart(&self) -> Result<(), String> {
        self.restart();
        std::future::pending().await
    }
}

fn life() -> impl Strategy<Value = Life> {
    let flags = (any::<bool>(), any::<bool>(), any::<bool>());
    let stops = vec((0..700_u64, any::<bool>()), 0..4);
    let answers = proptest::option::of(0..900_u64);
    let busy = prop_oneof![Just(0), 0..1500_u64];
    let system = prop_oneof![Just("new"), Just("newer"), Just("old")];
    let after = prop_oneof![
        (0..900_u64).prop_map(After::Seconds),
        (1..20_u32).prop_map(After::Looks),
    ];
    let asks = vec((after, system, any::<bool>()), 0..3);
    let hand = prop_oneof![Just(Hand::Switches), Just(Hand::Boots), Just(Hand::Starts)];
    let hands = (any::<bool>(), proptest::option::of(hand));
    (flags, busy, answers, asks, stops, hands).prop_map(
        |((mac, fails, full), busy, answers, mut asks, stops, (restarts, hand))| {
            asks.insert(0, (After::Seconds(0), "new", restarts));
            let asks = asks.into_iter();
            Life {
                busy,
                mac,
                fails,
                full,
                answers,
                asks: asks
                    .map(|(after, to, it)| (after, to, it && !mac))
                    .collect(),
                stops,
                hand,
            }
        },
    )
}

/// The controllers of the systems: they write what they ask for, one after the other, and that it is answered.
async fn controls(platform: &Platform, folder: &Path) {
    let asks = platform.with(|machine| machine.life.asks.clone());
    let mut asks = (1..).zip(asks).peekable();
    let (mut since, mut looked) = (Instant::now(), 0);
    let mut newest = None;
    loop {
        let looks = platform.with(|machine| machine.looks);
        let due = asks.next_if(|(_, (after, ..))| match *after {
            After::Seconds(after) => since.elapsed() >= Duration::from_secs(after),
            After::Looks(after) => looks >= looked + after,
        });
        if let Some((serial, (_, system, restarts))) = due {
            newest = Some(asked(serial, system, restarts));
            write(folder, ASKED, &newest).expect("it is asked");
            (since, looked) = (Instant::now(), looks);
            platform.with(|machine| machine.asked = asks.peek().is_none());
        }
        let trial: Option<Trial> = read(folder, SWITCH).expect("a switch");
        platform.by_hand(trial.as_ref());
        let (runs, boots, answers) = platform.with(|machine| {
            let answers = machine.life.answers.map(Duration::from_secs);
            let answers = answers.is_some_and(|after| machine.since.elapsed() >= after);
            (machine.runs.clone(), machine.boots.clone(), answers)
        });
        let told = newest
            .as_ref()
            .map(|asked| asked.told(trial.as_ref(), &runs, &boots));
        if answers && told == Some(Told::Answer) {
            write(folder, ANSWERED, &runs).expect("it is answered");
        }
        let _ = timeout(POLL, platform.looked.notified()).await;
    }
}

/// The program, which its host starts again and again, until it has nothing left to do.
async fn runs(platform: &Platform, folder: &Path) {
    let life = platform.with(|machine| machine.life.clone());
    let mut stops = life.stops.into_iter();
    loop {
        let stop = stops.next();
        // Long after what is asked for last, where nobody answers what the host ran already.
        let (after, host) = stop.unwrap_or((10_000, false));
        let program = async {
            loop {
                let left = || platform.with(|machine| (machine.asked, machine.life.hand));
                let before = left();
                run(platform, folder, LIMIT)
                    .await
                    .expect("it reads its files");
                // The controller starts it again.
                sleep(Duration::from_secs(30)).await;
                if stop.is_none() && before.0 && before == left() {
                    return true;
                }
            }
        };
        let mut program = Box::pin(program);
        let ended = tokio::select! {
            ended = &mut program => ended,
            () = platform.restarted.notified() => false,
            () = sleep(Duration::from_secs(after)) => {
                platform.with(|machine| machine.killed = true);
                drop(program);
                platform.with(|machine| machine.killed = false);
                if host {
                    platform.restart();
                }
                stop.is_none()
            }
        };
        if ended {
            return;
        }
    }
}

/// Lives `life`, and returns the host as it is in the end, the switch, and what it kept last.
async fn lived(life: Life) -> (Machine, Trial, StorePath) {
    let folder = tempfile::tempdir().expect("a folder");
    let folder = folder.path();
    let machine = Machine {
        runs: path("old"),
        boots: path("old"),
        good: path("old"),
        whole: path("old"),
        full: life.full,
        since: Instant::now(),
        activation: None,
        looks: 0,
        asked: false,
        put_back: None,
        killed: false,
        life,
    };
    let platform = Platform {
        machine: Arc::new(Mutex::new(machine)),
        lock: Arc::default(),
        restarted: Arc::default(),
        looked: Arc::default(),
    };
    tokio::select! {
        () = runs(&platform, folder) => {}
        () = controls(&platform, folder) => {}
    }
    let trial = read(folder, SWITCH).expect("a switch").expect("it began");
    let kept = std::fs::read_to_string(folder.join(KEPT)).ok();
    let kept = kept.map_or_else(|| path("old"), |kept| kept.parse().expect("a system"));
    let Platform { machine, .. } = platform;
    let machine = Arc::into_inner(machine).expect("nothing else runs");
    (machine.into_inner().expect("one thread"), trial, kept)
}

proptest! {
    #[test]
    fn what_is_asked_for_last_ends_whatever_stops_it_and_only_an_answered_system_is_kept(life in life()) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a runtime");
        let (machine, trial, kept) = runtime.block_on(lived(life));
        let life = &machine.life;
        let (last, &(_, asked, _)) = life.asks.iter().enumerate().next_back().expect("one");
        prop_assert_eq!(trial.asked.serial, last as u64 + 1, "{:?}", &trial);
        prop_assert_eq!(&trial.asked.system, &path(asked), "{:?}", &trial);
        let whole = machine.runs == machine.whole;
        let Stage::Ended(why) = &trial.stage else {
            // It is what the host kept before, and nobody answers.
            prop_assert!(whole, "it is half switched: {:?}", &trial);
            prop_assert!(matches!(trial.stage, Stage::Waiting | Stage::Restarting), "{:?}", &trial);
            prop_assert_eq!(&trial.from, &trial.asked.system);
            prop_assert_eq!(life.answers, None);
            return Ok(());
        };
        if machine.put_back.is_some() && why.as_ref().is_some_and(|why| why.contains("instead")) {
            // It restarted into what a person had it boot.
            prop_assert_eq!(&machine.runs, &machine.boots, "{:?}", &trial);
            return Ok(());
        }
        let kept = match why {
            None => trial.asked.system.clone(),
            // What it kept last, or what a person put it back to since.
            Some(_) => {
                let from = &trial.from;
                prop_assert!([Some(&kept), machine.put_back.as_ref()].contains(&Some(from)));
                from.clone()
            }
        };
        prop_assert_eq!(&machine.runs, &kept, "{:?}", &trial);
        let refused = why.as_ref().is_some_and(|why| why.contains("revert failed"));
        // The system before may fail as it did, which is said.
        prop_assert!(refused || whole, "it is half switched: {:?}", &trial);
        prop_assert!(refused || machine.boots == kept, "it boots {}: {:?}", &machine.boots, &trial);
        match why {
            None => {
                prop_assert!(life.answers.is_some(), "nobody answered: {:?}", &trial);
            }
            Some(_) => {
                let stopped = !life.stops.is_empty() || life.fails || life.full;
                let answered = life.answers.is_some_and(|after| after < 590);
                prop_assert!(stopped || !answered, "it is answered, and goes back: {:?}", &trial);
            }
        }
    }
}
