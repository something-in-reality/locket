//! [`Locket::continues`]: the files checked against the declaration the hosts run, before a deploy
//! changes anything.

use std::collections::BTreeSet;

use schema::Name;
use schema::declaration::Declaration;

use crate::{Error, Locket};

impl Locket {
    /// Checks that a deploy of the locket keeps the database's one history, given `running`, the
    /// declaration the hosts run, if any, and the hosts that `responded` to the command.
    ///
    /// Once a declaration runs, the database's host is the running declaration's, whose disk has
    /// the locket's events. On the first deploy it is any host, but for a guest that does not
    /// respond: its Mac creates it only when it switches, which needs the database.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Moved`] for another host for the database than the running declaration's,
    /// and [`Error::Uncreated`] if no declaration runs and the database's host is a guest that did
    /// not respond.
    pub fn continues(
        &self,
        running: Option<&Declaration>,
        responded: &BTreeSet<Name>,
    ) -> Result<(), Error> {
        let Some(host) = &self.database else {
            return Ok(());
        };
        match (running, self.mac(host)) {
            (Some(running), _) if running.database != *host => Err(Error::Moved {
                from: running.database.clone(),
                to: host.clone(),
            }),
            (None, Some(mac)) if !responded.contains(host) => Err(Error::Uncreated {
                guest: host.clone(),
                mac: mac.clone(),
            }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_first_deploy_is_refused_while_the_databases_guest_does_not_respond() {
        let mut fixture = Fixture::new();
        fixture.locket().database = Some(ARM);
        let unguested = fixture.locket().clone();
        assert_matches!(unguested.continues(None, &BTreeSet::new()), Ok(()));
        fixture.host(&ARM).machine = Some(guest(MAC));
        let locket = fixture.locket();
        assert_matches!(
            locket.continues(None, &BTreeSet::new()),
            Err(Error::Uncreated { guest, mac }) if guest == ARM && mac == MAC
        );
        assert_matches!(locket.continues(None, &BTreeSet::from([ARM])), Ok(()));
    }

    #[test]
    fn the_database_keeps_its_host() {
        let mut fixture = Fixture::new();
        let running = fixture.declaration();
        let locket = fixture.locket();
        let responded = BTreeSet::new();
        assert_matches!(locket.continues(Some(&running), &responded), Ok(()));
        locket.database = Some(ARM);
        assert_matches!(
            locket.continues(Some(&running), &responded),
            Err(Error::Moved { from, to }) if from == EXETER && to == ARM
        );
    }
}
