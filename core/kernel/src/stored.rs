//! The declarations that a kernel stores: the newest, which it runs, and those that others need to follow to it.

use std::sync::Arc;

use identity::{Id, Locket};
use schema::declaration::{Declaration, Envelope, Signed, Signer, Unopened};

/// The declarations a kernel stores. It hands on each as it was handed it, with what this release does not know of it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stored {
    /// Those before the newest that a kernel which runs an older one follows to it, oldest first.
    before: Vec<Signed>,
    /// The newest, as signed and as read.
    newest: Option<(Signed, Arc<Declaration>)>,
}

impl Stored {
    /// Returns what a kernel makes of `kept`, which its host has on disk, in any order. A person may have put them
    /// there, so what the locket's key signed is checked. One that this release does not read is left out: a
    /// release before the first whose declarations every other reads has made it.
    pub(crate) fn kept(mut kept: Vec<Signed>, locket: &Id<Locket>) -> Result<Stored, Unopened> {
        kept.sort_by(|one, other| one.envelope.order().cmp(&other.envelope.order()));
        let mut stored = Stored::default();
        for signed in kept {
            if signed.envelope.signer.is_none() {
                signed.envelope.verify(locket, None)?;
            }
            if let Ok(declaration) = signed.read()
                && stored.is_older(&signed.envelope)
            {
                stored.add(signed, declaration);
            }
        }
        Ok(stored)
    }

    /// Returns what the kernel stores once it is handed `handed`, oldest first, or `None` if it
    /// takes none of them. Each newer one is checked against the newest that it stores by then.
    pub(crate) fn take(
        &self,
        handed: Vec<Signed>,
        locket: &Id<Locket>,
    ) -> Result<Option<Stored>, Unopened> {
        let (mut stored, mut taken, mut refused) = (self.clone(), false, None);
        for signed in handed {
            if !stored.is_older(&signed.envelope) {
                continue;
            }
            let before = stored.newest.as_ref().map(|(_, before)| &**before);
            match signed.open(locket, before) {
                Ok(declaration) => stored.add(signed, declaration),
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

    fn is_older(&self, than: &Envelope) -> bool {
        self.newest().is_none_or(|newest| than.newer(newest))
    }

    /// Adds `signed`, the newest, which says `declaration`.
    fn add(&mut self, signed: Signed, declaration: Declaration) {
        self.before
            .extend(self.newest.take().map(|(signed, _)| signed));
        let needed = match &signed.envelope.signer {
            None => 0,
            Some(signer) => needed(&self.before, signer),
        };
        self.before.truncate(needed);
        self.newest = Some((signed, Arc::new(declaration)));
    }

    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.newest
            .as_ref()
            .map(|(_, declaration)| Arc::clone(declaration))
    }

    pub(crate) fn newest(&self) -> Option<&Envelope> {
        self.newest.as_ref().map(|(signed, _)| &signed.envelope)
    }

    /// Returns every declaration, oldest first, as another kernel is handed them.
    pub(crate) fn all(&self) -> Vec<Signed> {
        let newest = self.newest.iter().map(|(signed, _)| signed);
        self.before.iter().chain(newest).cloned().collect()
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
    use schema::test::{CLOUD, LAPTOP, LOCKET, VM, root};

    use super::*;

    fn locket() -> Seed<Locket> {
        root(0).child(&LOCKET)
    }

    fn at(serial: u64, hosts: &[Name]) -> Declaration {
        let mut declaration = Declaration {
            serial,
            ..Declaration::default()
        };
        for host in hosts {
            let host = declaration.hosts.get_mut(host).expect("a host");
            host.users.insert("user".parse().expect("a user"));
        }
        declaration
    }

    fn by(host: &Name, declaration: &Declaration) -> Signed {
        let signer = Signer {
            user: "user".parse().expect("a user"),
            host: host.clone(),
        };
        let seed: Seed<Host> = locket().child(host);
        let Signed { envelope, body } = Signed::draft(declaration, None);
        let envelope = envelope.sign(Some(signer), &seed);
        Signed { envelope, body }
    }

    fn taken(stored: &Stored, handed: &[Signed]) -> Stored {
        let taken = stored.take(handed.to_vec(), &locket().id());
        taken.expect("they open").expect("one is newer")
    }

    fn serials(stored: &Stored) -> Vec<u64> {
        let all = stored.all().into_iter();
        all.map(|signed| signed.envelope.serial).collect()
    }

    #[test]
    fn a_kernel_takes_the_newest_declaration_alone() {
        let first = Envelope::seal(&at(1, &[LAPTOP, CLOUD]), &locket());
        let stored = taken(&Stored::default(), std::slice::from_ref(&first));
        let one = by(&LAPTOP, &at(2, &[LAPTOP, CLOUD]));
        let two = by(&CLOUD, &at(2, &[LAPTOP, CLOUD, VM]));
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
        let second = by(&LAPTOP, &at(2, &[LAPTOP, VM]));
        let third = by(&VM, &at(3, &[LAPTOP, VM]));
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
        let users = [LAPTOP, VM];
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
    fn a_kernel_starts_from_the_newest_that_it_reads_of_its_own_and_of_what_a_person_put_there() {
        let made = |serial: u64| Envelope::seal(&at(serial, &[LAPTOP]), &locket());
        let mut unreadable = made(9);
        unreadable.body = vec![0];
        unreadable.envelope.digest = schema::database::Hash::of(&unreadable.body).0.to_vec();
        unreadable.envelope = unreadable.envelope.sign(None, &locket());
        let kept = Stored::kept(
            vec![made(2), unreadable.clone(), made(3), made(1)],
            &locket().id(),
        );
        let kept = kept.expect("this locket's");
        assert_eq!(serials(&kept), [3]);
        let refused = kept.take(vec![unreadable], &locket().id());
        assert_matches!(refused, Err(Unopened::Decode(_)));
    }

    #[test]
    fn a_kernel_starts_from_its_own_lockets_declarations_alone() {
        let other = root(1).child(&LOCKET);
        let kept = vec![Envelope::seal(&at(1, &[]), &other)];
        let kept = Stored::kept(kept, &locket().id());
        assert_matches!(kept, Err(Unopened::Signature(_)));
    }
}
