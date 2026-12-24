//! [`Locket::continues`]: the files checked against the declaration the hosts run.

use schema::Name;
use schema::declaration::{self, Declaration};

use crate::{Error, Locket};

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
            let machine = declaration::machine(name);
            let places = running.resources.iter().flat_map(|(provider, places)| {
                let has = places.iter().filter(|(_, it)| it.contains_key(&machine));
                has.map(move |(place, _)| (provider, place))
            });
            let same = |at: &(&Name, &String)| {
                let machine = host.machine.as_ref();
                machine.is_some_and(|it| (&it.provider, &it.place) == *at)
            };
            if let Some((provider, place)) = places.into_iter().find(|at| !same(at)) {
                return Err(Error::Remade {
                    host: name.clone(),
                    place: format!("{provider} {place}"),
                });
            }
        }
        Ok(())
    }
}
