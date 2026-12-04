//! The journal's query: what `locket logs` asks of a host's journal, on [`ALPN`], served by the
//! host's agent to the principals its admission admits, as every protocol of a host is.
//!
//! Nothing of the answer is stored: journald holds the entries, and the host reads them for each
//! query.

use irpc::channel::mpsc;
use irpc::rpc_requests;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::Diagnostic;

/// The ALPN a host's agent answers [`Protocol`] on, where its platform has a journal.
pub const ALPN: net::Alpn = net::Alpn::from_static("locket/journal/1");

/// The requests a host's journal answers.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub enum Protocol {
    /// Reads the host's journal.
    ///
    /// The host sends each entry the query selects, oldest first, as a [`Diagnostic`] of its
    /// unit; then ends the stream, or with `follow` waits at the journal's end and sends each new
    /// entry. A failure to read the journal is the stream's last item.
    #[rpc(tx = mpsc::Sender<Result<Diagnostic, String>>)]
    #[wrap(Query)]
    Query {
        /// The unit whose entries are read, as `journalctl --unit` reads them; every entry
        /// without one.
        unit: Option<String>,
        /// The time of the first entry read.
        since: Option<Timestamp>,
        /// The time after which no entry is read.
        until: Option<Timestamp>,
        /// Whether the stream stays open for new entries.
        follow: bool,
    },
}
