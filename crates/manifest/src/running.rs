//! [`Locket::continues`]: the files checked against the declaration the hosts run, before a deploy
//! changes anything.

use std::collections::BTreeSet;

use schema::Name;
use schema::declaration::Declaration;

use crate::{Error, Host, Locket, Role};

impl Locket {
    /// Checks that a deploy of the locket keeps the database's one history, given `running`, the
    /// declaration the hosts run, if any, and the hosts that `responded` to the command.
    ///
    /// On the locket's first deploy, with no `running` declaration, the database begins only once
    /// its host and every replica respond, and a guest is created only when its Mac switches,
    /// which needs the database. So each guest that is the database's host or a replica must have
    /// responded. Once a declaration runs, the database's host must be the running declaration's
    /// or one of its replicas, whose store follows the primary's: any other host holds none of
    /// the primary's events, or another history.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Uncreated`] for a guest that is the database's host or a replica and did
    /// not respond, if no declaration runs, and [`Error::Unreplicated`] for a database's host
    /// that is neither the running declaration's nor one of its replicas.
    pub fn continues(
        &self,
        running: Option<&Declaration>,
        responded: &BTreeSet<Name>,
    ) -> Result<(), Error> {
        match running {
            None => self.begins(responded),
            Some(running) => self.follows(running),
        }
    }

    /// Checks that the database can begin: each guest that is its host or a replica is in
    /// `responded`.
    fn begins(&self, responded: &BTreeSet<Name>) -> Result<(), Error> {
        let member = |host: &Host| {
            [Role::Database, Role::Replica]
                .iter()
                .any(|role| host.roles.contains(role))
        };
        let uncreated = (self.hosts.iter())
            .filter(|(name, host)| member(host) && !responded.contains(*name))
            .find_map(|(name, host)| Some((name, &host.guest.as_ref()?.host)));
        match uncreated {
            Some((guest, mac)) => Err(Error::Uncreated {
                guest: guest.clone(),
                mac: mac.clone(),
            }),
            None => Ok(()),
        }
    }

    /// Checks that the database's host is `running`'s or one of its replicas.
    fn follows(&self, running: &Declaration) -> Result<(), Error> {
        let moved = (self.with(Role::Database))
            .find(|host| **host != running.database && !running.replicas.contains(host));
        match moved {
            Some(host) => Err(Error::Unreplicated {
                from: running.database.clone(),
                to: host.clone(),
            }),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use bytesize::ByteSize;
    use schema::declaration::Declaration;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_first_deploy_is_refused_while_a_guest_of_the_database_does_not_respond() {
        let mut fixture = Fixture::new();
        let running = fixture.declaration();
        let arm = fixture.host(&ARM);
        arm.roles.insert(Role::Replica);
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

    #[test]
    fn a_deploy_that_moves_the_database_to_a_host_that_is_not_its_replica_is_refused() {
        let mut fixture = Fixture::new();
        let running = fixture.declaration();
        fixture.host(&EXETER).roles.remove(&Role::Database);
        fixture.host(&ARM).roles.insert(Role::Database);
        let locket = fixture.locket().clone();
        assert_matches!(
            locket.continues(Some(&running), &BTreeSet::new()),
            Err(Error::Unreplicated { from, to }) if from == EXETER && to == ARM
        );
        assert_matches!(locket.continues(None, &BTreeSet::new()), Ok(()));
        let replicated = Declaration {
            replicas: vec![ARM],
            ..running.clone()
        };
        assert_matches!(
            locket.continues(Some(&replicated), &BTreeSet::new()),
            Ok(())
        );
        let unmoved = Fixture::new().locket().clone();
        assert_matches!(unmoved.continues(Some(&running), &BTreeSet::new()), Ok(()));
    }
}
