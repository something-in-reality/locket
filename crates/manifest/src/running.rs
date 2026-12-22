//! [`Locket::continues`]: the files checked against the declaration the hosts run, before a deploy
//! changes anything.

use std::collections::BTreeSet;

use schema::Name;
use schema::declaration::Declaration;

use crate::{Error, Locket, Role};

impl Locket {
    /// Checks that a deploy of the locket reaches the database, given `running`, the declaration the
    /// hosts run, if any, and the hosts that `responded` to the command.
    ///
    /// On the locket's first deploy, with no `running` declaration, a guest is created only when
    /// its Mac switches, which needs the database. So a guest that is the database's host must have
    /// responded.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Uncreated`] for a guest that is the database's host and did not respond, if
    /// no declaration runs.
    pub fn continues(
        &self,
        running: Option<&Declaration>,
        responded: &BTreeSet<Name>,
    ) -> Result<(), Error> {
        if running.is_some() {
            return Ok(());
        }
        let uncreated = (self.hosts.iter())
            .filter(|(name, host)| {
                host.roles.contains(&Role::Database) && !responded.contains(*name)
            })
            .find_map(|(name, host)| Some((name, &host.guest.as_ref()?.host)));
        match uncreated {
            Some((guest, mac)) => Err(Error::Uncreated {
                guest: guest.clone(),
                mac: mac.clone(),
            }),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use crate::fixture::*;
    use crate::*;
    use bytesize::ByteSize;

    #[test]
    fn a_first_deploy_is_refused_while_a_guest_of_the_database_does_not_respond() {
        let mut fixture = Fixture::new();
        let running = fixture.declaration();
        let arm = fixture.host(&ARM);
        arm.roles.insert(Role::Database);
        arm.guest = Some(Guest {
            host: MAC,
            memory: ByteSize::gib(4),
            disk: ByteSize::gib(20),
        });
        let locket = fixture.locket();
        assert_matches!(
            locket.continues(None, &BTreeSet::new()),
            Err(Error::Uncreated { guest, mac }) if guest == ARM && mac == MAC
        );
        assert_matches!(locket.continues(None, &BTreeSet::from([ARM])), Ok(()));
        let unguested = Fixture::new().locket().clone();
        assert_matches!(unguested.continues(None, &BTreeSet::new()), Ok(()));
        assert_matches!(locket.continues(Some(&running), &BTreeSet::new()), Ok(()));
    }
}
