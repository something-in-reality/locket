//! [`Stored`]: the declarations a kernel stores, and which of them it runs.

use std::sync::Arc;

use identity::{Id, Locket};
use schema::declaration::{Declaration, Envelope, Signed, Signer, Unopened};

/// The declarations a kernel stores. It runs the newest that its own release made, as only that
/// release has the components that the declaration names. A kernel that stores none of its own
/// release's, as on a machine made from an older image, runs the newest that it can read.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stored {
    /// The format of the kernel's release ([`schema::declaration::format`]).
    format: u32,
    /// Declarations before the one the kernel runs, oldest first: those that a kernel which runs an
    /// older one follows to it, and the newest that another release made, whose kernel runs it if
    /// the host goes back to the system before.
    before: Vec<Signed>,
    /// The declaration the kernel runs, as signed and as read.
    applied: Option<(Signed, Arc<Declaration>)>,
    /// The newest declaration, if the kernel does not run it: another release made it, whose kernel
    /// does once the host has switched to the system that the envelope names.
    waiting: Option<Signed>,
}

impl Stored {
    /// Returns what a kernel of the release of `format` makes of `kept`, oldest first, which the
    /// kernel before it on the host stored. That may be of another release, and not all of it is
    /// read. So only what the locket's key signed is checked, which a file put there by a person
    /// is.
    ///
    /// # Errors
    ///
    /// Returns [`Unopened::Signature`] if they are another locket's.
    pub(crate) fn kept(
        kept: Vec<Signed>,
        locket: &Id<Locket>,
        format: u32,
    ) -> Result<Stored, Unopened> {
        let mut stored = Stored {
            format,
            ..Stored::default()
        };
        for signed in kept {
            if signed.envelope.signer.is_none() {
                signed.envelope.verify(locket, None)?;
            }
            let read = signed.read().ok();
            stored.add(signed, read);
        }
        Ok(stored)
    }

    /// Returns what the kernel stores once it is handed `handed`, oldest first, by one check of
    /// each that is newer than the newest it stores by then ([`Envelope::verify`], against the
    /// newest that it reads); or `None` if it takes none of them.
    ///
    /// # Errors
    ///
    /// Returns why it takes none, if one of them is newer.
    pub(crate) fn take(
        &self,
        handed: Vec<Signed>,
        locket: &Id<Locket>,
    ) -> Result<Option<Stored>, Unopened> {
        let (mut stored, mut taken, mut refused) = (self.clone(), false, None);
        for signed in handed {
            let newest = stored.newest();
            if newest.is_some_and(|newest| !signed.envelope.newer(newest)) {
                continue;
            }
            let waiting = stored.waiting.as_ref();
            let waiting = waiting.and_then(|waiting| waiting.read().ok());
            let before = waiting.as_ref().or(stored.applied());
            let read = match signed.open(locket, before) {
                Ok(declaration) => Some(declaration),
                Err(Unopened::Decode(_) | Unopened::Mismatch)
                    if signed.envelope.format != self.format =>
                {
                    None
                }
                Err(error) => {
                    refused = Some(error);
                    continue;
                }
            };
            stored.add(signed, read);
            taken = true;
        }
        match refused {
            Some(error) if !taken => Err(error),
            _ => Ok(taken.then_some(stored)),
        }
    }

    /// Adds `signed`, the newest, whose declaration is `read` if the kernel can read it: the kernel
    /// runs it, or it waits. Of those before it, the kernel keeps what `before` is for.
    fn add(&mut self, signed: Signed, read: Option<Declaration>) {
        let own = |signed: &Signed| signed.envelope.format == self.format;
        let applied = self.applied.as_ref();
        let alone = own(&signed) || !applied.is_some_and(|(applied, _)| own(applied));
        let Some(declaration) = read.filter(|_| alone) else {
            self.waiting = Some(signed);
            return;
        };
        let applied = self.applied.take().map(|(signed, _)| signed);
        self.before
            .extend(applied.into_iter().chain(self.waiting.take()));
        let needed = match &signed.envelope.signer {
            None => 0,
            Some(signer) => needed(&self.before, signer),
        };
        let another = |before: &Signed| before.envelope.format != signed.envelope.format;
        let another = self.before.iter().rposition(another);
        let before = std::mem::take(&mut self.before).into_iter().enumerate();
        let kept = before.filter(|(at, _)| *at < needed || Some(*at) == another);
        self.before = kept.map(|(_, signed)| signed).collect();
        self.applied = Some((signed, Arc::new(declaration)));
    }

    /// Returns the declaration the kernel runs.
    pub(crate) fn applied(&self) -> Option<&Declaration> {
        self.applied.as_ref().map(|(_, declaration)| &**declaration)
    }

    /// Returns the declaration the kernel runs, shared.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied
            .as_ref()
            .map(|(_, declaration)| declaration.clone())
    }

    /// Returns the envelope of the declaration the kernel runs.
    pub(crate) fn envelope(&self) -> Option<&Envelope> {
        self.applied.as_ref().map(|(signed, _)| &signed.envelope)
    }

    /// Returns the envelope of the newest declaration.
    pub(crate) fn newest(&self) -> Option<&Envelope> {
        let waiting = self.waiting.as_ref().map(|signed| &signed.envelope);
        waiting.or(self.envelope())
    }

    /// Returns the declaration the kernel runs, then the newest if that is another.
    pub(crate) fn current(&self) -> Vec<Signed> {
        let applied = self.applied.iter().map(|(signed, _)| signed);
        applied.chain(&self.waiting).cloned().collect()
    }

    /// Returns every declaration, oldest first, as another kernel is handed them.
    pub(crate) fn all(&self) -> Vec<Signed> {
        self.before.iter().cloned().chain(self.current()).collect()
    }
}

/// Returns how many of `before`, oldest first, a kernel needs to accept a declaration that `signer`
/// signed next: up to the first since when `signer` may sign, as a kernel that runs any later one
/// accepts it already.
fn needed(before: &[Signed], signer: &Signer) -> usize {
    let has = |signed: &&Signed| {
        let read = signed.read();
        read.is_ok_and(|before| before.has(&signer.host, &signer.user).is_ok())
    };
    let since = before.iter().rev().take_while(has).count();
    before.len() - since + 1
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use identity::{Host, Name, Seed};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, root};

    use super::*;

    /// Returns the seed of the canonical locket.
    fn locket() -> Seed<Locket> {
        root(0).child(&LOCKET)
    }

    /// Returns the canonical declaration at `serial`, in which each of `hosts` has the user `alice`.
    fn at(serial: u64, hosts: &[Name]) -> Declaration {
        let mut declaration = declaration();
        declaration.serial = serial;
        for host in hosts {
            let host = declaration.hosts.get_mut(host).expect("a host");
            host.users.insert("alice".parse().expect("a user"));
        }
        declaration
    }

    /// Returns `declaration` signed by `host` for its user `alice`.
    fn by(host: &Name, declaration: &Declaration) -> Signed {
        let signer = Signer {
            user: "alice".parse().expect("a user"),
            host: host.clone(),
        };
        let seed: Seed<Host> = locket().child(host);
        let Signed { envelope, body } = Signed::draft(declaration, None, 0);
        let envelope = envelope.sign(Some(signer), &seed);
        Signed { envelope, body }
    }

    /// Returns what a kernel that stores `stored` stores once it is handed `handed`.
    fn taken(stored: &Stored, handed: &[Signed]) -> Stored {
        let taken = stored.take(handed.to_vec(), &locket().id());
        taken.expect("they open").expect("one is newer")
    }

    /// Returns the serials that `stored` is handed on as.
    fn serials(stored: &Stored) -> Vec<u64> {
        let all = stored.all().into_iter();
        all.map(|signed| signed.envelope.serial).collect()
    }

    #[test]
    fn a_kernel_takes_the_newest_declaration_alone() {
        let first = Envelope::seal(&at(1, &[LAPTOP, CLOUD]), &locket());
        let stored = taken(&Stored::default(), std::slice::from_ref(&first));
        let one = by(&LAPTOP, &at(2, &[LAPTOP, CLOUD]));
        let two = by(&CLOUD, &at(2, &[LAPTOP, CLOUD, GUEST]));
        let (loser, winner) = if two.envelope.newer(&one.envelope) {
            (one, two)
        } else {
            (two, one)
        };
        let lost = taken(&stored, &[first.clone(), loser.clone()]);
        assert_eq!(lost.newest(), Some(&loser.envelope));
        let won = taken(&lost, &[first.clone(), winner.clone()]);
        assert_eq!(won.newest(), Some(&winner.envelope));
        let again = won.take(vec![first, loser, winner], &locket().id());
        assert_matches!(again, Ok(None));
    }

    #[test]
    fn a_kernel_follows_those_before_to_a_signer_that_its_own_does_not_have() {
        let first = Envelope::seal(&at(1, &[LAPTOP]), &locket());
        let second = by(&LAPTOP, &at(2, &[LAPTOP, GUEST]));
        let third = by(&GUEST, &at(3, &[LAPTOP, GUEST]));
        let behind = taken(&Stored::default(), std::slice::from_ref(&first));
        let alone = behind.take(vec![third.clone()], &locket().id());
        assert_matches!(alone, Err(Unopened::Signer(_)));
        let ahead = taken(&behind, &[second, third]);
        let followed = taken(&behind, &ahead.all());
        assert_eq!(followed.newest(), ahead.newest());
        assert_eq!(serials(&taken(&Stored::default(), &ahead.all())), [1, 2, 3]);
    }

    #[test]
    fn a_kernel_keeps_only_those_before_that_another_needs() {
        let users = [LAPTOP, GUEST];
        let mut stored = taken(
            &Stored::default(),
            &[Envelope::seal(&at(1, &users), &locket())],
        );
        for serial in 2..9 {
            let signer = &users[usize::from(serial % 2 == 0)];
            stored = taken(&stored, &[by(signer, &at(serial, &users))]);
        }
        assert_eq!(serials(&stored), [1, 8]);
        let sealed = Envelope::seal(&at(9, &users), &locket());
        assert_eq!(serials(&taken(&stored, &[sealed])), [9]);
    }

    /// Returns the canonical declaration at `serial`, made by the release of `format` and signed by
    /// the locket's key, in a shape that no release here has if not `readable`.
    fn made(serial: u64, format: u32, readable: bool) -> Signed {
        let mut signed = Signed::draft(&at(serial, &[LAPTOP]), None, format);
        if !readable {
            signed.body.push(0);
            signed.envelope.digest = schema::database::Hash::of(&signed.body).0.to_vec();
        }
        signed.envelope = signed.envelope.sign(None, &locket());
        signed
    }

    #[test]
    fn a_kernel_runs_the_newest_of_its_own_release_and_another_releases_waits() {
        let runs = |stored: &Stored| stored.applied().map(|applied| applied.serial);
        for readable in [true, false] {
            let handed = [made(1, 0, true), made(2, 1, readable)];
            let stored = taken(&Stored::default(), &handed);
            assert_eq!(runs(&stored), Some(1));
            assert_eq!(stored.newest(), Some(&handed[1].envelope));
            // The host switches, to the kernel of the other release.
            let switched = |stored: &Stored, format| {
                Stored::kept(stored.all(), &locket().id(), format).expect("this locket's")
            };
            let next = if readable {
                switched(&stored, 1)
            } else {
                Stored {
                    format: 1,
                    ..Stored::default()
                }
            };
            let next = taken(&next, &[made(3, 1, true)]);
            assert_eq!(runs(&next), Some(3));
            // It goes back.
            if readable {
                assert_eq!(runs(&switched(&next, 0)), Some(1));
            }
            let again = taken(&stored, &[by(&LAPTOP, &at(3, &[LAPTOP]))]);
            assert_eq!(runs(&again), Some(3));
            assert_eq!(again.current().len(), 1);
        }
    }

    #[test]
    fn a_kernel_with_none_of_its_own_release_runs_the_newest_it_reads() {
        let handed = [made(1, 1, true), made(2, 2, true), made(3, 3, false)];
        let stored = taken(&Stored::default(), &handed);
        assert_eq!(serials(&stored), [1, 2, 3]);
        assert_eq!(stored.applied().map(|applied| applied.serial), Some(2));
    }

    #[test]
    fn a_kernel_starts_from_its_own_lockets_declarations_alone() {
        let other = root(1).child(&LOCKET);
        let kept = vec![Envelope::seal(&at(1, &[]), &other)];
        let kept = Stored::kept(kept, &locket().id(), 0);
        assert_matches!(kept, Err(Unopened::Signature(_)));
    }
}
