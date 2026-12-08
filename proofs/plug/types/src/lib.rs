//! The requests and events the proofs' components share: the requests of `proof:echo@1` and
//! `proof:asker@1`, and the topic `proof:notes@1`.

use locket::{Caller, Event, Request, Schema};
use serde::{Deserialize, Serialize};

/// Asks `echo` to answer `text` once `hold_ms` milliseconds pass; `echo` traps on the text
/// [`Echo::TRAP`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Echo {
    pub text: String,
    pub hold_ms: u32,
}

impl Echo {
    /// The text `echo` traps on.
    pub const TRAP: &str = "trap";
}

impl Request for Echo {
    const COMPONENT: &'static str = "proof:echo@1";
    type Reply = Echoed;
}

/// What `echo` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Echoed {
    pub text: String,
    /// The caller the kernel named.
    pub caller: Seen,
    /// The most requests the instance held at once, as it answered this one.
    pub peak: u32,
    /// The requests the instance has answered, this one included.
    pub served: u64,
    /// The times the instance's `run` has woken.
    pub ticks: u64,
}

/// A caller, as a component reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Seen {
    Component { component: String, host: String },
    Host(String),
    Operator,
    Person(String),
    Nobody,
}

impl From<Caller> for Seen {
    fn from(caller: Caller) -> Seen {
        match caller {
            Caller::Component(placement) => Seen::Component {
                component: placement.component,
                host: placement.host,
            },
            Caller::Host(host) => Seen::Host(host),
            Caller::Operator => Seen::Operator,
            Caller::Person(address) => Seen::Person(address),
            Caller::Nobody => Seen::Nobody,
        }
    }
}

/// A request of `asker`: one type for the package, as `answer` decodes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Asker {
    /// Asks `echo` the request, and answers its reply.
    Relay(Echo),
    /// Publishes the note, and answers what `get` reads of its key.
    Remember(Note),
}

impl Request for Asker {
    const COMPONENT: &'static str = "proof:asker@1";
    type Reply = Asked;
}

/// What `asker` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Asked {
    Relayed(Echoed),
    Remembered(Option<Note>),
}

/// An event of `proof:notes@1`, keyed by its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Note {
    pub name: String,
    pub text: String,
}

impl Event for Note {
    const TOPIC: &'static str = "proof:notes@1";
    type Key = String;

    fn key(&self) -> String {
        self.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each type's schema hash is pinned: a change of its shape, or its reply's, changes it.
    #[test]
    fn schema_hashes_are_pinned() {
        assert_eq!(hex(locket::request_hash::<Echo>()), "3faa4ba32bb3f7ce");
        assert_eq!(hex(locket::request_hash::<Asker>()), "14098911a2b6ad71");
        assert_eq!(hex(locket::event_hash::<Note>()), "9296f67fe0ffd237");
    }

    // A hash is a const: computed at compile time.
    #[test]
    fn hashes_are_const() {
        const ECHO: [u8; 8] = locket::request_hash::<Echo>();
        assert_eq!(ECHO, locket::request_hash::<Echo>());
    }

    // A field's type changing changes the hash; its order and names are part of the shape.
    #[test]
    fn a_changed_shape_changes_the_hash() {
        #[derive(Serialize, Deserialize, Schema)]
        struct Wider {
            text: String,
            hold_ms: u64,
        }
        impl Request for Wider {
            const COMPONENT: &'static str = "proof:echo@1";
            type Reply = Echoed;
        }
        assert_ne!(locket::request_hash::<Wider>(), locket::request_hash::<Echo>());
    }

    fn hex(bytes: [u8; 8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
