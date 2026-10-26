//! Fetch: gix's own fetch, over a transport this crate opens.

use gix::ObjectId;
use gix::protocol::transport::client::blocking_io::Transport;
use gix::remote::Direction;
use gix::remote::fetch::Tags;

use crate::error::{RemoteError, Result};
use crate::git::{Revision, UNINTERRUPTED};
use crate::remote::Remote;

/// Fetches `revision` from `remote` into `repo` and returns the commit it names: a branch's tip,
/// kept at `refs/remotes/origin/<branch>`, or the commit itself, kept at `refs/commit/<id>`.
pub(crate) fn fetch<T: Transport>(
    transport: T,
    repo: &gix::Repository,
    remote: &Remote,
    revision: &Revision,
) -> Result<ObjectId> {
    let refspec = match revision {
        Revision::Branch(branch) => {
            format!("+{branch}:refs/remotes/origin/{}", branch.shorten())
        }
        Revision::Commit(id) => format!("+{id}:refs/commit/{id}"),
    };
    let fetching = repo
        .remote_at(remote.url().clone())?
        .with_fetch_tags(Tags::None)
        .with_refspecs([refspec.as_str()], Direction::Fetch)?;
    let prepared = fetching
        .to_connection_with_transport(transport)
        .prepare_fetch(
            gix::progress::Discard,
            gix::remote::ref_map::Options::default(),
        )?;
    let missing = || {
        RemoteError::Missing {
            reference: revision.to_string(),
        }
        .at(remote)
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
    prepared.receive(gix::progress::Discard, &UNINTERRUPTED)?;
    if repo.has_object(tip) {
        Ok(tip)
    } else {
        Err(missing())
    }
}
