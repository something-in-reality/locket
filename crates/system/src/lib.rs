//! Code shared by the system components, `builder`, `nixos` and `nix-darwin`: running nix and
//! reading its log, moving store paths between hosts as a nix binary cache does, switching a
//! host to the declaration, and placing its sealed files.
//!
//! - [`store`]: access to the host's store through `nix-store`, which `locket:nix/cache` and
//!   `locket:nix/copy` serve; fetching paths through a builder's cache; and the links that act as
//!   GC roots for the paths a component keeps.
//! - [`cache`]: a binary cache in a directory of the host, from which `nix copy` adds what a host
//!   fetches or the operator copies.
//! - [`log`]: nix's command line, and reading its standard error under
//!   `--log-format internal-json` for the cause of a failure.
//! - [`host`]: switching a host to the declaration, as one round that combines each
//!   platform's own observation with a pure `next` function and steps.
//! - [`secrets`]: the host's sealed files, which `nixos` and `nix-darwin` place for each
//!   declaration they follow, and whose token files they keep fresh.
//! - [`reconcile`]: a controller's `wasi:cli/run`, which runs a round of work toward each
//!   declaration once it becomes the newest. A declaration whose format this version does not
//!   read is known only by its envelope, which names each host's system: [`holds`] and
//!   [`builds`] then return those systems, built by the builders of the declaration it reads, so
//!   that this version installs the next.
//!
//! # Examples
//!
//! Fetch a host's system for the declaration of serial 2, first from nix's substituters and then
//! from the host's builder, whose narinfos `key` signs:
//!
//! ```no_run
//! use locket::schema::nix::StorePath;
//! use locket::schema::nix::narinfo::CacheKey;
//!
//! # async fn fetched(system: StorePath, key: CacheKey) -> system::Result<()> {
//! system::store::fetch(2, &[system], &[key]).await?;
//! # Ok(())
//! # }
//! ```

pub mod cache;
mod error;
pub mod host;
pub mod log;
pub mod secrets;
pub mod store;

use std::convert::Infallible;
use std::future::{Future, pending};
use std::pin::pin;
use std::sync::Arc;

use std::collections::BTreeSet;

use futures::StreamExt as _;
use futures::future::{Either, select};
use locket::schema::declaration::Built;
use locket::schema::nix::{Attempt, Derivation, StorePath};
use locket::schema::{Name, Report};
use locket::{Declared, declarations, retry};

pub use error::{Error, Result};

/// The invariant of following the declarations: their stream never ends.
const ENDLESS: &str = "the declarations never end";

/// Reconciles toward the newest declaration for as long as the component runs.
///
/// Calls `round` with the host's declarations each time its kernel stores a newer one signed by
/// the locket's key ([`declarations`]). After a transient failure, `round` is called again, as
/// with [`retry`]; once it ends, it is not called again for those declarations. A permanent
/// failure is written to standard error as a failure of `what`. A running round is dropped once
/// the kernel stores a newer declaration.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the component has no setting of the locket's id, or its kernel
/// refuses to answer.
///
/// # Panics
///
/// Never panics: the declarations never end.
pub async fn reconcile<F, Fut>(what: &str, round: F) -> Result<Infallible>
where
    F: Fn(Arc<Declared>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let mut declarations = declarations()?;
    let mut newest = declarations.next().await.expect(ENDLESS)?;
    loop {
        let newer = {
            let reconciled = pin!(async {
                let ended = retry(what, || round(newest.clone())).await;
                if let Err(error) = ended {
                    eprintln!("{what} failed: {}", Report::new(&error));
                }
                pending::<Infallible>().await
            });
            match select(declarations.next(), reconciled).await {
                Either::Left((newer, _)) => newer.expect(ENDLESS)?,
                Either::Right((never, _)) => match never {},
            }
        };
        newest = newer;
    }
}

/// Returns the store paths that `host` holds under `declared`: those its declaration assigns to
/// it ([`Declaration::holds`]), or, where only the envelope of the newest declaration is read,
/// the system it names for `host`.
///
/// [`Declaration::holds`]: locket::schema::declaration::Declaration::holds
pub fn holds(declared: &Declared, host: &Name) -> Vec<StorePath> {
    if declared.unread() {
        let system = declared.envelope.systems.get(host);
        return system
            .map(|system| system.path.clone())
            .into_iter()
            .collect();
    }
    let holds = declared.declaration.holds(host);
    holds.map(|built| built.path.clone()).collect()
}

/// Returns what the builder `host` builds under `declared`: what its declaration assigns to it
/// ([`Declaration::builds`]), or, where only the envelope of the newest declaration is read, each
/// system the envelope names whose host's platform the declaration has `host` build.
///
/// [`Declaration::builds`]: locket::schema::declaration::Declaration::builds
pub fn builds(declared: &Declared, host: &Name) -> Vec<Built> {
    let declaration = &declared.declaration;
    if !declared.unread() {
        return declaration.builds(host).cloned().collect();
    }
    let mut seen = BTreeSet::new();
    let systems = declared
        .envelope
        .systems
        .iter()
        .filter_map(|(name, system)| {
            let platform = declaration.hosts.get(name)?.platform;
            let builder = declaration.builder(platform)?;
            (builder.host == *host).then(|| Built {
                path: system.path.clone(),
                derivation: Derivation {
                    path: system.derivation.clone(),
                    platform,
                },
            })
        });
    systems
        .filter(|built| seen.insert(built.path.clone()))
        .collect()
}

/// The next step for work specified by a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Start a new attempt at the declaration's serial.
    Begin,
    /// Resume the attempt at the declaration's serial, which has not ended.
    Resume,
    /// Nothing: the attempt at the declaration's serial ended, either successfully or rejected.
    Done,
}

/// Returns the next step for work specified by the declaration with `serial`, given the last
/// attempt and whether its outcome is `present`.
///
/// If there is no attempt or the attempt is for an older serial, a new attempt begins. An attempt
/// at this serial that has not ended is resumed. An attempt at this serial that has ended is final
/// until a declaration with a newer serial, for as long as its outcome is present: a failure's
/// always is, and a success's while its effect remains, such as the system a host switched to or
/// the path a builder built. Otherwise a new attempt begins. A transient failure within an attempt
/// is retried and never ends the attempt.
///
/// # Examples
///
/// ```
/// use locket::schema::nix::Attempt;
/// use system::{Due, due};
///
/// assert_eq!(due(2, None, false), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 1, ended: true }), true), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: false }), true), Due::Resume);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: true }), true), Due::Done);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: true }), false), Due::Begin);
/// ```
pub fn due(serial: u64, attempt: Option<Attempt>, present: bool) -> Due {
    match attempt {
        Some(attempt) if attempt.serial >= serial && !attempt.ended => Due::Resume,
        Some(attempt) if attempt.serial >= serial && present => Due::Done,
        Some(_) | None => Due::Begin,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use locket::Declared;
    use locket::schema::declaration::{Declaration, Envelope, FORMAT, System};
    use locket::schema::nix::Attempt;
    use locket::schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, path, root};

    use super::{Due, builds, due, holds};

    /// Returns the canonical declarations, where the kernel also stores the envelope of a
    /// declaration of serial 2 and a newer format that names `system` for `guest`.
    fn unread(system: &str) -> Declared {
        let declaration = declaration();
        let newer = Declaration {
            serial: 2,
            ..declaration.clone()
        };
        let mut envelope = Envelope::seal(&newer, &root(0).child(&LOCKET)).envelope;
        envelope.format = FORMAT + 1;
        let guest = envelope
            .systems
            .get_mut(&GUEST)
            .expect("the guest's system");
        *guest = System {
            path: path(system),
            derivation: path(&format!("{system}.drv")),
        };
        Declared {
            envelope,
            declaration: Arc::new(declaration),
        }
    }

    #[test]
    fn a_host_holds_only_the_system_an_unread_envelope_names() {
        let declared = unread("system-guest-2");
        assert_eq!(holds(&declared, &GUEST), [path("system-guest-2")]);
        let read = Declared {
            envelope: Envelope::seal(&declaration(), &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(declaration()),
        };
        let expected: Vec<_> = (declaration().holds(&GUEST))
            .map(|built| built.path.clone())
            .collect();
        assert_eq!(holds(&read, &GUEST), expected);
    }

    #[test]
    fn an_unread_envelopes_system_is_built_by_its_hosts_builder_in_the_read_declaration() {
        let declared = unread("system-guest-2");
        let platform = declaration().hosts[&GUEST].platform;
        let builder = declaration()
            .builder(platform)
            .expect("a builder")
            .host
            .clone();
        let built = builds(&declared, &builder);
        let guest = built
            .iter()
            .find(|built| built.path == path("system-guest-2"));
        let guest = guest.expect("the guest's system is built");
        assert_eq!(guest.derivation.path, path("system-guest-2.drv"));
        assert_eq!(guest.derivation.platform, platform);
        let others = [CLOUD, GUEST, LAPTOP]
            .into_iter()
            .filter(|host| *host != builder);
        for other in others {
            let built = builds(&declared, &other);
            assert!(
                built
                    .iter()
                    .all(|built| built.path != path("system-guest-2"))
            );
        }
    }

    #[test]
    fn an_ended_attempt_is_final_for_its_serial_while_its_outcome_is_present() {
        let attempt = |serial, ended| Some(Attempt { serial, ended });
        let attempts = [None, attempt(1, true), attempt(2, false), attempt(2, true)];
        let expected = [Due::Begin, Due::Begin, Due::Resume, Due::Done];
        assert_eq!(attempts.map(|attempt| due(2, attempt, true)), expected);
        assert_eq!(due(2, attempt(2, true), false), Due::Begin);
    }
}
