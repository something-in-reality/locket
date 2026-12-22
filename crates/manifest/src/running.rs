//! [`Locket::continues`]: the files checked against the declaration the hosts run, before a deploy
//! changes anything.

use schema::declaration::Declaration;

use crate::{Error, Locket};

impl Locket {
    /// Checks that a deploy of the locket keeps the database's one history, given `running`, the
    /// declaration the hosts run, if any: its database's host has the locket's events on its disk.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Moved`] for another host for the database than the running declaration's.
    pub fn continues(&self, running: Option<&Declaration>) -> Result<(), Error> {
        match (running, &self.database) {
            (Some(running), Some(host)) if running.database != *host => Err(Error::Moved {
                from: running.database.clone(),
                to: host.clone(),
            }),
            _ => Ok(()),
        }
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
}
