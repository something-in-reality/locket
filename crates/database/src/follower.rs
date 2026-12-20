//! What a follower does: it follows the primary from the offset of its last event, and stores
//! each page of events it receives once it keeps each body they name, which it fetches by its
//! hash while the declaration keeps bodies on each member's disk. So a follower declared the
//! primary has the body of each event it stores.

use std::sync::{Arc, Weak};

use backon::BackoffBuilder as _;
use futures::StreamExt as _;
use schema::Name;
use schema::Transient as _;
use schema::database::Hash;
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use tokio::sync::{mpsc, watch};

use crate::Shared;
use crate::client::WAITS;
use crate::error::{Error, Result, Unanswered};
use crate::member::Member;
use crate::peer::{self, Delivery, Follow, Followed, Peers as _, function};

/// Starts the tasks of the follower `member` of the instance `shared`: following the primary,
/// and fetching bodies.
pub(crate) fn start(
    member: &Arc<Member>,
    shared: Weak<Shared>,
) -> [tokio::task::JoinHandle<()>; 2] {
    let (named, fetched) = mpsc::unbounded_channel();
    let kept = crate::blocking(|| member.store.bodies()).unwrap_or_default();
    for hash in kept {
        if named.send(hash).is_err() {
            break;
        }
    }
    let weak = Arc::downgrade(member);
    [
        tokio::spawn(follow(weak.clone(), shared, named)),
        tokio::spawn(fetch(weak, fetched)),
    ]
}

/// Follows the primary, again after each of [`WAITS`] while it does not answer or refuses for
/// now, and at once when a declaration names another primary; and reports the follower's state
/// on `shared`: loading until a page is stored, then running, and restarting while the primary
/// refuses it. A refusal for good, as of a follower that holds events the primary lacks or
/// another history, holds until another declaration is applied. Sends each body the events name
/// on `named`. Returns once the member is dropped.
async fn follow(member: Weak<Member>, shared: Weak<Shared>, named: mpsc::UnboundedSender<Hash>) {
    let report = |state: State| {
        if let Some(shared) = shared.upgrade() {
            shared.state.send_if_modified(|current| {
                let modified = *current != state;
                *current = state;
                modified
            });
        }
    };
    let Some(mut declarations) = member.upgrade().map(|member| member.declarations.clone()) else {
        return;
    };
    let mut waits = WAITS.build();
    loop {
        declarations.mark_unchanged();
        let stored = || {
            waits = WAITS.build();
            report(State::Running);
        };
        let ended = followed(&member, &named, &mut declarations, stored).await;
        if member.upgrade().is_none() {
            return;
        }
        match ended {
            Err(error @ Error::Moved { .. }) => {
                tracing::debug!("{error}");
                report(State::Loading);
                waits = WAITS.build();
                continue;
            }
            Err(error) if error.is_unavailable() => {
                tracing::debug!("the database's primary is lost: {error}");
                report(State::Loading);
            }
            Err(error) => {
                tracing::warn!("failed to follow the database's primary: {error}");
                report(State::Restarting(Ended::State(
                    schema::Report::new(&error).to_string(),
                )));
                if !error.is_transient() {
                    if declarations.changed().await.is_err() {
                        return;
                    }
                    waits = WAITS.build();
                    continue;
                }
            }
            Ok(()) => return,
        }
        tokio::time::sleep(waits.next().expect("the waits are without end")).await;
    }
}

/// Follows the primary from the store's last offset, storing each page of events it sends at
/// its bookmark, once it keeps each body the page names ([`kept`]), and calling `stored` after
/// each, until the primary ends the stream or a declaration received on `declarations` names
/// another primary. Returns once the member or its instance is dropped.
///
/// # Errors
///
/// Returns [`Error::Behind`] if the primary's last offset is before the follower's,
/// [`Error::Diverged`] if its epoch at the follower's last offset is another, the primary's
/// other refusals, as the follower's declaration returns them ([`peer::Refusal::error`]),
/// [`Error::Moved`] once a declaration names another primary, and [`Error::Unavailable`] once
/// the stream ends or a body cannot be fetched now.
async fn followed(
    member: &Weak<Member>,
    named: &mpsc::UnboundedSender<Hash>,
    declarations: &mut watch::Receiver<Option<Arc<Declaration>>>,
    mut stored: impl FnMut(),
) -> Result<()> {
    let (kernel, declaration, follow) = {
        let Some(member) = member.upgrade() else {
            return Ok(());
        };
        let declaration = member.declaration()?;
        let view = member.store.view();
        let after = crate::blocking(|| view.offset())?;
        let epoch = crate::blocking(|| view.epoch(after))?;
        (member.kernel.clone(), declaration, Follow { after, epoch })
    };
    let serial = Some(declaration.serial);
    let message = peer::message(&follow, Vec::new());
    let primary = &declaration.database;
    let response = kernel.request(primary, function::FOLLOW, message).await;
    let ((), mut streams) = peer::answer::<()>(response, serial)?;
    let stream = streams
        .pop()
        .ok_or_else(|| Error::unavailable(Unanswered::Streamless))?;
    let mut deliveries = net::unframed::<Delivery<Followed>>(stream);
    let mut page = Vec::new();
    loop {
        let delivery = tokio::select! {
            biased;
            changed = declarations.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let declared = declarations.borrow_and_update().clone();
                if let Some(declared) = declared {
                    moved(primary, &declared)?;
                }
                continue;
            }
            delivery = deliveries.next() => delivery,
        };
        let Some(delivery) = delivery else {
            break;
        };
        match delivery.map_err(Error::unavailable)? {
            Delivery::Item(Followed::Event(record)) => page.push(record),
            Delivery::Item(Followed::Bookmark { upto, epochs }) => {
                let Some(member) = member.upgrade() else {
                    return Ok(());
                };
                let records = std::mem::take(&mut page);
                let bodies = records.iter().filter_map(|record| record.body.as_ref());
                for hash in bodies.map(|body| body.hash) {
                    match kept(&member, primary, hash).await {
                        Err(error) if error.is_unavailable() => return Err(error),
                        Err(error) => tracing::warn!("failed to fetch body {hash}: {error}"),
                        Ok(()) => {}
                    }
                }
                let topics = &declaration.topics;
                let hashes = member.write(|store| {
                    moved(primary, &*member.declaration()?)?;
                    store.receive(records, &epochs, upto, topics)
                })?;
                if hashes.into_iter().any(|hash| named.send(hash).is_err()) {
                    return Ok(());
                }
                stored();
            }
            Delivery::End(refusal) => return Err(refusal.error(serial)),
        }
    }
    Err(Error::unavailable(Unanswered::Ended))
}

/// Returns whether `declaration` names `primary`, the primary a follower follows.
///
/// # Errors
///
/// Returns [`Error::Moved`] where it names another.
fn moved(primary: &Name, declaration: &Declaration) -> Result<()> {
    if declaration.database == *primary {
        return Ok(());
    }
    let (from, to) = (primary.clone(), declaration.database.clone());
    Err(Error::Moved { from, to })
}

/// Fetches from the primary each body `named` that the store holds and the member's disk lacks,
/// again after each of [`WAITS`] while fetching it fails for a transient cause: the primary does
/// not answer, the body's bytes are cut short, or the disk fails for now. Returns once the member
/// is dropped.
async fn fetch(member: Weak<Member>, mut named: mpsc::UnboundedReceiver<Hash>) {
    while let Some(hash) = named.recv().await {
        let mut waits = WAITS.build();
        loop {
            let Some(running) = member.upgrade() else {
                return;
            };
            match fetched(&running, hash).await {
                Err(error) if error.is_transient() => {
                    tracing::debug!("failed to fetch body {hash}: {error}");
                }
                Err(error) => {
                    tracing::warn!("failed to fetch body {hash}: {error}");
                    break;
                }
                Ok(()) => break,
            }
            drop(running);
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
        }
    }
}

/// Fetches the body `hash` from the declaration's primary and keeps it, as [`kept`] does, unless
/// the store no longer holds it.
///
/// # Errors
///
/// As [`kept`].
async fn fetched(member: &Member, hash: Hash) -> Result<()> {
    if !crate::blocking(|| member.store.holds(&hash))? {
        return Ok(());
    }
    let primary = member.declaration()?.database.clone();
    kept(member, &primary, hash).await
}

/// Fetches the body `hash` from `primary` and keeps it, unless the declaration keeps bodies in
/// the bucket or the member's disk keeps it already.
///
/// # Errors
///
/// Returns the primary's refusal, [`Error::Unavailable`] where it does not answer, and the
/// errors of [`crate::bodies::Bodies::keep`].
async fn kept(member: &Member, primary: &Name, hash: Hash) -> Result<()> {
    let place = member.place()?;
    if place.shared || crate::bodies::Bodies::contains(&place, &hash).await? {
        return Ok(());
    }
    let message = peer::message(&hash, Vec::new());
    let response = member
        .kernel
        .request(primary, function::FETCH, message)
        .await;
    let ((), mut streams) = peer::answer::<()>(response, None)?;
    let contents = streams
        .pop()
        .ok_or_else(|| Error::unavailable(Unanswered::Streamless))?;
    member.bodies.keep(&place, hash, contents).await
}
