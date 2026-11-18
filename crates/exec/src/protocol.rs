//! The wire protocol, irpc over one iroh connection: a command or a session started as a user, its
//! input streaming up and its output streaming down, and a listing of a user's sessions.

use std::fmt;
use std::num::NonZeroU16;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{ExitCode, ExitStatus};

use irpc::channel::{mpsc, oneshot};
use irpc::rpc_requests;
use serde::{Deserialize, Serialize};

/// The requests exec answers.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Protocol {
    /// Starts `command` as `user`. The client sends [`Input`]; the server answers [`Output`],
    /// ending with [`Output::Exit`] or [`Output::Refused`]. The end of the client's stream ends
    /// the request: a command is hung up, and a session detaches.
    #[rpc(tx = mpsc::Sender<Output>, rx = mpsc::Receiver<Input>)]
    #[wrap(Exec)]
    Exec {
        /// The unix user the command runs as.
        user: String,
        /// What runs.
        command: Command,
    },
    /// Lists `user`'s sessions, or the reason the server refuses to.
    #[rpc(tx = oneshot::Sender<Result<Vec<Session>, String>>)]
    #[wrap(List)]
    List {
        /// The unix user whose sessions are listed.
        user: String,
    },
}

/// What an [`Exec`] runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Command {
    /// The argument vector, executed unparsed in the user's login environment, with stdin,
    /// stdout and stderr piped.
    Run(Vec<String>),
    /// The user's login shell in a terminal, held by a session: the session `name` names, taken
    /// from any terminal attached to it, or without a name the most recently detached session,
    /// else a new one.
    Session {
        /// The client's window size.
        size: Size,
        /// The client's `TERM`.
        term: String,
        /// The session to attach again, as [`Output::Session`] named it.
        name: Option<String>,
    },
}

impl fmt::Display for Command {
    /// Writes `command` or `session`: what runs, without its arguments, which may hold a
    /// secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Command::Run(_) => "command",
            Command::Session { .. } => "session",
        })
    }
}

/// A terminal's window size, of at least one row and one column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Size {
    /// Rows.
    pub(crate) rows: NonZeroU16,
    /// Columns.
    pub(crate) columns: NonZeroU16,
}

impl Default for Size {
    /// Returns 24 rows by 80 columns, a terminal's size when it reports none.
    fn default() -> Self {
        Size {
            rows: NonZeroU16::new(24).expect("24 is nonzero"),
            columns: NonZeroU16::new(80).expect("80 is nonzero"),
        }
    }
}

impl From<rustix::termios::Winsize> for Size {
    /// Returns the window's size, or the default when it reports zero rows or columns.
    fn from(size: rustix::termios::Winsize) -> Self {
        match (NonZeroU16::new(size.ws_row), NonZeroU16::new(size.ws_col)) {
            (Some(rows), Some(columns)) => Size { rows, columns },
            _ => Size::default(),
        }
    }
}

/// What the client sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Input {
    /// Bytes for the command's stdin or the terminal.
    Stdin(Vec<u8>),
    /// The client's stdin reached its end.
    Eof,
    /// The client's window changed size.
    Resize(Size),
}

/// What the server sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Output {
    /// Bytes from the command's stdout or the terminal.
    Stdout(Vec<u8>),
    /// Bytes from the command's stderr.
    Stderr(Vec<u8>),
    /// The command exited.
    Exit(Status),
    /// The server refused the request, for the reason given.
    Refused(String),
    /// The session the terminal is attached to, by name, sent before the terminal's output.
    Session(String),
}

/// How a remote command exited, as `std::process::ExitStatus` reports it on unix.
///
/// `ExitCode::from` gives the exit code a shell reports: the code itself, or 128 plus the signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// It exited with this code.
    Code(i32),
    /// The signal of this number ended it.
    Signal(i32),
}

impl Status {
    /// Returns whether the command exited with code 0.
    #[must_use]
    pub fn success(self) -> bool {
        self == Status::Code(0)
    }
}

impl From<ExitStatus> for Status {
    /// Returns the status's code, else its signal.
    fn from(status: ExitStatus) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Status::Code(code),
            (None, Some(signal)) => Status::Signal(signal),
            (None, None) => Status::Code(-1),
        }
    }
}

impl From<Status> for ExitCode {
    /// Returns the exit code a shell reports: the code itself, or 128 plus the signal, saturating
    /// at 255.
    fn from(status: Status) -> Self {
        let code = match status {
            Status::Code(code) => code,
            Status::Signal(signal) => 128 + signal,
        };
        ExitCode::from(u8::try_from(code).unwrap_or(u8::MAX))
    }
}

/// One of a user's sessions on a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Its name, unique among the user's sessions.
    pub name: String,
    /// Whether a terminal is attached.
    pub attached: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the hex of `value` as irpc writes it: postcard.
    fn golden<T: Serialize>(value: &T) -> String {
        hex::encode(postcard::to_allocvec(value).expect("an encoding"))
    }

    // What the service logs of a command names none of its arguments.
    #[test]
    fn command_displays_without_its_arguments() {
        let run = Command::Run(vec!["curl".into(), "--header".into(), "token".into()]);
        assert_eq!(run.to_string(), "command");
        let session = Command::Session {
            size: Size {
                rows: NonZeroU16::new(40).expect("nonzero"),
                columns: NonZeroU16::new(120).expect("nonzero"),
            },
            term: "xterm".into(),
            name: Some("main".into()),
        };
        assert_eq!(session.to_string(), "session");
    }

    // The bytes of every request, input and output on the wire.
    #[test]
    fn wire_format_is_stable() {
        let size = Size {
            rows: NonZeroU16::new(40).expect("nonzero"),
            columns: NonZeroU16::new(120).expect("nonzero"),
        };
        let run = Protocol::Exec(Exec {
            user: "dyl".into(),
            command: Command::Run(vec!["echo".into(), "a b".into()]),
        });
        let session = Protocol::Exec(Exec {
            user: "root".into(),
            command: Command::Session {
                size,
                term: "xterm".into(),
                name: None,
            },
        });
        let again = Protocol::Exec(Exec {
            user: "root".into(),
            command: Command::Session {
                size,
                term: "xterm".into(),
                name: Some("1".into()),
            },
        });
        let list = Protocol::List(List { user: "dyl".into() });
        assert_eq!(
            golden(&run),
            "000364796c00020465636 86f03612062".replace(' ', "")
        );
        assert_eq!(golden(&session), "0004726f6f7401287805787465726d00");
        assert_eq!(golden(&again), "0004726f6f7401287805787465726d010131");
        assert_eq!(golden(&list), "010364796c");
        assert_eq!(golden(&Input::Stdin(b"ls\r".to_vec())), "00036c730d");
        assert_eq!(golden(&Input::Eof), "01");
        assert_eq!(golden(&Input::Resize(size)), "022878");
        assert_eq!(golden(&Output::Stdout(b"hi".to_vec())), "00026869");
        assert_eq!(golden(&Output::Stderr(b"no".to_vec())), "01026e6f");
        assert_eq!(golden(&Output::Exit(Status::Code(3))), "020006");
        assert_eq!(golden(&Output::Exit(Status::Signal(15))), "02011e");
        assert_eq!(golden(&Output::Refused("why".into())), "0303776879");
        assert_eq!(golden(&Output::Session("1".into())), "040131");
        let sessions: Result<Vec<Session>, String> = Ok(vec![Session {
            name: "1".into(),
            attached: true,
        }]);
        assert_eq!(golden(&sessions), "0001013101");
    }

    // A terminal reporting zero rows or columns opens at the default size.
    #[test]
    fn size_of_an_empty_window_is_the_default() {
        let window = |ws_row, ws_col| rustix::termios::Winsize {
            ws_row,
            ws_col,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(Size::from(window(0, 0)), Size::default());
        assert_eq!(Size::from(window(30, 0)), Size::default());
        let size = Size::from(window(30, 100));
        assert_eq!((size.rows.get(), size.columns.get()), (30, 100));
    }

    // A shell's exit code: the code, or 128 plus the signal.
    #[test]
    fn exit_code_follows_the_shell() {
        let code = |status| format!("{:?}", ExitCode::from(status));
        assert_eq!(code(Status::Code(3)), format!("{:?}", ExitCode::from(3)));
        assert_eq!(
            code(Status::Signal(15)),
            format!("{:?}", ExitCode::from(143))
        );
        assert_eq!(
            code(Status::Code(300)),
            format!("{:?}", ExitCode::from(255))
        );
        assert!(Status::Code(0).success());
        assert!(!Status::Signal(9).success());
    }
}
