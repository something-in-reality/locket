//! [`System`]: the programs with which each operating system opens a login.

use schema::programs::Command;

/// Runs the user's own shell with one command, `$1`, and ends as it did. A shell that a signal
/// terminated ends the script with 128 and the signal's number, as a shell reports it.
const PROGRAM: &str = r#""$SHELL" -c "$1"; exit $?"#;

const SHELL: &str = r#"exec "$SHELL" -l"#;

/// Runs `systemd-run` with the arguments of the script for a program on the terminal of the script.
/// The program is on the terminal itself: `systemd-run --pty` opens another in between.
const ON_TERMINAL: &str = r#"exec systemd-run "-pTTYPath=$(tty)" "$@""#;

/// Hangs up the main process of the unit `$1`, once it has one, and what that runs: a service's main
/// process leads a process group of its own.
const HANG_UP_UNIT: &str = r#"until program=$(systemctl show --property=MainPID --value "$1") && [ "$program" -gt 0 ]
do sleep 0.1; done
kill -HUP -- "-$program""#;

/// Hangs up the process that the process `$1` started, once it has, and its group.
const HANG_UP_CHILD: &str = r#"until program=$(pgrep -P "$1"); do sleep 0.1; done
kill -HUP -- "-$(ps -o pgid= -p "$program" | tr -d ' ')""#;

/// The operating system of a host, whose own login [`Unsafe`](crate::Unsafe) runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// The program is a transient service whose PAM service is `login`, so `pam_systemd` opens a
    /// session of the user's as it does for a login at the machine: what leaves the terminal lives
    /// on in the session's scope, and nothing of it belongs to `locketd`'s own service.
    Nixos,
    /// `login` opens a shell, and `su` runs a program. Both take the user's session from
    /// `pam_launchd`. `login` always exits with 0, so it does not run a program.
    Darwin,
}

impl System {
    /// Returns the operating system that this program is built for.
    #[must_use]
    pub fn this() -> System {
        if cfg!(target_os = "macos") {
            System::Darwin
        } else {
            System::Nixos
        }
    }

    /// Returns the command that logs in `user` and runs `program` in their shell, or the shell
    /// itself where `program` is empty. It runs on a terminal of the kind `terminal`, or on none.
    pub(crate) fn login(
        self,
        unit: &str,
        user: &str,
        program: &str,
        terminal: Option<&str>,
    ) -> Command {
        match self {
            System::Nixos => nixos(unit, user, program, terminal),
            System::Darwin => darwin(user, program, terminal),
        }
    }

    /// Returns the command that hangs up what runs in a login that is not on a terminal: that of the
    /// unit `unit`, whose own command has the process `id`. The end of that command alone leaves
    /// the user's programs running.
    pub(crate) fn hang_up(self, unit: &str, id: u32) -> Command {
        let (script, login) = match self {
            System::Nixos => (HANG_UP_UNIT, format!("{unit}.service")),
            System::Darwin => (HANG_UP_CHILD, id.to_string()),
        };
        let words = ["-c", script, "sh", &login].map(str::to_owned);
        command("/bin/sh", words, None)
    }
}

fn nixos(unit: &str, user: &str, program: &str, terminal: Option<&str>) -> Command {
    let mut words = vec![
        "--quiet".to_owned(),
        "--wait".to_owned(),
        "--collect".to_owned(),
        format!("--unit={unit}"),
        // An argument is the user's own text, in which `$` begins no variable of systemd's.
        "--expand-environment=no".to_owned(),
        "--service-type=exec".to_owned(),
        format!("--uid={user}"),
        "-pPAMName=login".to_owned(),
        "-pWorkingDirectory=~".to_owned(),
        // A service ignores SIGPIPE unless told not to, and so would what a user runs.
        "-pIgnoreSIGPIPE=no".to_owned(),
    ];
    match terminal {
        Some(kind) => words.extend([
            "-pStandardInput=tty-force".to_owned(),
            "-pStandardOutput=inherit".to_owned(),
            "-pStandardError=inherit".to_owned(),
            format!("--setenv=TERM={kind}"),
        ]),
        None => words.push("--pipe".to_owned()),
    }
    words.extend(["--", "/bin/sh", "-c"].map(str::to_owned));
    if program.is_empty() {
        words.push(SHELL.to_owned());
    } else {
        words.extend([PROGRAM, "sh", program].map(str::to_owned));
    }
    match terminal {
        Some(_) => {
            let script = ["-c", ON_TERMINAL, "sh"].map(str::to_owned);
            command("/bin/sh", script.into_iter().chain(words), None)
        }
        None => command("systemd-run", words, None),
    }
}

fn darwin(user: &str, program: &str, terminal: Option<&str>) -> Command {
    if program.is_empty() {
        // `-f` asks for no password, `-p` keeps `TERM`, and `-q` prints no message of the day.
        return command(
            "/usr/bin/login",
            ["-fpq", user].map(str::to_owned),
            terminal,
        );
    }
    let words = ["-l", user, "-c", program].map(str::to_owned);
    command("/usr/bin/su", words, terminal)
}

fn command(
    program: &str,
    arguments: impl IntoIterator<Item = String>,
    terminal: Option<&str>,
) -> Command {
    let kind = terminal.map(|kind| ("TERM".to_owned(), kind.to_owned()));
    Command {
        program: program.to_owned(),
        arguments: arguments.into_iter().collect(),
        environment: kind.into_iter().collect(),
        directory: None,
    }
}
