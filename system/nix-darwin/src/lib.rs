//! `nix-darwin`: switches a Mac to its declared system, and places its files, a guest's credential among them.
//! Beside that it publishes its backups.

mod backup;

use std::collections::BTreeMap;

use controller::{Change, Controller, Facts, Permit, Resources};
use host::{Need, State, Step, Wanted, trial};
use locket::schema::nix::{NIX_DARWIN, SYSTEM, Systems};
use locket::schema::setting::HOST;
use locket::schema::{self, Name};
use locket::{Declared, setting};

controller::export!(Darwin::here()?, backup::publishing(setting(HOST)?));

struct Darwin {
    host: Name,
}

impl Darwin {
    fn here() -> locket::Result<Darwin> {
        Ok(Darwin {
            host: setting(HOST)?,
        })
    }
}

impl Controller for Darwin {
    type Place = ();
    type Wanted = Wanted;
    type State = State<Systems>;
    /// Its own is the switch.
    type Step = Step<Need>;

    async fn wanted(
        &self,
        declared: &Declared,
        _: &Facts,
    ) -> schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(declared, &NIX_DARWIN, &self.host).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn open(&self, _: &str) -> schema::Result<()> {
        Ok(())
    }

    async fn find(&self, _: &(), wanted: &Wanted) -> schema::Result<Resources<State<Systems>>> {
        let own = [(SYSTEM, trial::found().await?)];
        Ok(host::find(wanted, own).await?)
    }

    /// Returns the switch last, so that a system starts with its files.
    fn plan(
        wanted: &Wanted,
        found: &Resources<State<Systems>>,
    ) -> Vec<Change<State<Systems>, Step<Need>>> {
        let mut changes = host::files(wanted, found);
        let system = found.get(SYSTEM).map(|found| &found.state);
        let (Some(need), Some(State::Own(systems))) = (&wanted.system, system) else {
            return changes;
        };
        let to = State::Own(Systems::of(&need.system.path));
        changes.extend(host::switch(need, systems, to, [Step::Own(need.clone())]));
        changes
    }

    async fn make(&self, _: &(), step: &Step<Need>, _: &Permit) -> schema::Result<()> {
        if let Some(need) = host::make(step).await? {
            trial::switch(need, false, &NIX_DARWIN).await?;
        }
        Ok(())
    }
}
