//! Random days: what an owner does and what goes wrong, a sequence of steps drawn from a seed. After
//! each, what holds at any moment is checked; once nothing fails any more, what holds in the end.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::num::NonZero;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::rc::Rc;
use std::thread;

use tokio::task::LocalSet;

use crate::files::{CLOUD, Files, LAPTOP, VM};
use crate::guarantees::{Broken, as_shown, at_any_moment, in_the_end, once_mended, the_first_two};
use crate::life::{LONG, Life, telling, told};
use crate::ports;
use crate::steps::{self, Step};
use crate::world::Over;

#[test]
fn whatever_happens_every_guarantee_holds() {
    with_each_seed(|seed| {
        let drawn = steps::drawn(seed);
        day(seed, &drawn).map_err(|failure| match std::env::var_os("LOCKET_SHRINK") {
            Some(_) => shrunk(seed, drawn, failure),
            None => failure,
        })
    });
}

#[test]
fn a_deploy_a_restart_and_a_split_lose_nothing() {
    let live = |seed| {
        let ended = RefCell::default();
        lived(seed, Files::default(), Over::Memory, None, async |life| {
            for (number, step) in steps::short(seed).iter().enumerate() {
                life.tell(format!("{}. {step}", number + 1));
                step.take(life).await?;
            }
            life.settle().await;
            life.tell("the owner deploys again");
            drop(life.deploy(LAPTOP, LONG).await);
            *ended.borrow_mut() = (life.everything().await, life.world.written().await);
            the_first_two(life).await
        })?;
        Ok::<_, String>(ended.into_inner())
    };
    with_each_seed(|seed| {
        let ended = live(seed)?;
        // The first seed is lived twice, to see that a seed is all that decides what happens, and what is written:
        // also a length decides which of two hosts is first.
        if seeds().first() != Some(&seed) {
            return Ok(());
        }
        let ((told, written), (again, rewritten)) = (ended, live(seed)?);
        let mut lines = told.lines().zip(again.lines());
        if let Some(differs) = lines.find(|(before, now)| before != now) {
            return Err(format!(
                "seed {seed} is lived twice, and differs: {differs:#?}"
            ));
        }
        let names = written.keys().chain(rewritten.keys());
        let differ: BTreeSet<_> = names
            .filter(|name| written.get(*name) != rewritten.get(*name))
            .collect();
        match differ.is_empty() && told == again {
            true => Ok(()),
            false => Err(format!(
                "seed {seed} is lived twice, and writes something else: {differ:#?}"
            )),
        }
    });
}

/// Lives the two halves of a day in the world of `seed`. After each, everything works again, and the
/// files are deployed. Returns what happened, if a guarantee was broken.
fn day(seed: u64, halves: &[Vec<Step>; 2]) -> Result<(), String> {
    let files = Files {
        abroad: seed.is_multiple_of(2),
        ..Files::default()
    };
    lived(seed, files, Over::Memory, None, async |life| {
        for host in [VM, CLOUD] {
            ports::serve(life, host);
        }
        for (number, steps) in halves.iter().enumerate() {
            if number == 1 && seed.is_multiple_of(3) {
                begin_again(life).await?;
            }
            for (number, step) in steps.iter().enumerate() {
                life.tell(format!("{}. {step}", number + 1));
                step.take(life).await?;
                at_any_moment(life).await?;
            }
            life.tell("everything works again");
            steps::mend(life).await;
            life.settle().await;
            once_mended(life).await?;
            as_shown(life).await?;
            in_the_end(life).await?;
        }
        Ok(())
    })
}

/// Installs every host again, from files that lack a record, which must stay until somebody has deployed
/// them.
async fn begin_again(life: &Life) -> Result<(), Broken> {
    let outside = || {
        let made = life.world.made();
        (made.records, made.machines, made.writes)
    };
    life.tell("every host is installed again");
    let before = outside();
    life.world.edit(|files| files.records.clear()).await;
    life.begin_again().await;
    life.pass(LONG).await;
    match outside() == before {
        true => Ok(()),
        false => Err(Broken {
            guarantee: "first_files_change_nothing_outside_the_hosts",
            why: format!("{before:?} became {:?}", outside()),
        }),
    }
}

/// Returns the failure of a day in the world of `seed` that breaks a guarantee, as `halves` do in
/// `failure`, and still does with no one of their steps taken out.
fn shrunk(seed: u64, mut halves: [Vec<Step>; 2], mut failure: String) -> String {
    for half in [1, 0] {
        for index in (0..halves[half].len()).rev() {
            let mut fewer = halves.clone();
            fewer[half].remove(index);
            if let Err(shorter) = day(seed, &fewer) {
                (halves, failure) = (fewer, shorter);
            }
        }
    }
    failure
}

/// Returns the seeds in `LOCKET_SEEDS`, such as `7,8` or `1..200`, or a few.
pub(crate) fn seeds() -> Vec<u64> {
    let Ok(seeds) = std::env::var("LOCKET_SEEDS") else {
        return vec![1, 2, 3];
    };
    let number = |text: &str| -> u64 { text.trim().parse().expect("a seed is a number") };
    match seeds.split_once("..") {
        Some((from, to)) => (number(from)..=number(to)).collect(),
        None => seeds.split(',').map(number).collect(),
    }
}

/// Lives `story` with `files` in a new world for each seed, and panics with what happened if a
/// guarantee is broken.
pub(crate) fn live(files: Files, story: impl AsyncFn(&Life) -> Result<(), Broken> + Sync) {
    with_each_seed(|seed| lived(seed, files.clone(), Over::Memory, None, &story));
}

/// Runs `lives` with each seed, on a thread of its own and as many at once as there are processors, and
/// panics with every failure. Days that are told are lived one after the other.
pub(crate) fn with_each_seed(lives: impl Fn(u64) -> Result<(), String> + Sync) {
    let at_once = match telling() {
        true => 1,
        false => thread::available_parallelism().map_or(1, NonZero::get),
    };
    let (all, lives) = (seeds(), &lives);
    let failed = all.chunks(at_once).flat_map(|seeds| {
        thread::scope(|scope| {
            let days = seeds.iter();
            let days = days.map(|&seed| (seed, scope.spawn(move || lives(seed))));
            let days: Vec<_> = days.collect();
            let failed = days.into_iter().filter_map(|(seed, day)| {
                let lived = day.join().expect("a day catches its panic");
                Some((seed.to_string(), lived.err()?))
            });
            failed.collect::<Vec<_>>()
        })
    });
    let (seeds, failures): (Vec<_>, Vec<_>) = failed.unzip();
    assert!(
        seeds.is_empty(),
        "{}\n\nLOCKET_SEEDS={} runs it again, and LOCKET_SHRINK=1 shortens a random day",
        failures.join("\n\n"),
        seeds.join(",")
    );
}

/// Lives `story` with `files` in the world of `seed`, whose hosts reach each other `over` a
/// network: on the paused clock, or over iroh in real time. The machines' images have the release
/// of locket whose components `before` is, if it is given. Returns what happened, if it went wrong.
pub(crate) fn lived(
    seed: u64,
    files: Files,
    over: Over,
    before: Option<&Path>,
    story: impl AsyncFn(&Life) -> Result<(), Broken>,
) -> Result<(), String> {
    let kept: Rc<RefCell<Option<Rc<Life>>>> = Rc::default();
    let run = async {
        let life = Rc::new(Life::new(seed, files, over, before).await);
        *kept.borrow_mut() = Some(Rc::clone(&life));
        story(&life).await
    };
    if telling() {
        told(&format!("seed {seed}:"));
    }
    let tasks = LocalSet::new();
    let run = tasks.run_until(run);
    let run = AssertUnwindSafe(|| match over {
        Over::Memory => simulation::run(seed, run),
        Over::Iroh => {
            let mut runtime = tokio::runtime::Builder::new_multi_thread();
            Ok(runtime.enable_all().build()?.block_on(run))
        }
    });
    let ended = std::panic::catch_unwind(run);
    let life = kept.borrow();
    if let Some(life) = life.as_ref().filter(|_| telling()) {
        told(&format!("\n{}\n", life.at_last()));
    }
    let what = life.as_ref().map(|life| life.told()).unwrap_or_default();
    let why = match ended {
        Ok(ended) => match ended.expect("a runtime") {
            Ok(()) => return Ok(()),
            Err(Broken { guarantee, why }) => {
                format!("{}:\n  {why}", guarantee.replace('_', " "))
            }
        },
        Err(panic) => {
            let said = panic.downcast_ref::<String>().cloned();
            let said = said.or_else(|| panic.downcast_ref::<&str>().map(|said| (*said).to_owned()));
            said.unwrap_or_else(|| "a panic".to_owned())
        }
    };
    Err(format!(
        "seed {seed} breaks a guarantee: {why}\n\nwhat happened:\n{what}"
    ))
}
