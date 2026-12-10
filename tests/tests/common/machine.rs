//! A host's machine as `nixos` and `nix-darwin` switch it, in memory: the system it runs and the
//! one its profile names, the trial's units as systemd keeps them, the activation, which a test
//! holds, finishes or fails, the boot's assessment, and nix-darwin's activation job. It answers
//! `readlink`, `nix-env`, `systemctl`, `systemd-run`, `journalctl`, `systemd-bless-boot` and
//! `launchctl`, and `nix` and `nix-store` with no output, a store that holds every path, each at once, and records each command. A reboot it is told of is the caller's to
//! carry out ([`Machine::rebooted`], [`Machine::boot`]).

use std::path::PathBuf;

use kernel::test::Output;

/// The programs a machine answers.
pub(crate) const PROGRAMS: [&str; 7] = [
    "nix-env",
    "readlink",
    "systemctl",
    "systemd-run",
    "journalctl",
    "systemd-bless-boot",
    "launchctl",
];

/// The link to the system a NixOS host runs.
pub(crate) const CURRENT: &str = "/run/current-system";

/// The file of a host that holds the id of the boot it runs.
pub(crate) const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// The service target of nix-darwin's activation job.
const JOB: &str = "system/org.nixos.locket-activate";

/// What a failing activation writes last.
pub(crate) const LINES: &str =
    "error: the unit `sshd.service` failed to start\nwarning: the host is degraded";

/// The state of the activation's unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Activation {
    #[default]
    Inactive,
    Running,
    Failed,
}

/// A host's machine.
#[derive(Debug, Clone, Default)]
pub(crate) struct Machine {
    /// The system it runs.
    pub(crate) current: String,
    /// The system its profile names, which it boots.
    pub(crate) profile: String,
    /// Whether the trial's timer waits.
    timer: bool,
    activation: Activation,
    /// The system the activation's unit activates.
    activating: String,
    /// Whether an activation started waits for [`Machine::finish`].
    held: bool,
    /// Whether an activation fails, writing [`LINES`].
    fails: bool,
    /// Whether it was told to reboot, and has not booted since.
    rebooted: bool,
    /// How many times it has booted since it was made.
    boots: u32,
    /// Whether the boot it runs is counted, from an entry not yet marked good.
    counted: bool,
    /// Whether `locket-confirmed.service` was started this boot.
    confirmed: bool,
    /// The status nix-darwin's activation job last exited with.
    exited: Option<i32>,
    /// The file nix-darwin's activation job writes its output to, where a test reads it.
    pub(crate) output: Option<PathBuf>,
    /// Each command run: its program, then its arguments.
    commands: Vec<Vec<String>>,
}

/// Returns an output of `stdout` with status 0.
pub(crate) fn ok(stdout: String) -> Output {
    Output {
        stdout: stdout.into(),
        ..Output::default()
    }
}

/// Returns an output of `stderr` with `status`.
pub(crate) fn failed(stderr: &str, status: i32) -> Output {
    Output {
        stderr: stderr.into(),
        status,
        ..Output::default()
    }
}

impl Machine {
    /// Returns a machine that runs and boots `system`, from a boot no counter counts.
    pub(crate) fn new(system: &str) -> Machine {
        Machine {
            current: system.to_owned(),
            profile: system.to_owned(),
            ..Machine::default()
        }
    }

    /// Runs `program` with `words` as the machine does, and records it.
    pub(crate) fn run(&mut self, program: &str, words: &[&str]) -> Output {
        let ran = std::iter::once(program).chain(words.iter().copied());
        self.commands.push(ran.map(str::to_owned).collect());
        match (program, words) {
            ("readlink", ["-f", ..]) => ok(format!("{}\n{}\n", self.current, self.profile)),
            ("readlink", ["-m", files @ ..]) => ok(files
                .iter()
                .map(|file| format!("{}\n", file.replace(CURRENT, &self.current)))
                .collect()),
            ("systemctl", ["show", ..]) => ok(self.shown()),
            ("systemctl", ["reset-failed", ..]) => {
                self.activation = Activation::Inactive;
                ok(String::new())
            }
            ("systemctl", ["start", "locket-trial.service"]) => {
                self.current = self.profile.clone();
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) if self.timer => {
                self.timer = false;
                ok(String::new())
            }
            ("systemctl", ["stop", "locket-trial.timer"]) => {
                failed("Unit locket-trial.timer not loaded.", 5)
            }
            ("systemctl", ["start", "locket-confirmed.service"]) => {
                self.confirmed = true;
                ok(String::new())
            }
            ("systemctl", ["reboot"]) => {
                self.rebooted = true;
                ok(String::new())
            }
            ("systemctl", _) => ok(String::new()),
            ("systemd-bless-boot", ["status"]) => {
                let assessment = match (self.counted, self.confirmed) {
                    (false, _) => "clean",
                    (true, false) => "indeterminate",
                    (true, true) => "good",
                };
                ok(format!("{assessment}\n"))
            }
            ("systemd-run", [unit, .., switch_to_configuration, _]) => {
                let system =
                    switch_to_configuration.trim_end_matches("/bin/switch-to-configuration");
                let system = system.replace("/nix/var/nix/profiles/system", &self.profile);
                if words.iter().any(|word| word.starts_with("--on-active=")) {
                    self.timer = true;
                } else if *unit == "--unit=locket-switch" {
                    self.activation = Activation::Running;
                    self.activating = system;
                    if !self.held {
                        self.end();
                    }
                } else if *unit == "--unit=locket-trial" {
                    self.current = system;
                }
                ok(String::new())
            }
            ("nix" | "nix-store", _) => ok(String::new()),
            ("journalctl", _) if self.fails => ok(format!("{LINES}\n")),
            ("journalctl", _) => ok(String::new()),
            ("nix-env", [.., "--set", system]) => {
                self.profile = (*system).to_owned();
                ok(String::new())
            }
            ("launchctl", ["kickstart", JOB]) if self.fails => {
                if let Some(output) = &self.output {
                    std::fs::write(output, format!("{LINES}\n")).expect("the job's output");
                }
                self.exited = Some(1);
                ok(String::new())
            }
            ("launchctl", ["kickstart", JOB]) => {
                self.current = self.profile.clone();
                self.exited = Some(0);
                ok(String::new())
            }
            ("launchctl", ["print", JOB]) => {
                let code = self
                    .exited
                    .map_or("(never exited)".to_owned(), |code| code.to_string());
                ok(format!(
                    "{JOB} = {{\n\tstate = not running\n\tlast exit code = {code}\n}}\n"
                ))
            }
            _ => failed("no such program", 127),
        }
    }

    /// Holds each activation started until [`Machine::finish`].
    pub(crate) fn hold(&mut self) {
        self.held = true;
    }

    /// Makes each activation fail, writing [`LINES`].
    pub(crate) fn fail(&mut self) {
        self.fails = true;
    }

    /// Ends the activation held, and holds none after.
    pub(crate) fn finish(&mut self) {
        self.held = false;
        self.end();
    }

    /// Elapses the trial's timer, whose service activates the system the profile names, as a
    /// switch nobody confirmed reverts.
    pub(crate) fn elapse(&mut self) {
        if self.timer {
            self.timer = false;
            self.current = self.profile.clone();
        }
    }

    /// Returns whether it was told to reboot and has not booted since.
    pub(crate) fn rebooted(&self) -> bool {
        self.rebooted
    }

    /// Boots the system the profile names from its counted entry, with no transient unit, and
    /// returns the id of the boot.
    pub(crate) fn boot(&mut self) -> String {
        self.current = self.profile.clone();
        self.booted(true)
    }

    /// Boots the system it ran before, whose entry was blessed, as systemd-boot falls back to it
    /// from the entry its boot never confirmed, with no transient unit, and returns the id of the
    /// boot.
    pub(crate) fn fall_back(&mut self) -> String {
        self.booted(false)
    }

    /// Starts a boot, `counted` or not, with no transient unit; returns its id.
    fn booted(&mut self, counted: bool) -> String {
        self.timer = false;
        self.activation = Activation::Inactive;
        self.rebooted = false;
        self.counted = counted;
        self.confirmed = false;
        self.boots += 1;
        format!("{:08x}-0000-4000-8000-000000000000", self.boots)
    }

    /// Returns the system the activation held activates, while it runs.
    pub(crate) fn activating(&self) -> Option<&str> {
        (self.activation == Activation::Running).then_some(self.activating.as_str())
    }

    /// Returns whether the boot it runs was confirmed.
    pub(crate) fn confirmed(&self) -> bool {
        self.confirmed
    }

    /// Returns how many commands ran with each of `words` among their program and arguments.
    pub(crate) fn count(&self, words: &[&str]) -> usize {
        let all =
            |command: &&Vec<String>| words.iter().all(|word| command.iter().any(|w| w == word));
        self.commands.iter().filter(all).count()
    }

    /// Returns each command run.
    pub(crate) fn commands(&self) -> Vec<Vec<String>> {
        self.commands.clone()
    }

    /// Ends the activation: the machine runs the system activated, which failed where it fails.
    fn end(&mut self) {
        if self.activation != Activation::Running {
            return;
        }
        self.current = self.activating.clone();
        self.activation = if self.fails {
            Activation::Failed
        } else {
            Activation::Inactive
        };
    }

    /// Returns what `systemctl show` prints of the trial's units and the one that confirms a
    /// counted boot.
    fn shown(&self) -> String {
        let timer = if self.timer { "active" } else { "inactive" };
        let (activation, result, invocation) = match self.activation {
            Activation::Inactive => ("inactive", "success", ""),
            Activation::Running => ("activating", "success", "1"),
            Activation::Failed => ("failed", "exit-code", "1"),
        };
        let confirmed = if self.confirmed { "active" } else { "inactive" };
        [
            format!("Id=locket-trial.timer\nActiveState={timer}\nResult=success\nInvocationID=\n"),
            "Id=locket-trial.service\nActiveState=inactive\nResult=success\nInvocationID=\n".into(),
            format!(
                "Id=locket-switch.service\nActiveState={activation}\nResult={result}\nInvocationID={invocation}\n"
            ),
            format!(
                "Id=locket-confirmed.service\nActiveState={confirmed}\nResult=success\nInvocationID=\n"
            ),
        ]
        .join("\n")
    }
}
