//! A claimed derivation realised: built through nix against the host's cache, its outputs copied
//! to the cache, and the file `component.wasm` of its output `out` written to the container
//! `locket:component@1`.
//!
//! Every event the builder publishes of the run is conditional on the one it published before
//! ([`Held`]), so a claim taken over publishes nothing more.

use std::collections::BTreeMap;

use locket::Hash;
use locket::blob::{COMPONENT, Object};
use locket::guest::{Container, Topic};
use locket::nix::{Run, State, StorePath};
use nix_store::log::Building;
use nix_store::proc::{self, Child};
use nix_store::reconcile::report;
use nix_store::{Cache, Error, Result};
use serde::Deserialize;
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wit_bindgen::StreamResult;

/// The output whose file [`FILE`] is a component's WebAssembly.
pub const OUT: &str = "out";

/// The file of the output [`OUT`] that holds a component's WebAssembly.
pub const FILE: &str = "component.wasm";

/// The directory of the store, which the component's grant reads.
pub const STORE: &str = "/nix/store";

/// The bytes one read of a file asks for.
const READ: usize = 64 * 1024;

/// Returns the arguments of `nix` that realise every output of `derivation`, substituting the
/// derivation and what it needs from `cache` alone, and print the outputs as JSON.
pub fn arguments(cache: Cache, derivation: &StorePath) -> Vec<String> {
    let head = ["build", "--no-link", "--json"].map(str::to_owned);
    let installable = format!("{derivation}^*");
    head.into_iter()
        .chain(cache.substitute())
        .chain([installable])
        .collect()
}

/// One realisation as `nix build --json` prints it.
#[derive(Debug, Deserialize)]
struct Realised {
    outputs: BTreeMap<String, String>,
}

/// Returns the outputs `nix build --json` printed, by name.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where the output is not nix's JSON, or names no store path.
pub fn outputs(json: &[u8]) -> Result<BTreeMap<String, StorePath>> {
    let invalid = || Error::Invalid {
        what: "nix build output",
        value: String::from_utf8_lossy(json).into_owned(),
    };
    let realised: Vec<Realised> = serde_json::from_slice(json).map_err(|_| invalid())?;
    let outputs = realised.into_iter().flat_map(|realised| realised.outputs);
    outputs
        .map(|(name, path)| -> Result<(String, StorePath)> {
            Ok((name, path.parse().map_err(|_| invalid())?))
        })
        .collect()
}

/// Returns the name of the object the file [`FILE`] of the output `out` is written as: the
/// output's name in the store, as a `.wasm` file.
pub fn object(out: &StorePath) -> String {
    let name = out.0.strip_prefix("/nix/store/").unwrap_or(&out.0);
    format!("{name}.wasm")
}

/// A build's progress as the builder publishes it: how many derivations of the closure it has
/// built, and the newest line of their logs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    built: u64,
    line: String,
}

impl Progress {
    /// Takes in what the build reported, and returns whether the derivations built changed.
    pub fn read(&mut self, building: Building) -> bool {
        match building {
            Building::Progress(builds) => {
                let changed = builds.done != self.built;
                self.built = builds.done;
                changed
            }
            Building::Line(line) => {
                self.line = line;
                false
            }
        }
    }

    /// Returns the run's state while the builder on `host` builds.
    pub fn state(&self, host: &str) -> State {
        State::Building {
            host: host.to_owned(),
            built: self.built,
            line: self.line.clone(),
        }
    }
}

/// The run of a derivation this builder has claimed: the event it published last, which the next
/// is conditional on.
#[derive(Debug)]
pub struct Held {
    runs: Topic<Run>,
    run: Run,
    lost: bool,
}

impl Held {
    /// Returns the claim whose event is `run`.
    pub fn new(runs: Topic<Run>, run: Run) -> Held {
        Held {
            runs,
            run,
            lost: false,
        }
    }

    /// Publishes `state` as the run's, where the run's newest event is still the one this builder
    /// published last; returns whether it was.
    ///
    /// # Errors
    ///
    /// Returns the error of reading or publishing the run.
    pub async fn publish(&mut self, state: State) -> locket::Result<bool> {
        if self.lost {
            return Ok(false);
        }
        let cas = self.runs.cas(&self.run.derivation).await?;
        let next = Run {
            derivation: self.run.derivation.clone(),
            state,
        };
        self.lost = cas.current() != Some(&self.run) || self.runs.swap(cas, &next).await?.is_err();
        if !self.lost {
            self.run = next;
        }
        Ok(!self.lost)
    }
}

/// Realises `derivation` on the builder `host` against `cache`, publishing its progress through
/// `held`, and returns its run's outcome: [`State::Built`], or [`State::Failed`] with what nix
/// reported where a step fails for good.
///
/// # Errors
///
/// Returns a failure that may pass ([`Error::is_transient`]).
pub async fn realise(
    cache: Cache,
    host: &str,
    derivation: &StorePath,
    held: &mut Held,
) -> Result<State> {
    match built(cache, host, derivation, held).await {
        Err(error) if !error.is_transient() => Ok(State::Failed {
            host: host.to_owned(),
            reason: match error {
                Error::Exited { cause, .. } if !cause.is_empty() => cause,
                error => report(&error),
            },
        }),
        built => built,
    }
}

/// Builds `derivation`, copies its outputs to `cache`, and writes the component its output
/// [`OUT`] holds.
async fn built(cache: Cache, host: &str, derivation: &StorePath, held: &mut Held) -> Result<State> {
    let mut child = Child::spawn(proc::nix(arguments(cache, derivation))).await?;
    let mut progress = Progress::default();
    while let Some(building) = child.next().await {
        if progress.read(building)
            && let Err(error) = held.publish(progress.state(host)).await
        {
            eprintln!("progress of `{derivation}` not published: {error}");
        }
    }
    let outputs = outputs(&child.wait().await?)?;
    proc::output(proc::nix(cache.publish(outputs.values()))).await?;
    let component = match outputs.get(OUT) {
        Some(out) => component(out).await?,
        None => None,
    };
    Ok(State::Built {
        outputs: outputs.into_values().collect(),
        component,
    })
}

/// Writes the file [`FILE`] of `out` as the object [`object`] of the container
/// [`COMPONENT`], and returns it; `None` where `out` holds no such file.
async fn component(out: &StorePath) -> Result<Option<Object>> {
    let unread = |file: &str, code: ErrorCode| {
        Error::from(locket::Error::Reject(format!(
            "`{file}` does not read: {code:?}"
        )))
    };
    let store = preopens::get_directories()
        .into_iter()
        .find_map(|(directory, path)| (path == STORE).then_some(directory))
        .ok_or_else(|| locket::Error::Reject(format!("`{STORE}` is not granted")))?;
    let file = format!("{}/{FILE}", object(out).trim_end_matches(".wasm"));
    let opened = store
        .open_at(
            PathFlags::SYMLINK_FOLLOW,
            file.clone(),
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await;
    let opened = match opened {
        Ok(opened) => opened,
        Err(ErrorCode::NoEntry) => return Ok(None),
        Err(code) => return Err(unread(&file, code)),
    };
    let (mut content, end) = opened.read_via_stream(0);
    let container = Container::open(&COMPONENT).await?;
    let mut writer = container.writer(&object(out));
    let (mut hasher, mut size) = (blake3::Hasher::new(), 0);
    loop {
        let (result, chunk) = content.read(Vec::with_capacity(READ)).await;
        if !chunk.is_empty() {
            hasher.update(&chunk);
            size += chunk.len() as u64;
            writer.write(chunk).await?;
        }
        if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            break;
        }
    }
    end.await.map_err(|code| unread(&file, code))?;
    writer.finish().await?;
    Ok(Some(Object {
        hash: Hash(hasher.finalize().into()),
        size,
    }))
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use nix_store::log::Builds;

    use super::*;

    #[test]
    fn nix_realises_every_output_substituting_from_the_cache_alone() {
        let derivation = StorePath("/nix/store/f29gzw946973303qhxmblni5lrc8s3pr-b.drv".into());
        expect![[r#"
            [
                "build",
                "--no-link",
                "--json",
                "--substituters",
                "http://127.0.0.1:5000?trusted=1",
                "--option",
                "narinfo-cache-positive-ttl",
                "0",
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
                "/nix/store/f29gzw946973303qhxmblni5lrc8s3pr-b.drv^*",
            ]
        "#]]
        .assert_debug_eq(&arguments(Cache::new(5000), &derivation));
    }

    #[test]
    fn the_outputs_are_read_by_name_from_nix_s_json() {
        let json = br#"[{"drvPath":"/nix/store/f29gzw946973303qhxmblni5lrc8s3pr-b.drv","outputs":{"out":"/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b","doc":"/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-b-doc"},"startTime":0,"stopTime":0}]"#;
        let outputs = outputs(json).expect("outputs");
        assert_eq!(
            outputs,
            BTreeMap::from([
                (
                    "doc".into(),
                    StorePath("/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-b-doc".into())
                ),
                (
                    "out".into(),
                    StorePath("/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b".into())
                ),
            ])
        );
        for invalid in [&b"building"[..], br#"[{"outputs":{"out":"b"}}]"#] {
            assert!(matches!(
                super::outputs(invalid),
                Err(Error::Invalid { .. })
            ));
        }
    }

    #[test]
    fn a_component_s_object_is_its_output_s_name_as_a_wasm_file() {
        let out = StorePath("/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-site".into());
        assert_eq!(object(&out), "jwq8navmnqrj8mpiy15cyrswz6h0v854-site.wasm");
    }

    #[test]
    fn progress_is_published_as_the_derivations_built_change_with_the_newest_line() {
        let mut progress = Progress::default();
        let builds = |done| {
            Building::Progress(Builds {
                done,
                expected: 2,
                running: 1,
                failed: 0,
            })
        };
        assert!(!progress.read(builds(0)));
        assert!(!progress.read(Building::Line("compiling".into())));
        assert!(progress.read(builds(1)));
        assert_eq!(
            progress.state("exeter"),
            State::Building {
                host: "exeter".into(),
                built: 1,
                line: "compiling".into()
            }
        );
    }
}
