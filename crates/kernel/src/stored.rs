//! [`Stored`]: the declarations a kernel stores, and what it does with those it is handed.

use std::sync::Arc;

use identity::{Id, Locket};
use schema::declaration::{Declaration, Envelope, Signed, Signer, Unopened};

/// The declarations a kernel stores: the one it applies, those before it that say its signer may
/// sign it, and a newer one whose format it cannot read.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stored {
    /// The declarations before the applied one, oldest first: a kernel that runs an older one
    /// follows them to the applied one. None if the locket's key signed that.
    before: Vec<Signed>,
    /// The declaration the kernel applies, as signed and as read.
    applied: Option<(Signed, Arc<Declaration>)>,
    /// A declaration newer than the applied one, whose format the kernel cannot read.
    unread: Option<Signed>,
}

impl Stored {
    /// Returns what the kernel stored before it stopped, `kept`, oldest first. A kernel of a new
    /// version may not read those that say who signed the newest, so it checks only what the
    /// locket's key signed, which a file put there by a person is.
    ///
    /// # Errors
    ///
    /// Returns [`Unopened::Signature`] if they are another locket's.
    pub(crate) fn kept(kept: Vec<Signed>, locket: &Id<Locket>) -> Result<Stored, Unopened> {
        let mut stored = Stored::default();
        for signed in kept {
            if signed.envelope.signer.is_none() {
                signed.envelope.verify(locket, None)?;
            }
            let Ok(declaration) = signed.read() else {
                stored.before.extend(stored.unread.replace(signed));
                continue;
            };
            let applied = stored.applied.replace((signed, Arc::new(declaration)));
            stored.before.extend(applied.map(|(signed, _)| signed));
            stored.before.extend(stored.unread.take());
        }
        Ok(stored)
    }

    /// Returns what the kernel stores once it is handed `handed`, oldest first, by one check
    /// ([`Signed::open`]) of each that is newer than the one it stores by then; or `None` if it
    /// takes none of them.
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
            match signed.open(locket, stored.applied()) {
                Ok(declaration) => stored.apply(signed, declaration),
                Err(Unopened::Format(_)) => stored.unread = Some(signed),
                Err(error) => {
                    refused = Some(error);
                    continue;
                }
            }
            taken = true;
        }
        match refused {
            Some(error) if !taken => Err(error),
            _ => Ok(taken.then_some(stored)),
        }
    }

    /// Makes `declaration`, signed as `signed`, the one the kernel applies, and keeps those before
    /// it that a kernel which runs an older one needs.
    fn apply(&mut self, signed: Signed, declaration: Declaration) {
        let applied = self.applied.take().map(|(signed, _)| signed);
        self.before.extend(applied);
        match &signed.envelope.signer {
            None => self.before.clear(),
            Some(signer) => self.before.truncate(needed(&self.before, signer)),
        }
        self.applied = Some((signed, Arc::new(declaration)));
        self.unread = None;
    }

    /// Returns the declaration the kernel applies.
    pub(crate) fn applied(&self) -> Option<&Declaration> {
        self.applied.as_ref().map(|(_, declaration)| &**declaration)
    }

    /// Returns the declaration the kernel applies, shared.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied
            .as_ref()
            .map(|(_, declaration)| declaration.clone())
    }

    /// Returns the envelope of the declaration the kernel applies.
    pub(crate) fn envelope(&self) -> Option<&Envelope> {
        self.applied.as_ref().map(|(signed, _)| &signed.envelope)
    }

    /// Returns the envelope of the newer declaration whose format the kernel cannot read.
    pub(crate) fn unread(&self) -> Option<&Envelope> {
        self.unread.as_ref().map(|signed| &signed.envelope)
    }

    /// Returns the envelope of the newest declaration.
    pub(crate) fn newest(&self) -> Option<&Envelope> {
        self.unread().or(self.envelope())
    }

    /// Returns the declaration the kernel applies, then the one it cannot read.
    pub(crate) fn current(&self) -> Vec<Signed> {
        let applied = self.applied.iter().map(|(signed, _)| signed);
        applied.chain(&self.unread).cloned().collect()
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
        let Signed { envelope, body } = Signed::draft(declaration, None);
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

    #[test]
    fn a_kernel_keeps_a_declaration_it_cannot_read_beside_the_one_it_applies() {
        let first = Envelope::seal(&at(1, &[LAPTOP]), &locket());
        let mut unread = Signed::draft(&at(2, &[LAPTOP]), None);
        unread.envelope.format += 1;
        unread.envelope = unread.envelope.sign(None, &locket());
        let stored = taken(&Stored::default(), &[first.clone(), unread.clone()]);
        assert_eq!(stored.current(), [first, unread]);
        let kept = Stored::kept(stored.all(), &locket().id()).expect("this locket's");
        assert_eq!(kept.current(), stored.current());
        let next = taken(&kept, &[by(&LAPTOP, &at(3, &[LAPTOP]))]);
        assert_eq!(next.current().len(), 1);
    }

    #[test]
    fn a_kernel_starts_from_its_own_lockets_declarations_alone() {
        let other = root(1).child(&LOCKET);
        let kept = vec![Envelope::seal(&at(1, &[]), &other)];
        let kept = Stored::kept(kept, &locket().id());
        assert_matches!(kept, Err(Unopened::Signature(_)));
    }
}
