//! [`Declarations`], the declarations the host's kernel stores, as a stream of the newest.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use futures::Stream;
use schema::declaration::{Declaration, Envelope, Signed, System};
use schema::identity::{Id, Locket};

use crate::{Result, host, setting};

/// The declarations of the component's host, as [`Declarations`] yields them: the newest envelope
/// the host's kernel stores, and the newest declaration the component reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The envelope of the newest declaration. Its serial is above the declaration's where its
    /// format is one this version does not read.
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

/// Returns the declarations that the host's kernel stores and the locket's key signed, as a
/// stream: the newest, then each newer one. The key is the one whose id is the setting
/// [`LOCKET_ID`](schema::setting::LOCKET_ID).
///
/// # Errors
///
/// Returns the errors of [`setting`].
pub fn declarations() -> Result<Declarations> {
    Ok(Declarations {
        locket: setting(schema::setting::LOCKET_ID)?,
        serial: None,
        after: None,
        asking: None,
    })
}

/// The kernel's answer to `locket:kernel/host`'s `declared`.
type Stored = schema::Result<Vec<(host::Envelope, Vec<u8>)>>;

/// The declarations that the host's kernel stores, as [`declarations`] follows them.
///
/// Each item is the declarations once the kernel stores one that the locket's key signed whose
/// serial is above the last yielded one, and that or an older one has a format this version
/// reads ([`newest`]). Each time the kernel answers with nothing to yield, it is asked again for a
/// serial above the newest it stores. An item is the kernel's error where it fails, which is
/// `retry` while it cannot answer; the stream then asks it again. The stream never ends, and the
/// request to the kernel is kept across polls, so dropping a `next` loses nothing.
pub struct Declarations {
    locket: Id<Locket>,
    /// The serial of the last yielded envelope.
    serial: Option<u64>,
    /// The serial the kernel's newest declaration must be above for it to answer, or `None` to
    /// answer at once.
    after: Option<u64>,
    /// The request to the kernel, while it has not answered.
    asking: Option<Pin<Box<dyn Future<Output = Stored> + Send>>>,
}

impl std::fmt::Debug for Declarations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Declarations")
            .field("locket", &self.locket)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

impl Stream for Declarations {
    type Item = Result<Arc<Declared>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            let after = this.after;
            let asking = this
                .asking
                .get_or_insert_with(|| Box::pin(host::declared(after)));
            let stored = ready!(asking.as_mut().poll(cx));
            this.asking = None;
            let stored = match stored {
                Ok(stored) => stored,
                Err(error) => return Poll::Ready(Some(Err(error.into()))),
            };
            let serials = stored.iter().map(|(envelope, _)| envelope.serial);
            this.after = Some(serials.max().or(this.after).unwrap_or(0));
            let signed = stored.into_iter().filter_map(|(envelope, body)| {
                Some(Signed {
                    envelope: Envelope::try_from(envelope).ok()?,
                    body,
                })
            });
            if let Some(declared) = newest(signed, &this.locket, this.serial) {
                this.serial = Some(declared.envelope.serial);
                return Poll::Ready(Some(Ok(Arc::new(declared))));
            }
        }
    }
}

/// Returns the declarations among `stored` that follow the envelope of serial `last`: the newest
/// envelope that `locket` signed, with the newest declaration among `stored` whose format this
/// version reads and which `locket` signed. Returns `None` if no envelope `locket` signed is above
/// `last`, or no declaration is read.
fn newest(
    stored: impl IntoIterator<Item = Signed>,
    locket: &Id<Locket>,
    last: Option<u64>,
) -> Option<Declared> {
    let signed: Vec<Signed> = stored
        .into_iter()
        .filter(|signed| signed.envelope.verify(locket).is_ok())
        .collect();
    let envelope = signed
        .iter()
        .map(|signed| &signed.envelope)
        .max_by_key(|envelope| envelope.serial)?;
    if last.is_some_and(|last| envelope.serial <= last) {
        return None;
    }
    let read = signed.iter().filter_map(|signed| signed.open(locket).ok());
    let declaration = read.max_by_key(|declaration| declaration.serial)?;
    Some(Declared {
        envelope: envelope.clone(),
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
        let systems = envelope.systems.into_iter().map(|(host, system)| {
            let system = System {
                path: system.path.parse()?,
                derivation: system.derivation.parse()?,
            };
            let name = host.parse();
            let name =
                name.map_err(|error| schema::ParseError::new("name", &host).with_source(error));
            Ok((name?, system))
        });
        Ok(Envelope {
            serial: envelope.serial,
            systems: systems.collect::<std::result::Result<_, schema::ParseError>>()?,
            format: envelope.format,
            digest: envelope.digest,
            signature: envelope.signature,
        })
    }
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Declaration, Envelope, FORMAT, Signed};
    use schema::identity::{Id, Locket};
    use schema::test::{LOCKET, declaration, root};

    use super::newest;

    /// Returns the canonical declaration at `serial`, signed by the canonical locket's key.
    fn signed(serial: u64) -> Signed {
        let declaration = Declaration {
            serial,
            ..declaration()
        };
        Envelope::seal(&declaration, &root(0).child(&LOCKET))
    }

    /// Returns `signed` with an envelope of a format this version does not read, signed again.
    fn unread(serial: u64) -> Signed {
        let declaration = Declaration {
            serial,
            ..declaration()
        };
        let locket = root(0).child(&LOCKET);
        let Signed { envelope, body } = Envelope::seal(&declaration, &locket);
        let envelope = Envelope::sign(serial, envelope.systems, FORMAT + 1, &body, &locket);
        Signed { envelope, body }
    }

    /// The id of the canonical locket's key.
    fn locket() -> Id<Locket> {
        root(0).child(&LOCKET).id()
    }

    #[test]
    fn the_newest_envelope_comes_with_the_newest_declaration_this_version_reads() {
        let declared = newest([signed(2), unread(3)], &locket(), None).expect("declared");
        assert_eq!(
            (declared.envelope.serial, declared.declaration.serial),
            (3, 2)
        );
        assert!(declared.unread());
        let declared = newest([unread(3), signed(2)], &locket(), None).expect("declared");
        assert_eq!(
            (declared.envelope.serial, declared.declaration.serial),
            (3, 2)
        );
    }

    #[test]
    fn declarations_are_yielded_only_once_newer_than_the_last() {
        assert_eq!(newest([signed(2)], &locket(), Some(2)), None);
        assert_eq!(newest([signed(2), unread(3)], &locket(), Some(3)), None);
        let declared = newest([signed(2), unread(3)], &locket(), Some(2)).expect("declared");
        assert_eq!(declared.envelope.serial, 3);
    }

    #[test]
    fn an_envelope_another_key_signed_is_ignored() {
        let other = root(1).child(&LOCKET);
        let forged = Envelope::seal(
            &Declaration {
                serial: 3,
                ..declaration()
            },
            &other,
        );
        let declared = newest([signed(2), forged], &locket(), None).expect("declared");
        assert_eq!(declared.envelope.serial, 2);
    }

    #[test]
    fn nothing_is_yielded_until_a_declaration_is_read() {
        assert_eq!(newest([unread(3)], &locket(), None), None);
        assert_eq!(newest([], &locket(), None), None);
    }
}
