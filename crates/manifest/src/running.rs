//! [`Locket::continues`]: the files checked against the declaration the hosts run.

use schema::declaration::Declaration;

use crate::{Error, Locket, Machine};

impl Locket {
    /// Checks that a deploy of the locket deletes no disk because a line of a file differs, given
    /// `running`, the declaration the hosts run, if any: its database's host has the locket's events on
    /// its disk, and the machine of each of its hosts has the host's.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Moved`] for another host for the database than the running declaration's, and
    /// [`Error::Remade`] for a host whose machine is no longer made, or is made by another component or
    /// in another place.
    pub(crate) fn continues(&self, running: Option<&Declaration>) -> Result<(), Error> {
        let Some(running) = running else {
            return Ok(());
        };
        if let Some(host) = self
            .database
            .as_ref()
            .filter(|host| **host != running.database)
        {
            return Err(Error::Moved {
                from: running.database.clone(),
                to: host.clone(),
            });
        }
        for (name, host) in &self.hosts {
            let had = running.hosts.get(name);
            let Some(had) = had.and_then(|had| had.machine.as_ref()) else {
                continue;
            };
            let same = |machine: &Machine| {
                (&machine.vendor, machine.at.place()) == (&had.provider, had.place.as_str())
            };
            if !host.machine.as_ref().is_some_and(same) {
                return Err(Error::Remade {
                    host: name.clone(),
                    place: format!("{} {}", had.provider, had.place),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn the_database_keeps_its_host() {
        let mut fixture = Fixture::new();
        let running = fixture.declaration();
        let locket = fixture.locket();
        assert_matches!(locket.continues(None), Ok(()));
        assert_matches!(locket.continues(Some(&running)), Ok(()));
        locket.database = Some(ARM);
        assert_matches!(
            locket.continues(Some(&running)),
            Err(Error::Moved { from, to }) if from == EXETER && to == ARM
        );
    }

    #[test]
    fn a_host_keeps_the_machine_that_was_made_for_it() {
        let mut fixture = Fixture::new();
        fixture.host(&ARM).machine = Some(guest(MAC));
        let running = fixture.declaration();
        for other in [None, Some(cloud()), Some(guest(EXETER))] {
            fixture.host(&ARM).machine = other;
            assert_matches!(
                fixture.locket().continues(Some(&running)),
                Err(Error::Remade { host, place }) if host == ARM && place == "hypervisor mac"
            );
        }
        fixture.host(&ARM).machine = Some(guest(MAC));
        assert_matches!(fixture.locket().continues(Some(&running)), Ok(()));
        fixture.locket().hosts.remove(&ARM);
        assert_matches!(fixture.locket().continues(Some(&running)), Ok(()));
    }
}
