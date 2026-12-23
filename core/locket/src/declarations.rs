//! [`Declarations`], the declarations the host's kernel stores, as a stream of the newest.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use futures::Stream;
use schema::Name;
use schema::declaration::{Declaration, Envelope, Signed, Signer, System};

use crate::{Result, host};

/// The declarations of the component's host, as [`Declarations`] yields them: the newest envelope
/// the host's kernel stores, and the declaration the kernel applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The envelope of the newest declaration. It is the declaration's own, unless its format is one
    /// this version does not read.
    pub envelope: Envelope,
    /// The newest declaration whose format this version reads: the one the kernel applies.
    pub declaration: Arc<Declaration>,
}

impl Declared {
    /// Returns whether the newest declaration is of a format this version does not read, so
    /// that only its envelope is known.
    #[must_use]
    pub fn unread(&self) -> bool {
        self.envelope.serial != self.declaration.serial
    }
}

/// Returns the declarations that the host's kernel stores, as a stream: the newest, then each newer
/// one. The kernel stores only what it has checked, so nothing is checked again.
#[must_use]
pub fn declarations() -> Declarations {
    Declarations {
        after: None,
        asking: None,
    }
}

/// Returns once another host of the locket has answered the component's host, or at once in a locket
/// of one host: the host can reach another, and can be reached.
///
/// # Errors
///
/// Returns the kernel's error where it cannot answer.
pub async fn answered() -> Result<()> {
    Ok(host::answered().await?)
}

/// The kernel's answer to `locket:kernel/host`'s `declared`.
type Stored = schema::Result<Vec<host::Signed>>;

/// The declarations that the host's kernel stores, as [`declarations`] follows them.
///
/// Each item is the declarations once the kernel stores another than the last yielded one, and
/// one whose format this version reads. An item is the kernel's error where it fails, which is
/// `retry` while it cannot answer; the stream then asks it again. The stream never ends, and the
/// request to the kernel is kept across polls, so dropping a `next` loses nothing.
pub struct Declarations {
    /// The digest of the newest declaration that the kernel answered with, after which it answers
    /// again, or `None` to have it answer at once.
    after: Option<Vec<u8>>,
    /// The request to the kernel, while it has not answered.
    asking: Option<Pin<Box<dyn Future<Output = Stored> + Send>>>,
}

impl std::fmt::Debug for Declarations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Declarations")
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

impl Stream for Declarations {
    type Item = Result<Arc<Declared>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            let after = &this.after;
            let asking = this
                .asking
                .get_or_insert_with(|| Box::pin(host::declared(after.clone())));
            let stored = ready!(asking.as_mut().poll(cx));
            this.asking = None;
            let stored = match stored {
                Ok(stored) => stored,
                Err(error) => return Poll::Ready(Some(Err(error.into()))),
            };
            // A kernel without a declaration answers with none, and again once it has one.
            let newest = stored.last().map(|newest| newest.envelope.digest.clone());
            this.after = Some(newest.unwrap_or_default());
            let signed = stored.into_iter().filter_map(|signed| {
                Some(Signed {
                    envelope: Envelope::try_from(signed.envelope).ok()?,
                    body: signed.body,
                })
            });
            if let Some(declared) = declared(&signed.collect::<Vec<_>>()) {
                return Poll::Ready(Some(Ok(Arc::new(declared))));
            }
        }
    }
}

/// Returns the newest envelope of `stored`, oldest first, with the newest declaration whose format
/// this version reads, or `None` if it reads none.
fn declared(stored: &[Signed]) -> Option<Declared> {
    let declaration = stored.iter().rev().find_map(|signed| signed.read().ok())?;
    Some(Declared {
        envelope: stored.last()?.envelope.clone(),
        declaration: Arc::new(declaration),
    })
}

impl TryFrom<host::Envelope> for Envelope {
    type Error = schema::ParseError;

    /// Returns the envelope `locket:kernel/host` carries, with each host's name and each store
    /// path parsed.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`](schema::ParseError) for a name or a store path that does not
    /// parse.
    fn try_from(envelope: host::Envelope) -> std::result::Result<Envelope, schema::ParseError> {
        let name = |name: String| {
            let parsed = name.parse::<Name>();
            parsed.map_err(|error| schema::ParseError::new("name", &name).with_source(error))
        };
        let systems = envelope.systems.into_iter().map(|(host, system)| {
            let system = System {
                path: system.path.parse()?,
                derivation: system.derivation.parse()?,
            };
            Ok((name(host)?, system))
        });
        let signer = envelope.signer.map(|signer| {
            Ok::<_, schema::ParseError>(Signer {
                user: signer.user.parse()?,
                host: name(signer.host)?,
            })
        });
        Ok(Envelope {
            serial: envelope.serial,
            base: envelope.base,
            systems: systems.collect::<std::result::Result<_, schema::ParseError>>()?,
            format: envelope.format,
            digest: envelope.digest,
            signer: signer.transpose()?,
            signature: envelope.signature,
        })
    }
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Declaration, Signed};
    use schema::test::declaration;

    use super::declared;

    /// Returns the canonical declaration at `serial`, in this version's format, plus `newer`.
    fn at(serial: u64, newer: u32) -> Signed {
        let declaration = Declaration {
            serial,
            ..declaration()
        };
        let mut signed = Signed::draft(&declaration, None);
        signed.envelope.format += newer;
        signed
    }

    #[test]
    fn the_newest_envelope_comes_with_the_newest_declaration_this_version_reads() {
        let serials = |stored: &[Signed]| {
            let declared = declared(stored)?;
            Some((declared.envelope.serial, declared.declaration.serial))
        };
        assert_eq!(serials(&[at(2, 0)]), Some((2, 2)));
        assert_eq!(serials(&[at(2, 0), at(3, 1)]), Some((3, 2)));
        assert_eq!(serials(&[at(3, 1)]), None);
        assert_eq!(serials(&[]), None);
    }
}
