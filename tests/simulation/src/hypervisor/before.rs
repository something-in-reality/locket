//! The app that the Macs of locket 3.1.0 have: it makes a guest itself, with labels, from an image on
//! its standard input. Its guests' directory is the same.

use std::io::{self, Read as _};

use serde_json::{Value, json};

use super::Hypervisor;
use crate::hosts::Hosts;
use crate::programs::Output;

impl Hypervisor {
    /// Runs `program` as the Mac of locket 3.1.0 does: `list --json`, `apply` of a guest that does not
    /// exist, and a `test` that finds no file.
    pub(super) fn run_before(
        &self,
        hosts: &Hosts,
        (program, words): (&str, &[&str]),
        input: &[u8],
    ) -> io::Result<Output> {
        Ok(match (program, words) {
            ("test", ["-e", _]) => Output::failed("", 1),
            ("hypervisor", ["list", "--json"]) => {
                let guests = self.guests().into_iter().map(|(name, config)| {
                    let file: toml::Table = config.parse().expect("the file that it wrote");
                    json!({
                        "name": name,
                        "running": true,
                        "memory": file["memory"],
                        "disk": file["disk_size"],
                        "labels": file["labels"],
                    })
                });
                Output::ok(guests.collect::<Value>().to_string())
            }
            (
                "hypervisor",
                [
                    "apply",
                    name,
                    "--json",
                    "--memory",
                    memory,
                    "--disk",
                    disk,
                    label,
                    "--image",
                    "-",
                ],
            ) => {
                let locket = label.strip_prefix("--label=locket=").expect("a label");
                let mut image = Vec::new();
                ruzstd::decoding::StreamingDecoder::new(input)
                    .map_err(io::Error::other)?
                    .read_to_end(&mut image)?;
                let config = format!(
                    "memory = \"{memory}\"\ndisk_size = \"{disk}\"\n\n[labels]\nlocket = \"{locket}\"\n"
                );
                self.make(name, &config)?;
                fs_err::write(self.directory.join(name).join("disk.raw"), image)?;
                self.start(hosts, name)?;
                Output::ok("[]")
            }
            _ => Output::failed("error: a command that the stand-in does not model", 2),
        })
    }
}
