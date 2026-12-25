use std::cell::RefCell;
use std::sync::Mutex;

use proptest::collection::vec;
use proptest::prelude::*;
use schema::test::path;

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
            Act::Revert,
        ),
        // The boot is counted, so whether the system came up is seen by which one runs.
        (Stage::Restarting, "new", false, None, Act::Wait),
        (Stage::Restarting, "old", false, None, restarted()),
    ] {
        let (runs, trial) = (path(runs), trial(stage));
        let seen = Seen {
            runs: &runs,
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
    assert_eq!(super::next(Some(&ended), &seen, LIMIT), Act::Write(again));
    seen.asked = None;
    assert_eq!(super::next(Some(&ended), &seen, LIMIT), Act::Rest);
}

/// What befalls a host that switches.
#[derive(Debug, Clone)]
struct Life {
    /// Whether it is a Mac, whose profile is what it boots, or counts its boots.
    mac: bool,
    restarts: bool,
    fails: bool,
    /// Whether the boot entry cannot be written at first.
    full: bool,
    /// For how many seconds somebody else activates a system.
    busy: u64,
    /// Whether the system's `locketd` reaches another host, after so many seconds.
    answers: Option<u64>,
    /// After how many seconds each program is stopped, and whether the host is.
    stops: Vec<(u64, bool)>,
}

#[derive(Debug)]
struct Machine {
    life: Life,
    runs: StorePath,
    boots: StorePath,
    /// Those that were activated whole.
    whole: StorePath,
    full: bool,
    /// Since when it runs `new`.
    since: Option<Instant>,
}

struct Platform(Mutex<Machine>);

impl Platform {
    fn with<T>(&self, act: impl FnOnce(&mut Machine) -> T) -> T {
        act(&mut self.0.lock().expect("one thread"))
    }

    fn restarted(&self) {
        self.with(|machine| {
            machine.runs = machine.boots.clone();
            if !machine.life.mac {
                machine.whole = machine.runs.clone();
            }
            // A boot that nobody confirms goes back to the entry before.
            if !machine.life.mac && machine.life.answers.is_none() {
                machine.runs = path("old");
                machine.whole = path("old");
            }
            machine.since = (machine.runs == path("new")).then(Instant::now);
        });
    }
}

impl Host for Platform {
    async fn runs(&self) -> io::Result<StorePath> {
        Ok(self.with(|machine| machine.runs.clone()))
    }

    async fn named(&self) -> io::Result<StorePath> {
        Ok(self.with(|machine| machine.boots.clone()))
    }

    async fn idle(&self) -> Result<(), String> {
        sleep(Duration::from_secs(self.with(|machine| machine.life.busy))).await;
        Ok(())
    }

    async fn activate(&self, system: &StorePath) -> Result<(), String> {
        let new = *system == path("new");
        self.with(|machine| {
            machine.whole = path("neither");
            if machine.life.mac {
                machine.boots = system.clone();
            }
        });
        sleep(Duration::from_secs(20)).await;
        self.with(|machine| {
            machine.runs = system.clone();
            machine.since = new.then(Instant::now);
            if new && machine.life.fails {
                return Err("a unit failed".to_owned());
            }
            machine.whole = system.clone();
            Ok(())
        })
    }

    async fn keep(&self, system: &StorePath) -> Result<(), String> {
        sleep(Duration::from_secs(2)).await;
        self.with(|machine| {
            if !machine.life.mac {
                if std::mem::take(&mut machine.full) {
                    return Err("no space left on device".to_owned());
                }
                machine.boots = system.clone();
            }
            Ok(())
        })
    }

    async fn restart(&self) -> Result<(), String> {
        self.restarted();
        std::future::pending().await
    }
}

fn life() -> impl Strategy<Value = Life> {
    let flags = (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>());
    let stops = vec((0..700_u64, any::<bool>()), 0..4);
    let answers = proptest::option::of(0..900_u64);
    let busy = prop_oneof![Just(0), 0..1500_u64];
    (flags, busy, answers, stops).prop_map(
        |((mac, restarts, fails, full), busy, answers, stops)| Life {
            busy,
            mac,
            restarts: restarts && !mac,
            fails,
            full,
            answers,
            stops,
        },
    )
}

/// Lives `life`, and returns the host and the switch as they are in the end.
async fn lived(life: Life) -> (Machine, Trial) {
    let folder = tempfile::tempdir().expect("a folder");
    let folder = folder.path();
    write(folder, ASKED, &asked(1, "new", life.restarts)).expect("it is asked");
    let machine = Machine {
        runs: path("old"),
        boots: path("old"),
        whole: path("old"),
        full: life.full,
        since: None,
        life: life.clone(),
    };
    let platform = Platform(Mutex::new(machine));
    let answering = async {
        loop {
            sleep(Duration::from_millis(500)).await;
            let answered = platform.with(|machine| {
                let since = machine.since.zip(machine.life.answers);
                since.is_some_and(|(since, after)| since.elapsed().as_secs() >= after)
            });
            let trial: Option<Trial> = read(folder, TRIAL).expect("a trial");
            let waits = trial
                .is_some_and(|trial| matches!(trial.stage, Stage::Waiting | Stage::Restarting));
            if answered && waits {
                write(folder, ANSWERED, &path("new")).expect("it is answered");
            }
        }
    };
    let ended = RefCell::new(false);
    let trying = async {
        for (seconds, host) in &life.stops {
            let stop = Duration::from_secs(*seconds);
            if timeout(stop, run(&platform, folder, LIMIT)).await.is_ok() {
                break;
            }
            if *host {
                platform.restarted();
            }
        }
        let ends = Duration::from_secs(3600);
        while timeout(ends, run(&platform, folder, LIMIT)).await.is_err() {}
        *ended.borrow_mut() = true;
    };
    tokio::select! {
        () = trying => {}
        () = answering => {}
    }
    let trial = read(folder, TRIAL).expect("a trial").expect("it began");
    let machine = platform.0.into_inner().expect("one thread");
    (machine, trial)
}

proptest! {
    #[test]
    fn a_switch_ends_whatever_stops_it_and_only_an_answered_system_is_kept(life in life()) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a runtime");
        let (machine, trial) = runtime.block_on(lived(life));
        let Stage::Ended(why) = &trial.stage else {
            return Err(TestCaseError::fail(format!("it does not end: {trial:?}")));
        };
        let kept = if why.is_none() { path("new") } else { path("old") };
        prop_assert_eq!(&machine.runs, &kept, "{:?}", &trial);
        prop_assert_eq!(&machine.whole, &kept, "it is half switched: {:?}", &trial);
        prop_assert!(why.is_some() || machine.life.answers.is_some(), "nobody answered: {:?}", &trial);
        let stopped = !machine.life.stops.is_empty() || machine.life.fails || machine.life.full;
        let answered = machine.life.answers.is_some_and(|after| after < 500);
        prop_assert!(why.is_none() || stopped || !answered, "it is answered, and goes back: {:?}", &trial);
        prop_assert!(why.is_some() || !machine.life.fails || machine.life.restarts, "{:?}", &trial);
        let refused = why.as_ref().is_some_and(|why| why.contains("revert failed"));
        prop_assert!(refused || machine.boots == kept, "it boots {}: {:?}", &machine.boots, &trial);
    }
}
