//! [`Life`]: a world as its owner lives with it. It remembers what the guarantees need: what each
//! host may run, what the apps acknowledged, what happened and when.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::command::Ran;
use crate::files::{CLOUD, Files, Host, LAPTOP, SPARE, VM};
use crate::notes::Book;
use crate::world::{Over, World};

/// How long a deploy, and everything that follows from it, may take.
pub(crate) const LONG: Duration = Duration::from_secs(60 * 60);

/// How often [`Life::watch`] looks.
const LOOKS: Duration = Duration::from_millis(50);

/// The number of lines of the components that a failure shows.
const WROTE: usize = 40;

/// The revisions that a host may run.
#[derive(Debug, Default)]
struct May {
    /// Now: the one that it last kept as declared, and each declared to it since.
    run: BTreeSet<Option<u32>>,
    /// After its next boot too: each that it ran before, until a boot of the one that it keeps is
    /// confirmed.
    boot: BTreeSet<Option<u32>>,
    /// How often it had booted when it was last seen.
    boots: u32,
    /// How many disks it had lost then. On a new one it may run whatever its image has.
    lost: usize,
}

/// Returns whether the days are told as they are lived.
pub(crate) fn telling() -> bool {
    std::env::var_os("LOCKET_TELL").is_some()
}

/// Prints `line` past the test harness, which holds back what a test prints until it ends.
pub(crate) fn told(line: &str) {
    drop(writeln!(std::io::stderr(), "{line}"));
}

/// A world and what its owner remembers of it.
pub(crate) struct Life {
    /// The world.
    pub(crate) world: Rc<World>,
    /// The notes written to each app.
    pub(crate) books: RefCell<BTreeMap<String, Book>>,
    /// The files as each deploy found them, in order.
    pub(crate) deployed: RefCell<Vec<Files>>,
    /// The revisions that each host may run.
    may_run: RefCell<BTreeMap<String, May>>,
    /// What was last seen of each host.
    last: RefCell<BTreeMap<String, String>>,
    /// The first thing that was seen and may not be.
    seen_wrong: Rc<RefCell<Option<String>>>,
    /// The deploys that have not ended, by the host that each is typed at.
    deploying: RefCell<BTreeMap<String, JoinHandle<Ran>>>,
    /// A copy of the database, and the notes that were acknowledged before it was begun.
    backup: RefCell<Option<(PathBuf, BTreeMap<String, usize>)>>,
    /// The number of the next note.
    notes: Cell<u32>,
    began: Instant,
    told: RefCell<Vec<String>>,
    /// Each thing that has been reached since [`Life::watch`], with when it first was.
    reached: Rc<RefCell<BTreeMap<String, Duration>>>,
}

impl Life {
    /// Begins a life in the world of `seed`, with `files` written and not deployed, whose hosts reach
    /// each other `over` a network, and are of the release of locket `before`, if it is given.
    pub(crate) async fn new(seed: u64, files: Files, over: Over, before: Option<&Path>) -> Life {
        let world = Rc::new(World::new(seed, files, over, before).await);
        // The machines that are installed begin with the files.
        let deployed = RefCell::new(vec![world.files()]);
        Life {
            world,
            books: RefCell::default(),
            deployed,
            may_run: RefCell::default(),
            last: RefCell::default(),
            seen_wrong: Rc::default(),
            deploying: RefCell::default(),
            backup: RefCell::default(),
            notes: Cell::default(),
            began: Instant::now(),
            told: RefCell::default(),
            reached: Rc::default(),
        }
    }

    /// Watches from now on when each thing is reached.
    pub(crate) fn watch(&self) {
        let (world, reached) = (Rc::clone(&self.world), Rc::clone(&self.reached));
        tokio::task::spawn_local(async move {
            loop {
                let now = world.began.elapsed();
                for what in world.reached() {
                    reached.borrow_mut().entry(what).or_insert(now);
                }
                tokio::time::sleep(LOOKS).await;
            }
        });
    }

    /// Tells what has been reached since `since`, in order, each with the time from then on: what was
    /// seen of the hosts and vendors, and what they told the database.
    pub(crate) async fn tell_since(&self, since: Instant) {
        let since = since - self.world.began;
        let mut lines = self.world.events().await;
        let reached = self.reached.borrow().clone().into_iter();
        lines.extend(reached.map(|(what, when)| (when, format!("* {what}"))));
        lines.retain(|(when, _)| *when >= since);
        lines.sort();
        for (when, what) in lines {
            let passed = (when - since).as_secs_f64();
            self.say(format!("    {passed:8.2} s  {what}"));
        }
    }

    /// Tells what happens now.
    pub(crate) fn tell(&self, what: impl AsRef<str>) {
        let passed = self.began.elapsed().as_secs();
        let (hours, minutes, seconds) = (passed / 3600, passed / 60 % 60, passed % 60);
        self.say(format!(
            "{hours:02}:{minutes:02}:{seconds:02}  {}",
            what.as_ref()
        ));
    }

    /// Remembers `line`, and prints it at once if the day is told, so that a day that never ends is.
    fn say(&self, line: String) {
        if telling() {
            told(&line);
        }
        self.told.borrow_mut().push(line);
    }

    /// Returns what happened, a line each, then [`Life::at_last`].
    pub(crate) fn told(&self) -> String {
        format!("{}\n\n{}", self.told.borrow().join("\n"), self.at_last())
    }

    /// Returns what each host was last seen to be, and the last lines that the components wrote.
    pub(crate) fn at_last(&self) -> String {
        let mut wrote = self.world.log();
        wrote.dedup();
        let lines = wrote.len();
        let last = wrote.split_off(lines.saturating_sub(WROTE));
        let mut told = "each host at last:".to_owned();
        for (host, seen) in &*self.last.borrow() {
            told.push_str(&format!("\n{host}: {seen}"));
        }
        let last = last.join("\n");
        format!("{told}\n\nthe components wrote {lines} lines, the last of which are:\n{last}")
    }

    /// Looks at each host, and remembers what it may run.
    fn look(&self) {
        let hosts: Vec<String> = self.world.followed().into_keys().collect();
        for host in hosts {
            let Some(seen) = self.world.seen(&host) else {
                self.last.borrow_mut().insert(host, "off".to_owned());
                continue;
            };
            let last = format!(
                "follows {:?}, runs {:?}, booted {} times",
                seen.serial(),
                seen.runs,
                seen.boots
            );
            self.last.borrow_mut().insert(host.clone(), last);
            let mut may = self.may_run.borrow_mut();
            let may = may.entry(host.clone()).or_default();
            if may.run.is_empty() || seen.lost != may.lost {
                *may = May {
                    run: BTreeSet::from([seen.runs]),
                    lost: seen.lost,
                    ..May::default()
                };
            }
            if seen.boots != may.boots {
                may.run.extend(&may.boot);
                may.boots = seen.boots;
            }
            let declared = seen.declared(&host).map(|host| host.revision);
            if declared.is_some() {
                may.run.insert(declared);
            }
            if !may.run.contains(&seen.runs) {
                let wrong = format!("`{host}` is {seen:?}, and may run {:?}", may.run);
                self.seen_wrong.borrow_mut().get_or_insert(wrong);
            }
            if seen.runs == declared && seen.keeps == declared {
                may.boot.append(&mut may.run);
                may.run.insert(seen.runs);
                if seen.settled {
                    may.boot.clear();
                }
            }
        }
    }

    /// Returns the first thing seen that no host may do.
    pub(crate) fn seen_wrong(&self) -> Option<String> {
        self.look();
        self.seen_wrong.borrow().clone()
    }

    /// Lets `time` pass.
    pub(crate) async fn pass(&self, time: Duration) {
        self.until(time, async || None::<()>).await;
    }

    /// Lets time pass until `holds` returns a value, and returns it, or `None` once `limit` has
    /// passed.
    pub(crate) async fn until<T>(
        &self,
        limit: Duration,
        mut holds: impl AsyncFnMut() -> Option<T>,
    ) -> Option<T> {
        let deadline = Instant::now() + limit;
        loop {
            self.look();
            if let Some(value) = holds().await {
                return Some(value);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Begins to deploy the files from `host`, once the last deploy from it has ended, and waits for
    /// it for `limit`. Returns how it ended, if it has. A deploy from another host goes on.
    pub(crate) async fn deploy(&self, host: &str, limit: Duration) -> Option<Ran> {
        self.settled(host).await;
        let evaluations = self.world.evaluations();
        let (world, from) = (Rc::clone(&self.world), host.to_owned());
        let files = self.world.files();
        self.deployed.borrow_mut().push(files.clone());
        self.tell(format!("a deploy begins on {host}"));
        let (reached, wrong) = (Rc::clone(&self.reached), Rc::clone(&self.seen_wrong));
        let number = self.deployed.borrow().len() - 1;
        let deploying = tokio::task::spawn_local(async move {
            let ran = world.command.deploy(&from).await;
            let ended = format!("deploy {number} ends with {}", ran.code);
            reached.borrow_mut().insert(ended, world.began.elapsed());
            // It ends with 0 once every host runs the files.
            let lags = |(host, declared): &(&String, &Host)| {
                let runs = world.seen(host).map(|seen| seen.runs);
                runs.is_some_and(|runs| runs != Some(declared.revision))
            };
            if let Some(lags) = files.hosts.iter().find(lags).filter(|_| ran.code == 0) {
                let lags = format!("the deploy from `{from}` ends before {lags:?} runs");
                wrong.borrow_mut().get_or_insert(lags);
            }
            ran
        });
        self.deploying
            .borrow_mut()
            .insert(host.to_owned(), deploying);
        let read = async || {
            let ended = (self.deploying.borrow().get(host)).is_none_or(JoinHandle::is_finished);
            (ended || self.world.evaluations() > evaluations).then_some(())
        };
        self.until(LONG, read)
            .await
            .expect("the deploy reads the files");
        self.ended(host, limit).await
    }

    /// Ends the deploy from `host`, as whoever closes its terminal does. Returns whether it ran.
    pub(crate) fn interrupt(&self, host: &str) -> bool {
        let deploying = self.deploying.borrow_mut().remove(host);
        let ran = deploying.is_some_and(|deploying| {
            let ran = !deploying.is_finished();
            deploying.abort();
            ran
        });
        self.tell(format!("the deploy from {host} is interrupted"));
        ran
    }

    /// Waits for the deploy from `host` for `limit`. Returns how it ended, if it has.
    pub(crate) async fn ended(&self, host: &str, limit: Duration) -> Option<Ran> {
        let ended = async || {
            let deploying = self.deploying.borrow();
            deploying.get(host)?.is_finished().then_some(())
        };
        self.until(limit, ended).await?;
        let deploying = self.deploying.borrow_mut().remove(host)?;
        let ended = deploying
            .await
            .unwrap_or_else(|error| match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(error) => panic!("the deploy does not end: {error}"),
            });
        let why = match ended.code {
            0 => String::new(),
            _ => format!(": {}", ended.err.trim().replace('\n', " / ")),
        };
        self.tell(format!(
            "the deploy from {host} ends with {}{why}",
            ended.code
        ));
        let warned = ended
            .out
            .lines()
            .filter(|line| line.starts_with("warning: "));
        warned.for_each(|line| self.tell(format!("  {line}")));
        Some(ended)
    }

    /// Waits until no deploy runs.
    pub(crate) async fn settle(&self) {
        let hosts: Vec<String> = self.deploying.borrow().keys().cloned().collect();
        for host in hosts {
            self.settled(&host).await;
        }
    }

    /// Waits until no deploy from `host` runs.
    ///
    /// # Panics
    ///
    /// Panics if the one that runs does not end.
    async fn settled(&self, host: &str) {
        if self.deploying.borrow().contains_key(host) {
            let ended = self.ended(host, 2 * LONG).await;
            assert!(
                ended.is_some(),
                "the deploy from `{host}` does not end in two hours"
            );
        }
    }

    /// Writes a note to `app`. Returns whether the app acknowledged it.
    pub(crate) async fn note(&self, app: &str) -> bool {
        let number = self.notes.replace(self.notes.get() + 1);
        let note = format!("note-{number}");
        self.book(app, |book| book.tried.insert(note.clone()));
        let position = self.world.note(app, &note).await;
        if let Some(position) = position {
            self.book(app, |book| book.acknowledged.push((position, note)));
        }
        position.is_some()
    }

    /// Reads or writes what is remembered of the notes of `app`.
    pub(crate) fn book<T>(&self, app: &str, with: impl FnOnce(&mut Book) -> T) -> T {
        with(self.books.borrow_mut().entry(app.to_owned()).or_default())
    }

    /// Backs the database up.
    pub(crate) async fn back_up(&self) {
        let books = self.books.borrow().clone().into_iter();
        let books = books.map(|(app, book)| (app, book.acknowledged.len()));
        let books = books.collect();
        let copy = self.world.back_up().await;
        *self.backup.borrow_mut() = Some((copy, books));
    }

    /// Takes the disk of the database's host, and restores the last backup, if there is one.
    /// Returns whether there was.
    pub(crate) async fn restore(&self) -> bool {
        let Some((copy, kept)) = self.backup.borrow().clone() else {
            return false;
        };
        self.world.restore(&copy).await;
        for (app, book) in &mut *self.books.borrow_mut() {
            let kept = kept.get(app).copied().unwrap_or_default();
            let lost = book.acknowledged.iter().skip(kept);
            book.lost.extend(lost.map(|(position, _)| *position));
        }
        true
    }

    /// Takes the disk of `host`, whose machine then starts from its image. With that of the database's
    /// host, every note so far is lost.
    pub(crate) async fn lose(&self, host: &str) {
        self.world.lose(host).await;
        if host == CLOUD {
            for book in self.books.borrow_mut().values_mut() {
                let lost = book.acknowledged.iter().map(|(position, _)| *position);
                book.lost.extend(lost);
            }
        }
    }

    /// Takes the disk of `host`, whose machine then starts from its image, with nobody yet to tell it
    /// what to be.
    pub(crate) async fn blank(&self, host: &str) {
        self.world.blank(host).await;
    }

    /// Returns all that happened, was written and was logged.
    pub(crate) async fn everything(&self) -> String {
        let logged = self.world.command.log(LAPTOP).await;
        let wrote = self.world.log().join("\n");
        format!("{}\n{wrote}\n{}\n{}", self.told(), logged.out, logged.err)
    }

    /// Takes the disk of every host but the guests' at once. A person installs their own machines again.
    pub(crate) async fn begin_again(&self) {
        let hosts = [SPARE, LAPTOP, VM, CLOUD];
        for host in hosts {
            self.world.stop(host).await;
        }
        for host in [LAPTOP, VM, CLOUD] {
            self.lose(host).await;
        }
    }
}
