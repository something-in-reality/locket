//! `locket new` and `locket app new`, whose files are part of this program.

use std::{env, fs, path::Path};

use anyhow::{Context, Result};
use locket_core::HostName;
use tokio::process::Command;

use crate::{key, nix};

const LOCKET: [(&str, &str); 3] = [
    ("flake.nix", include_str!("new/flake.nix")),
    ("modules/base.nix", include_str!("new/base.nix")),
    ("users/alice.nix", include_str!("../../../example/users/alice/default.nix")),
];

const APP: [(&str, &str); 5] = [
    ("Cargo.lock", include_str!("../../../example/comments/Cargo.lock")),
    ("Cargo.toml", include_str!("../../../example/comments/Cargo.toml")),
    ("flake.nix", include_str!("../../../example/comments/flake.nix")),
    ("src/lib.rs", include_str!("../../../example/comments/src/lib.rs")),
    ("wit/comments.wit", include_str!("../../../example/comments/wit/comments.wit")),
];

/// Creates a locket in the new directory `name`. Its host is this machine, which stores the log.
pub(crate) async fn locket(name: &str) -> Result<()> {
    let user = env::var("USER").context("there is no name of a user: set `USER`")?;
    let host = rustix::system::uname().nodename().to_string_lossy().to_lowercase();
    let host = host.split('.').next().unwrap_or_default().parse::<HostName>()?.to_string();
    let platform = format!("{}-{}", env::consts::ARCH, env::consts::OS.replace("macos", "darwin"));
    create(name, &LOCKET, &[("alice", &user), ("laptop", &host), ("aarch64-linux", &platform)])?;
    let hardware = Command::new("nixos-generate-config").arg("--show-hardware-config").output();
    // Only NixOS has the program.
    let hardware = hardware.await.map_or_else(|_| b"{ }\n".to_vec(), |output| output.stdout);
    fs::write(format!("{name}/modules/hardware.nix"), hardware)?;
    nix::git(&["init", "--quiet", name]).await?;
    nix::git(&["-C", name, "add", "."]).await?;
    key::root()?;
    println!(
        "`{name}` has the host `{host}`, which is this machine. Commit the files, and start it once.
This replaces the configuration that the machine has now:\n
  locket key {host} | sudo install -D -m 600 /dev/stdin /boot/loader/credentials/locket-host.cred
  nixos-rebuild switch --install-bootloader --sudo --flake .#{host}"
    );
    Ok(())
}

/// Creates an app that answers web requests in the new directory `name`.
pub(crate) async fn app(name: &str) -> Result<()> {
    create(name, &APP, &[("\"comments\"", &format!("\"{name}\""))])?;
    // Nix ignores what Git does not track in a repository.
    drop(nix::git(&["add", "--intent-to-add", name]).await);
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
