//! runtimed: the data-plane host. It pulls the log with the plane's own client and delivers each event
//! into an app component's wasi:messaging handler, committing the offset only on Ok (at-least-once).

pub mod config;
pub mod consume;
pub mod host;
