//! [`Modules::linked`]: the providers and drivers of the modules this binary's cargo features link, beside
//! the core's [`Existing`], and the features it was built without, which a refusal names.

use deploy::{Feature, Linked};
use provider::Existing;

/// The modules' features, each with the kinds its drivers make, whether it links a provider,
/// and whether this build links it.
const FEATURES: [(Feature, bool); 1] = [(
    Feature {
        name: "hypervisor",
        kinds: &["hypervisor"],
        provides: false,
    },
    cfg!(feature = "hypervisor"),
)];

/// The modules this binary links, each made once.
#[derive(Debug, Default)]
pub(crate) struct Modules {
    #[cfg(feature = "hypervisor")]
    hypervisor: hypervisor::Hypervisor,
}

impl Modules {
    /// Returns the modules on this machine.
    pub(crate) fn new() -> Modules {
        Modules {
            #[cfg(feature = "hypervisor")]
            hypervisor: hypervisor::Hypervisor::new(),
        }
    }

    /// Returns the providers and drivers of the modules, [`Existing`] among the drivers, and each
    /// feature the binary was built without.
    pub(crate) fn linked(&self) -> Linked<'_> {
        let mut linked = Linked {
            drivers: vec![&Existing],
            ..Linked::default()
        };
        #[cfg(feature = "hypervisor")]
        linked.drivers.push(&self.hypervisor);
        let unlinked = FEATURES.into_iter().filter(|(_, on)| !on);
        linked.unlinked.extend(unlinked.map(|(feature, _)| feature));
        linked
    }
}
