//! [`Locket::continues`]: the files checked against the declaration the hosts run.

use schema::Name;
use schema::declaration::{self, Declaration};

use crate::{Error, Locket};

impl Locket {
    /// Checks that no machine's disk goes because a line of a file differs from the declaration that
    /// runs.
    pub(crate) fn continues(&self, running: Option<&Declaration>) -> Result<(), Error> {
        let Some(running) = running else {
            return Ok(());
        };
        for (name, host) in &self.hosts {
            let machine = declaration::machine(name);
            let places = running.resources.iter().flat_map(|(provider, made)| {
                let has = made
                    .places
                    .iter()
                    .filter(|(_, it)| it.contains_key(&machine));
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
