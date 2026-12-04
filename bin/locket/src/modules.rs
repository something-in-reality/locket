//! [`Modules`]: the modules this binary's cargo features link, opened for a locket; their providers
//! and drivers beside the core's [`Existing`], and the features it was built without, which a
//! refusal names.

use std::sync::Arc;

use declaration::Locket;
use deploy::{Feature, Linked};
use identity::{Root, Seed};
use provider::{Existing, Sessions};

/// The modules' features, each with the kinds its drivers make, whether it links a provider,
/// and whether this build links it.
const FEATURES: [(Feature, bool); 2] = [
    (
        Feature {
            name: "accounts",
            kinds: &["google-cloud"],
            provides: true,
        },
        cfg!(feature = "accounts"),
    ),
    (
        Feature {
            name: "hypervisor",
            kinds: &["hypervisor"],
            provides: false,
        },
        cfg!(feature = "hypervisor"),
    ),
];

/// The modules this binary links, opened for one locket under the key.
#[derive(Debug)]
pub(crate) struct Modules<'r> {
    #[cfg(feature = "accounts")]
    accounts: (accounts::Accounts<'r>, accounts::Compute),
    #[cfg(feature = "hypervisor")]
    hypervisor: hypervisor::Hypervisor,
    #[cfg(not(feature = "accounts"))]
    root: std::marker::PhantomData<&'r Seed<Root>>,
}

impl<'r> Modules<'r> {
    /// Returns the modules of `locket`, its `accounts/` opened under `root`, a driver that acts
    /// on another host of the locket doing so through `sessions`.
    ///
    /// # Errors
    ///
    /// `accounts/` failing to read.
    pub(crate) fn open(
        locket: &Locket,
        root: &'r Seed<Root>,
        sessions: Arc<dyn Sessions>,
    ) -> anyhow::Result<Modules<'r>> {
        #[cfg(not(feature = "accounts"))]
        let _ = (locket, root);
        #[cfg(not(feature = "hypervisor"))]
        let _ = sessions;
        Ok(Modules {
            #[cfg(feature = "accounts")]
            accounts: {
                let opened = accounts::Accounts::open(&locket.accounts(), root)?;
                let compute = opened.compute(&provider::Locket {
                    name: locket.name().clone(),
                    id: locket.id(),
                });
                (opened, compute)
            },
            #[cfg(feature = "hypervisor")]
            hypervisor: hypervisor::Hypervisor::new(sessions),
            #[cfg(not(feature = "accounts"))]
            root: std::marker::PhantomData,
        })
    }

    /// Returns the providers and drivers of the modules, [`Existing`] among the drivers, and each
    /// feature the binary was built without.
    pub(crate) fn linked(&self) -> Linked<'_> {
        let mut linked = Linked {
            drivers: vec![&Existing],
            ..Linked::default()
        };
        #[cfg(feature = "accounts")]
        {
            linked.providers.push(&self.accounts.0);
            linked.drivers.push(&self.accounts.1);
        }
        #[cfg(feature = "hypervisor")]
        linked.drivers.push(&self.hypervisor);
        let unlinked = FEATURES.into_iter().filter(|(_, on)| !on);
        linked.unlinked.extend(unlinked.map(|(feature, _)| feature));
        linked
    }
}
