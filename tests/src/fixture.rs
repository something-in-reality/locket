//! The values the tests build their lockets and requests from, beside the canonical locket
//! ([`crate::locket`]).

use cli::Verb;
use manifest::Locket;
use schema::declaration::Platform;
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Name, Placement, Site, native};
use serde_json::json;

/// The canonical locket's hosts.
pub const HOSTS: [Name; 3] = [LAPTOP, GUEST, CLOUD];

/// The `component.toml` of an app that configures only its memory.
pub const PLAIN: &str = "memory = \"64 MiB\"\n";

/// The `component.toml` of the guest `run`, granted its directory.
pub const RUNS: &str = r#"
memory = "64 MiB"

[grants]
state = true
"#;

/// The guest of `laptop` in [`guested`].
pub const VM: Name = Name::from_static("vm");

/// Returns the component `component` on `host`.
///
/// # Panics
///
/// Panics if `component` is not a name.
#[must_use]
pub fn placed(component: &str, host: Name) -> Placement {
    Placement {
        component: component.parse().expect("a component's name"),
        site: Site::Host(host),
    }
}

/// Returns the kernel of `host`.
#[must_use]
pub fn kernel(host: Name) -> Placement {
    Placement {
        component: native::KERNEL,
        site: Site::Host(host),
    }
}

/// Returns `locket deploy --yes`.
#[must_use]
pub fn deploy() -> Verb {
    Verb::Deploy {
        locket: None,
        yes: true,
    }
}

/// Returns the canonical locket with its edge, `cloud`, on a machine that a person installs.
///
/// # Panics
///
/// Panics if the canonical locket has no host `cloud`.
#[must_use]
pub fn installed() -> Locket {
    let mut locket = crate::locket();
    locket.hosts.get_mut(&CLOUD).expect("cloud").machine = None;
    locket
}

/// Returns the canonical locket with [`VM`], a guest of `laptop`, which the Mac's hypervisor
/// creates when the Mac switches to a system that configures it.
#[must_use]
pub fn guested() -> Locket {
    let mut locket = crate::locket();
    let mut vm = crate::host(Platform::Aarch64Linux, []);
    vm.guest = Some(crate::guest(json!({
        "host": "laptop", "memory": "4GiB", "disk": "20GiB",
    })));
    locket.hosts.insert(VM, vm);
    locket
}
