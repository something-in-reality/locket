//! The values the tests build their lockets and requests from, beside the canonical locket
//! ([`crate::locket`]).

use std::assert_matches;

use cli::{Exit, Refusal, Verb};
use manifest::Locket;
use schema::declaration::{Declaration, Platform};
use schema::nix::Switch;
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Name, Placement, Site, native};
use serde_json::json;
use simulation::Boot;

use crate::Sim;

/// The canonical locket's hosts.
pub const HOSTS: [Name; 3] = [LAPTOP, GUEST, CLOUD];

/// The `component.toml` of an app that configures only its memory.
pub const PLAIN: &str = "memory = \"64 MiB\"\n";

/// The `component.toml` of the guest `run`, connected for its directory.
pub const RUNS: &str = r#"
memory = "64 MiB"

[connect]
"filesystem/preopens" = ["/state"]
"#;

/// The `component.toml` of the guest `verifier`, connected to `prover`.
pub const VERIFIES: &str = r#"
memory = "64 MiB"

[connect]
"prover/prover" = ["*"]
"#;

/// The flake of the guest `probe`, which calls each import that a connection limits.
pub const PROBE: &str = "github:test/probe";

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

/// Returns the `component.toml` of the guest `probe`, connected as `connect`, the lines of its
/// `[connect]` table, says. It lists each other import of locket's with no name.
#[must_use]
pub fn probing(connect: &str) -> String {
    let imports = [
        "database/read",
        "database/write",
        "key/derive",
        "key/open",
        "key/token",
    ];
    let unused = imports.map(|import| format!("\"{import}\" = "));
    let unused = unused.iter().filter(|line| !connect.contains(&**line));
    let unused: String = unused.map(|line| format!("{line}[]\n")).collect();
    format!("{PLAIN}\n[connect]\n{unused}{connect}\n")
}

/// Returns `locket` with each app of `apps`, given as its name and its hosts.
///
/// # Panics
///
/// Panics if an app's name is not a name.
#[must_use]
pub fn with_apps(mut locket: Locket, apps: &[(&str, &[Name])]) -> Locket {
    for (name, hosts) in apps {
        let name = name.parse().expect("an app's name");
        locket
            .apps
            .insert(name, crate::app(hosts.iter().cloned(), []));
    }
    locket
}

/// Starts `locket` with the app `probe` on `host`, of [`PROBE`], whose `component.toml` is
/// `component`. Returns the simulation and the probe.
pub async fn probed(locket: Locket, host: Name, component: &str) -> (Sim, Placement) {
    let sim = Sim::builder(locket).probe(&host, component).start().await;
    (sim, placed("probe", host))
}

/// Hands `host` the running declaration at the next serial, edited by `edit`, such as into one
/// the files cannot state.
///
/// # Panics
///
/// Panics if `host`'s kernel does not accept it.
pub async fn hand(sim: &Sim, host: &Name, edit: impl FnOnce(&mut Declaration)) {
    let handed = sim.edited(|declaration| {
        declaration.serial += 1;
        edit(declaration);
    });
    let handed = sim.operator().call(&kernel(host.clone()), handed).await;
    assert_matches!(handed, Ok(_));
}

/// Changes a module of `host` and deploys. Returns how the deploy ended and, once it has ended,
/// `host`'s switch to the signed declaration.
pub async fn switch(sim: &Sim, host: &Name) -> (Result<Exit, Refusal>, Switch) {
    sim.change(host);
    let deployed = sim.run(deploy()).await;
    let switch = sim.ended::<Switch>(host, sim.declaration().serial).await;
    (deployed.exit, switch)
}

/// Returns the kernel of `host`.
#[must_use]
pub fn kernel(host: Name) -> Placement {
    Placement {
        component: native::KERNEL,
        site: Site::Host(host),
    }
}

/// Returns what a system with another Linux kernel than the stand-in's systems boots, so a host
/// restarts to switch to it.
#[must_use]
pub fn newer() -> Boot {
    Boot {
        kernel: "/nix/store/c-linux-7.3.7/bzImage".to_owned(),
        ..Boot::default()
    }
}

/// Returns `locket diff`.
#[must_use]
pub fn diff() -> Verb {
    Verb::Diff {
        locket: None,
        expect: None,
        offline: false,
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
