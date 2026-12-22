//! [`Member`]: an instance whose host the declaration makes the database's primary or one of its
//! followers, over the host's store; and [`supervise`], which starts and stops it as declarations
//! are applied. What each role does is in `primary` and `follower`; what both do, here: apply the
//! topics' retention, and delete the bodies the store no longer holds.

use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::BackoffBuilder as _;
use kernel::Handle;
use parking_lot::Mutex;
use schema::Name;
use schema::Transient as _;
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::bodies::{Bodies, Place};
use crate::client::WAITS;
use crate::error::{Error, Result, Unanswered};
use crate::store::{Epoch, Store};
use crate::{Shared, since_epoch};

/// How often a member applies the topics' retention.
const RETAIN: Duration = Duration::from_secs(60);

/// How often a member deletes the bodies its store no longer holds.
const HOURLY: Duration = Duration::from_secs(60 * 60);

/// What the declaration makes a host of the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// The host with the role `database`: it appends every event, and serves every operation.
    Primary,
    /// A host with the role `replica`: it stores each event and body of the primary.
    Follower,
}

impl Role {
    /// Returns what `declaration` makes `host` of the database, or `None` if it makes it neither
    /// the primary nor a follower.
    pub(crate) fn of(declaration: &Declaration, host: Option<&Name>) -> Option<Role> {
        let host = host?;
        if declaration.database == *host {
            Some(Role::Primary)
        } else if declaration.replicas.contains(host) {
            Some(Role::Follower)
        } else {
            None
        }
    }
}

/// Starts and stops the member of the instance `shared` as the declarations it applies make its
/// host the primary, a follower, or neither, and replaces a follower once a declaration names
/// another primary, and a member whose store takes no further write ([`Member::poisoned`]) with
/// one over the store opened again. Returns once the instance is dropped.
pub(crate) async fn supervise(shared: Weak<Shared>) {
    let Some(mut declarations) = shared.upgrade().map(|shared| shared.declarations()) else {
        return;
    };
    let mut store: Option<Arc<Store>> = None;
    let mut waits = WAITS.build();
    loop {
        let declaration = declarations.borrow_and_update().clone();
        let Some(instance) = shared.upgrade() else {
            return;
        };
        let wanted = declaration.as_deref().and_then(|declaration| {
            let role = Role::of(declaration, instance.host.as_ref())?;
            let primary = declaration.database.clone();
            Some((role, primary, Epoch(declaration.serial)))
        });
        let mut retry = None;
        let running = instance.member();
        let poisoned = |member: &Arc<Member>| member.poisoned.is_cancelled();
        if running.as_ref().is_some_and(poisoned) {
            store = None;
        }
        let current = (running.as_ref()).filter(|member| !poisoned(member));
        let current = current.map(|member| (member.role, &member.primary));
        if current != wanted.as_ref().map(|(role, primary, _)| (*role, primary)) {
            if let Some(member) = running {
                instance.member.send_replace(None);
                member.shutdown();
                instance.state.send_replace(State::Running);
            }
            if let Some((role, primary, epoch)) = wanted {
                match Member::start(&instance, role, primary, epoch, &mut store).await {
                    Ok(member) => {
                        instance.member.send_replace(Some(member));
                        waits = WAITS.build();
                    }
                    Err(error) => {
                        tracing::warn!("failed to start the database's {role:?}: {error}");
                        let report = schema::Report::new(&error).to_string();
                        instance
                            .state
                            .send_replace(State::Restarting(Ended::State(report)));
                        retry = if error.is_transient() {
                            waits.next()
                        } else {
                            None
                        };
                    }
                }
            }
        }
        let poisoned = instance.member().map(|member| member.poisoned.clone());
        drop(instance);
        let poisoned = async {
            match poisoned {
                Some(poisoned) => poisoned.cancelled_owned().await,
                None => std::future::pending().await,
            }
        };
        let retried = async {
            match retry {
                Some(wait) => tokio::time::sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
            () = retried => {}
            () = poisoned => {}
        }
    }
}

/// An instance's member of the database: the primary or a follower.
pub(crate) struct Member {
    pub(crate) role: Role,
    /// The primary: the member's own host, or the host a follower follows.
    pub(crate) primary: Name,
    /// The serial of the declaration that started the member: as the primary, the epoch it
    /// appends under.
    pub(crate) epoch: Epoch,
    pub(crate) host: Name,
    pub(crate) kernel: Handle,
    pub(crate) declarations: watch::Receiver<Option<Arc<Declaration>>>,
    pub(crate) store: Arc<Store>,
    pub(crate) bodies: Arc<Bodies>,
    tasks: Mutex<Vec<AbortOnDropHandle<()>>>,
    /// Cancelled when the member stops, which ends the streams it serves.
    pub(crate) stopped: CancellationToken,
    /// Cancelled once the store takes no further write until it is opened again
    /// ([`Failed::is_poisoned`](crate::error::Failed::is_poisoned)).
    poisoned: CancellationToken,
    /// Locked by each write of the store ([`Member::write`]) and by [`Member::shutdown`], so no
    /// write runs once the member has stopped.
    writing: Mutex<()>,
}

impl std::fmt::Debug for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Member")
            .field("role", &self.role)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// Returns `error`, the store's failure to open, as the database unavailable until the store
/// opens where its files failed
/// ([`Failed::is_files`](crate::error::Failed::is_files)): a directory that cannot be created or
/// opened, as on a disk a person repairs, or a store another opening locks, is attempted again. A
/// damaged store, and a store of another format, stay refused.
fn unopened(error: Error) -> Error {
    match error {
        Error::Store(failed) if failed.is_files() => {
            Error::unavailable(Unanswered::Unopened(failed))
        }
        error => error,
    }
}

impl Member {
    /// Starts the member of the instance `shared` as `role`, of the primary `primary`, by the
    /// declaration whose serial is `epoch`, over `store`, which it opens if it is `None`. A
    /// primary whose store holds no event starts only once every follower answers that it holds
    /// none either.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] while the store's directory cannot be created or opened,
    /// [`Error::Store`] for a store of another format or a damaged one, and the errors of
    /// [`Member::begin`].
    async fn start(
        shared: &Arc<Shared>,
        role: Role,
        primary: Name,
        epoch: Epoch,
        store: &mut Option<Arc<Store>>,
    ) -> Result<Arc<Member>> {
        let host = shared
            .host
            .clone()
            .expect("only a host's instance is a member");
        let bodies = (shared.bodies.as_ref()).expect("a host's instance keeps bodies");
        let kernel = shared.kernel.clone();
        let store = match store {
            Some(store) => Arc::clone(store),
            None => {
                let directory = shared.directory.join("store");
                let opened = crate::blocking(|| {
                    std::fs::create_dir_all(&directory)?;
                    Store::open(&directory)
                });
                let opened = Arc::new(opened.map_err(unopened)?);
                *store = Some(Arc::clone(&opened));
                opened
            }
        };
        let member = Arc::new(Member {
            role,
            primary,
            epoch,
            bodies: Arc::clone(bodies),
            host,
            kernel,
            declarations: shared.declarations(),
            store,
            tasks: Mutex::new(Vec::new()),
            stopped: CancellationToken::new(),
            poisoned: CancellationToken::new(),
            writing: Mutex::new(()),
        });
        if role == Role::Primary {
            member.begin().await?;
        }
        if let Ok(place) = member.place()
            && let Err(error) = member.bodies.clear(&place).await
        {
            tracing::warn!("failed to clear the database's staged bodies: {error}");
        }
        let weak = Arc::downgrade(&member);
        let mut tasks = vec![tokio::spawn(upkeep(weak.clone()))];
        let state = match role {
            Role::Primary => State::Running,
            Role::Follower => {
                tasks.extend(crate::follower::start(&member, Arc::downgrade(shared)));
                State::Loading
            }
        };
        shared.state.send_replace(state);
        *member.tasks.lock() = tasks.into_iter().map(AbortOnDropHandle::new).collect();
        Ok(member)
    }

    /// Stops the member: its tasks, the streams it serves, and its writes of the store, once a
    /// write in progress has finished.
    pub(crate) fn shutdown(&self) {
        self.stopped.cancel();
        drop(self.writing.lock());
        drop(std::mem::take(&mut *self.tasks.lock()));
    }

    /// Runs `write` on the member's store, unless the member has stopped.
    ///
    /// A member stops before another starts over its store ([`Member::shutdown`]), and each write
    /// either finishes before then or does not run. So nothing a stopped member began, such as an
    /// append whose bodies it was staging when a declaration made its host a follower, or a page
    /// of a primary that a declaration no longer names, reaches the store under its successor.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] once the member has stopped, and the error of `write`. An
    /// error that poisons the store has the member replaced ([`supervise`]).
    pub(crate) fn write<T>(&self, write: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let _writing = self.writing.lock();
        if self.stopped.is_cancelled() {
            return Err(Error::unavailable(Unanswered::Stopped));
        }
        let written = crate::blocking(|| write(&self.store));
        if let Err(Error::Store(failed)) = &written
            && failed.is_poisoned()
        {
            self.poisoned.cancel();
        }
        written
    }

    /// Returns the declaration the member applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] before the instance applies one.
    pub(crate) fn declaration(&self) -> Result<Arc<Declaration>> {
        let declaration = self.declarations.borrow().clone();
        declaration.ok_or_else(|| Error::unavailable(Unanswered::Undeclared))
    }

    /// Returns where the declaration keeps bodies.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Member::declaration`] and [`Bodies::place`].
    pub(crate) fn place(&self) -> Result<Place> {
        let declaration = self.declaration()?;
        self.bodies.place(&declaration, &self.kernel)
    }

    /// Returns the time of the kernel's clock, in milliseconds since the Unix epoch.
    pub(crate) fn now(&self) -> u64 {
        millis(since_epoch(self.kernel.now()))
    }
}

/// Returns `time` in milliseconds.
pub(crate) fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Applies the topics' retention every minute, and every hour deletes the bodies the store no
/// longer holds: from the bucket on the primary, and from the member's own disk. Returns once
/// the member is dropped.
async fn upkeep(member: Weak<Member>) {
    let mut retain = tokio::time::interval(RETAIN);
    let mut sweep = tokio::time::interval_at(tokio::time::Instant::now() + HOURLY, HOURLY);
    retain.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let sweeping = tokio::select! {
            _ = retain.tick() => false,
            _ = sweep.tick() => true,
        };
        let Some(running) = member.upgrade() else {
            return;
        };
        let done = if sweeping {
            sweep_bodies(&running).await
        } else {
            retain_topics(&running)
        };
        if let Err(error) = done {
            tracing::debug!("failed to keep the database's store: {error}");
        }
    }
}

/// Applies the topics' retention to the member's store: the primary appends the removals it
/// requires, which a follower receives.
fn retain_topics(member: &Member) -> Result<()> {
    let declaration = member.declaration()?;
    let topics = &declaration.topics;
    let now = member.now();
    member.write(|store| match member.role {
        Role::Primary => {
            let author = crate::primary::author(&member.host);
            store.retain(&author, member.epoch, now, topics)
        }
        Role::Follower => store.expire(now, topics),
    })
}

/// Deletes the bodies the member's store no longer holds, from the bucket only on the primary, and
/// there only once every follower answers it as its primary ([`Member::followers`]). A primary cut
/// off while a newer declaration made a follower the primary holds none of the bodies the new one
/// stores in the bucket. Those it lists before it asks are its own where every follower answers.
async fn sweep_bodies(member: &Member) -> Result<()> {
    let place = member.place()?;
    if place.shared && member.role == Role::Follower {
        return Ok(());
    }
    let kept = Bodies::list(&place).await?;
    if place.shared {
        member.followers().await?;
    }
    member.bodies.sweep(&place, kept, &member.store).await
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn a_store_that_fails_to_open_is_attempted_again_only_where_its_files_failed() {
        let retried = |failed: Error| unopened(failed).is_unavailable();
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(retried(Error::from(denied)));
        assert!(retried(Error::from(fjall::Error::Locked)));
        for damaged in [fjall::Error::Unrecoverable, fjall::Error::InvalidTrailer] {
            assert!(!retried(Error::from(damaged)));
        }
    }
}
