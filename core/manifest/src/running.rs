//! [`Locket::continues`]: the files checked against the declaration the hosts run.

use schema::declaration::Declaration;

use crate::{Error, Locket, Machine};

impl Locket {
    /// Checks that no disk goes because a line of a file differs from the declaration that runs: the
    /// database's, which has the events, or a machine's.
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
