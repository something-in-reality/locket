//! The rules by which an app handles events.
//!
//! An app handles the events of its types one after another, in the order of the log, on any number of
//! hosts. Its *state* is in the log:
//!
//! | Key | Meaning |
//! |---|---|
//! | `configuration` | An app that was loaded under an earlier configuration has ended. |
//! | [`Handler::handled`] | The app has handled the events of the type up to this position. |
//! | [`Handler::failed`] | A call has failed, and the app has ended. |
//!
//! A host reads the state, does what [`App::next`] returns, and begins again, whether its batch was
//! appended or not. The batch of a call reads the state, so of several hosts that handle an event, one
//! appends its batch.
//!
//! # Examples
//!
//! ```
//! use locket_protocol::app::{App, Event, Handler, Next};
//!
//! let handler = Handler {
//!     events: "order@1".into(),
//!     handled: "handled@1/shop/order@1".into(),
//!     failed: "failed@1/shop/order@1".into(),
//! };
//! let app = App {
//!     key: "configuration@1".into(),
//!     configuration: 1.into(),
//!     handlers: vec![handler],
//! };
//! let event = |key: &str, position: u64, handled| {
//!     Event { key: key.into(), position: position.into(), handled }
//! };
//!
//! // The app has handled everything up to the position 2, and has read nothing after that.
//! let handled = event("handled@1/shop/order@1", 2, Some(2.into()));
//! let mut state = vec![event("configuration@1", 1, None), handled];
//! assert_eq!(app.next(&state, &[], 0.into()), Next::Read(2.into()));
//!
//! let events = [event("order@1/a", 3, None), event("order@1/b", 4, None)];
//! assert_eq!(app.next(&state, &events, 4.into()), Next::Call { event: 0, handler: 0 });
//!
//! state[1] = event("handled@1/shop/order@1", 5, Some(3.into()));
//! assert_eq!(app.next(&state, &events, 4.into()), Next::Call { event: 1, handler: 0 });
//!
//! state.push(event("failed@1/shop/order@1", 6, None));
//! assert_eq!(app.next(&state, &events, 4.into()), Next::End);
//! ```

use crate::{Key, Position};

/// An event type that an app handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handler {
    /// The prefix of the events.
    pub events: Key,
    /// The key of the position up to which the app has handled them.
    pub handled: Key,
    /// The key of the failure of a call.
    pub failed: Key,
}

/// An event that a host has read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// The name of the value.
    pub key: Key,
    /// The place of the event in the log.
    pub position: Position,
    /// The value, if the key is a [`Handler::handled`].
    pub handled: Option<Position>,
}

/// What a host does next for an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Nothing, until the app is loaded under a later configuration.
    End,
    /// Wait for an event after this position, whose key starts with one of the
    /// [`prefixes`](App::prefixes).
    Read(Position),
    /// Call the component.
    ///
    /// The batch of the call is computed from the position as of which the state was read. It reads the
    /// state, and everything that the component has read. If the component returns, the batch contains
    /// what it has published, and [`Handler::handled`] with the position of the event. If it fails, the
    /// batch contains [`Handler::failed`] and nothing else.
    Call {
        /// The index of the event.
        event: usize,
        /// The index of the handler.
        handler: usize,
    },
}

/// An app under a configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// The key of the configuration.
    pub key: Key,
    /// The position of the configuration under which the app was loaded.
    pub configuration: Position,
    /// The event types that the app handles.
    pub handlers: Vec<Handler>,
}

impl App {
    /// Returns the keys of the state.
    #[must_use]
    pub fn state(&self) -> Vec<Key> {
        let mut keys = Vec::new();
        keys.push(self.key.clone());
        for handler in &self.handlers {
            keys.push(handler.handled.clone());
            keys.push(handler.failed.clone());
        }
        keys
    }

    /// Returns the prefixes of the events that change what is next.
    #[must_use]
    pub fn prefixes(&self) -> Vec<Key> {
        let mut keys = self.state();
        for handler in &self.handlers {
            keys.push(handler.events.clone());
        }
        keys
    }

    // r[app.position] r[app.order] r[app.failure] r[app.configuration]
    /// Returns what is next.
    ///
    /// `state` contains the current events of the [`state`](App::state). `events` are those that the
    /// host has read for the last [`Next::Read`], up to the position `read`. Before that, there are
    /// none, and `read` is 0. An app whose position is missing for a type has ended.
    #[must_use]
    pub fn next(&self, state: &[Event], events: &[Event], read: Position) -> Next {
        if self.handlers.is_empty() || !self.is_current(state) {
            return Next::End;
        }
        let Some(handled) = self.handled(state) else { return Next::End };
        let mut first = handled[0];
        for position in &handled {
            first = first.min(*position);
        }
        let mut index = 0;
        while index < events.len() {
            if let Some(handler) = self.handler(&events[index], &handled) {
                return Next::Call { event: index, handler };
            }
            index += 1;
        }
        Next::Read(read.max(first))
    }

    /// Returns whether the app was loaded under the current configuration and no call has failed.
    fn is_current(&self, state: &[Event]) -> bool {
        let (mut is_current, mut has_failed) = (false, false);
        for event in state {
            if event.position == self.configuration {
                is_current = true;
            } else if event.handled.is_none() {
                has_failed = true;
            }
        }
        is_current && !has_failed
    }

    /// Returns the position up to which each handler has handled its events, unless one is missing.
    fn handled(&self, state: &[Event]) -> Option<Vec<Position>> {
        let mut handled = Vec::new();
        for handler in &self.handlers {
            handled.push(position(state, &handler.handled)?);
        }
        Some(handled)
    }

    /// Returns the index of the handler of an event, unless the app has handled the event.
    fn handler(&self, event: &Event, handled: &[Position]) -> Option<usize> {
        let mut index = 0;
        while index < self.handlers.len() {
            if handled[index] < event.position
                && event.key.starts_with(&self.handlers[index].events)
            {
                return Some(index);
            }
            index += 1;
        }
        None
    }
}

/// Returns the position that the event with the key `handled` contains.
fn position(state: &[Event], handled: &Key) -> Option<Position> {
    for event in state {
        if event.key == *handled {
            return event.handled;
        }
    }
    None
}
