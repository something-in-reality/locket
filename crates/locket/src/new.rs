//! `locket new` and `locket app new`, whose files are part of this program.

use std::{env, fs, path::Path};

use anyhow::{Context, Result};
use locket_core::HostName;
use tokio::process::Command;

use crate::{key, nix};

const LOCKET: [(&str, &str); 4] = [
    ("flake.nix", include_str!("new/flake.nix")),
    ("modules/base.nix", include_str!("new/base.nix")),
    ("modules/laptop/default.nix", include_str!("new/host.nix")),
    ("users/alice.nix", include_str!("../../../example/users/alice/default.nix")),
];

const APP: [(&str, &str); 9] = [
    (".gitignore", "/target\n/result\n"),
    ("Cargo.lock", include_str!("../../../example/connections/Cargo.lock")),
    ("Cargo.toml", include_str!("../../../example/connections/Cargo.toml")),
    ("flake.nix", include_str!("../../../example/connections/flake.nix")),
    ("src/lib.rs", include_str!("../../../example/connections/src/lib.rs")),
    ("wit/connections.wit", include_str!("../../../example/connections/wit/connections.wit")),
    ("wit/deps/events.wit", include_str!("../../../wit/events.wit")),
    ("wit/deps/host.wit", include_str!("../../../wit/host.wit")),
    ("wit/deps/log.wit", include_str!("../../../wit/log.wit")),
];

/// Creates a locket in the new directory `name`. Its host is this machine, which stores the log.
pub(crate) async fn locket(name: &str) -> Result<()> {
    let user = env::var("USER").context("there is no name of a user: set `USER`")?;
    let host = rustix::system::uname().nodename().to_string_lossy().to_lowercase();
    let host = host.split('.').next().unwrap_or_default().parse::<HostName>()?.to_string();
    let platform = format!("{}-{}", env::consts::ARCH, env::consts::OS.replace("macos", "darwin"));
    // The installer of NixOS writes the release into this file.
    let present = fs::read_to_string("/etc/nixos/configuration.nix").unwrap_or_default();
    let version = present.split_once("stateVersion = \"").and_then(|it| it.1.split_once('"'));
    let version = ("27.05", version.map_or("27.05", |it| it.0));
    let names = [("alice", &*user), ("laptop", &host), ("aarch64-linux", &platform), version];
    create(name, &LOCKET, &names)?;
    let hardware = Command::new("nixos-generate-config").arg("--show-hardware-config").output();
    // Only NixOS has the program.
    let hardware = hardware.await.map_or_else(|_| b"{ }\n".to_vec(), |output| output.stdout);
    fs::write(format!("{name}/modules/{host}/hardware.nix"), hardware)?;
    nix::git(&["init", "--quiet", name]).await?;
    nix::git(&["-C", name, "add", "."]).await?;
    key::root()?;
    println!(
        "`{name}` has the host `{host}`, which is this machine. Move its present configuration into
`modules/{host}`, check `system.stateVersion` there, and commit the files. Then, in `{name}`:\n
  locket key {host} | sudo install -D -m 600 /dev/stdin /boot/loader/credentials/locket-host.cred
  nixos-rebuild switch --install-bootloader --sudo --flake .#{host}"
    );
    Ok(())
}

/// Creates an app that handles an event type in the new directory `name`.
pub(crate) async fn app(name: &str) -> Result<()> {
    create(name, &APP, &[("connections", name)])?;
    // Nix ignores what Git does not track in a repository.
    drop(nix::git(&["add", "--intent-to-add", name]).await);
    println!(
        "`{name}` is a copy of the example `connections`. Add it to the `flake.nix` of your locket:\n
  inputs.{name}.url = \"path:./{name}\";
  inputs.{name}.inputs.locket.follows = \"locket\";\n
  apps.{name} = {{ hosts = [ \"<host>\" ]; }};"
    );
    Ok(())
}

/// Writes files into a new directory, with each of `names` replaced.
fn create(directory: &str, files: &[(&str, &str)], names: &[(&str, &str)]) -> Result<()> {
    fs::create_dir(directory).with_context(|| format!("`{directory}`"))?;
    let rename =
        |text: &str| names.iter().fold(text.to_owned(), |text, (from, to)| text.replace(from, to));
    for (file, text) in files {
        let file = Path::new(directory).join(rename(file));
        fs::create_dir_all(file.parent().context("the file has a directory")?)?;
        fs::write(file, rename(text))?;
    }
    Ok(())
}
