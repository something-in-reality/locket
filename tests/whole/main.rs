//! A whole locket in one process, seen as its owner and its hosts see it: the files, the command,
//! what a program prints, what a machine runs and what the internet answers.
//!
//! | Module | Contents |
//! |---|---|
//! | [`files`] | The owner's files: hosts, apps, records, ports, a secret |
//! | [`world`] | The world they are deployed in, and what goes wrong in it |
//! | [`guarantees`] | What must hold at any moment, and what must hold in the end, a function each |
//! | [`days`] | Random days: [`steps`] in an order drawn from a seed, and what must hold after them |
//! | [`mistakes`] | What an owner can get wrong in the files, and what the command says to it |
//! | [`stories`] | What may happen while nothing else is wrong, a part of each day |
//! | [`releases`] | One release of locket installs the next |
//! | [`ports`] | What a host's own software serves at a hostname, on any host |
//! | [`walls`] | A new app, and one that tries to reach what no app may |
//! | [`waits`] | How long a deploy takes and what it waits for, also over iroh in real time |
//! | [`tree`] | What the sources may not hold |
//!
//! [`world`], [`command`] and [`nix`] are all that knows how locket is made. `LOCKET_SEEDS` lists
//! the seeds, `7,8` or `1..200`, and a failure names the one that replays it.
//!
//! # What is not covered
//!
//! No test here, and no unit test, checks these:
//!
//! - A locket with no relay issues no token.
//! - Clients from the internet use up none of the hosts' connections.
//! - A copy to the builder that fails still follows the hosts.
//! - `run` is called once, and a component reads its settings.
//! - Conditional appends from two hosts form one history, and a conflict names the newest position.
//! - A read after the last event waits a minute at most, and is refused once its topic is withdrawn.
//! - The append of a file takes as long as its bytes flow, and a file is read only through an event
//!   that its reader may read.
//! - A copy of a build that is cut short continues where it ended, and a host that was away copies the
//!   newest alone.
//! - A changed secret is placed without another start of `nixos`, and a derived one is what
//!   `locket key secret` prints.
//! - A name whose records come late is ordered once it resolves.
//! - An app whose proxy starts while the database does not open has no site until it opens: its
//!   certificate is in the database alone.
//! - What somebody changes by hand at a provider is changed back without a deploy.
//! - A host that is removed and added again, whose provider in the pool Google keeps meanwhile.
//! - An organization's settings and members on GitHub.
//! - What remains of a machine whose instance is gone is deleted.
//! - Hosts whose clocks differ by minutes, and certificates and tokens over weeks.
//!
//! Two waits of a first deploy, and of each deploy while the database's host is off, are longer than
//! they must be, and `waits` allows them:
//!
//! - A controller that acts without the database gives it ten seconds at each declaration. Once is
//!   enough, until the database has answered again.
//! - What waits for a host that is away asks again after a time that doubles: a controller with
//!   events to send, a reader of a topic. The kernel hears first that the host is back, and could
//!   wake them.
//!
//! What the builder has to build reaches it from the command alone, so a deploy that ends while the
//! builder is away needs another. The command could leave the derivations with its own machine, whose
//! `locketd` would hand them on as it does the declaration.
//!
//! Of these, a unit test checks what is decided, and no test the whole path: the events of a unit that
//! fails, a switch that a restart of `nixos` interrupts, the words of the plan, the redirect of port
//! 80, the renewal of a certificate, tokens and their audience, an item that opens for its component
//! alone, the keys that a host may write, retention, and which changes replace an instance.

mod command;
mod days;
mod files;
mod guarantees;
mod life;
mod mistakes;
mod nix;
mod notes;
mod ports;
mod provider;
mod releases;
mod steps;
mod storage;
mod stories;
mod tree;
mod waits;
mod walls;
mod world;
