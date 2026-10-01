//! Fetch: gix's own fetch, over a transport this crate opens.

use std::sync::atomic::AtomicBool;

use gix::ObjectId;
use gix::protocol::transport::client::blocking_io::Transport;
use gix::remote::Direction;
use gix::remote::fetch::Tags;

use crate::error::{Error, Result};
use crate::git::Revision;

/// Fetches `revision` from the remote at `url` into `repo` and returns the commit it names: a
/// branch's tip, kept at `refs/remotes/origin/<branch>`, or the commit itself, kept at
/// `refs/commit/<id>`.
pub(crate) fn fetch<T: Transport>(
    transport: T,
    repo: &gix::Repository,
    url: &gix::Url,
    revision: &Revision,
) -> Result<ObjectId> {
    let refspec = match revision {
        Revision::Branch(branch) => {
            format!("+{branch}:refs/remotes/origin/{}", branch.shorten())
        }
        Revision::Commit(id) => format!("+{id}:refs/commit/{id}"),
    };
    let remote = repo
        .remote_at(url.clone())?
        .with_fetch_tags(Tags::None)
        .with_refspecs([refspec.as_str()], Direction::Fetch)?;
    let prepared = remote
        .to_connection_with_transport(transport)
        .prepare_fetch(
            gix::progress::Discard,
            gix::remote::ref_map::Options::default(),
        )?;
    let missing = || Error::Missing {
        url: url.to_bstring().to_string(),
        reference: match revision {
            Revision::Branch(branch) => branch.to_string(),
            Revision::Commit(id) => id.to_string(),
        },
    };
    let tip = match revision {
        Revision::Branch(branch) => prepared
            .ref_map()
            .mappings
            .iter()
            .find(|mapping| mapping.remote.as_name() == Some(branch.as_bstr()))
            .and_then(|mapping| mapping.remote.as_id())
            .map(ToOwned::to_owned)
            .ok_or_else(missing)?,
        Revision::Commit(id) => *id,
    };
    prepared.receive(gix::progress::Discard, &AtomicBool::new(false))?;
    if repo.has_object(tip) {
        Ok(tip)
    } else {
        Err(missing())
    }
}
