//! [`Repository`]: a local git repository of the data repository. The operator's checkout holds
//! intakes in its working tree, commits it signed and pushes it; the builder's bare copy fetches
//! and verifies.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use gix::ObjectId;
use gix::protocol::transport::Service;
use gix::refs::FullName;
use gix::refs::Target;
use gix::refs::transaction::{PreviousValue, RefEdit};
use identity::{Id, ReadKey, Root, Seed};
use ssh_key::PrivateKey;

use crate::error::{Error, Result};
use crate::git::commit::{self, Commit};
use crate::git::{fetch, push, ssh};
use crate::remote::Remote;

/// What a fetch asks a remote for: a branch's tip, or one commit.
///
/// A fetch keeps what it fetched under git's refs for fetched state: a branch at
/// `refs/remotes/origin/<branch>`, and a commit at `refs/commit/<id>`, as cargo keeps a git
/// dependency's pinned revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revision {
    /// A branch, by its full name: `refs/heads/main`.
    Branch(FullName),
    /// One commit, by its id.
    Commit(ObjectId),
}

impl fmt::Display for Revision {
    /// Writes the branch's full name, or the commit's id.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Revision::Branch(branch) => fmt::Display::fmt(branch, f),
            Revision::Commit(id) => fmt::Display::fmt(id, f),
        }
    }
}

impl Revision {
    /// Returns the branch `name`, as `refs/heads/<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when `name` is no git branch name.
    pub fn branch(name: &str) -> Result<Self> {
        FullName::try_from(format!("refs/heads/{name}"))
            .map(Revision::Branch)
            .map_err(|_| Error::value("a git branch name", name))
    }
}

/// A local git repository: an operator's checkout, or a builder's bare copy.
///
/// [`Repository::discover`] opens a checkout as git does, with the user's configuration;
/// [`Repository::init_bare`] creates a bare copy, or opens the one already there, isolated from
/// any configuration around it. Its methods are git's verbs.
///
/// # Examples
///
/// The builder's fetch:
///
/// ```no_run
/// use identity::{Id, ReadKey, Root};
/// use lock::{Remote, Repository, Revision};
///
/// # async fn follow(remote: Remote, key: ReadKey, root: Id<Root>, deployed: Option<lock::ObjectId>) -> lock::Result<()> {
/// let infra = Repository::init_bare("/var/lib/belmont-builder/infra.git")?;
/// let head = infra.fetch(&remote, &key, &Revision::branch("main")?).await?;
/// let commit = infra.verify(head, root, deployed)?;
/// commit.export("/var/lib/belmont-builder/infra")?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    path: PathBuf,
    isolated: bool,
}

impl Repository {
    /// Opens the repository whose working tree holds `path`, as git's discovery finds it.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when no repository holds `path`.
    pub fn discover(path: impl AsRef<Path>) -> Result<Self> {
        let repo = gix::discover(path.as_ref())?;
        let path = repo.workdir().unwrap_or_else(|| repo.git_dir()).to_owned();
        Ok(Repository {
            path,
            isolated: false,
        })
    }

    /// Creates a bare repository at `path`, absent or an empty directory, or opens the one already
    /// there, as `git init --bare` does.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when `path` fails to read, and [`Error::Git`] when it holds something other
    /// than a repository, or the repository fails to create.
    pub fn init_bare(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let empty = match fs_err::read_dir(path) {
            Ok(mut entries) => entries.next().is_none(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => return Err(error.into()),
        };
        if empty {
            gix::init_bare(path)?;
        }
        let repository = Repository {
            path: path.to_owned(),
            isolated: true,
        };
        repository.open()?;
        Ok(repository)
    }

    /// Commits the working tree on HEAD's branch as `git add -A` would stage it, signed by `root`
    /// in git's SSH signature format, and returns the commit.
    ///
    /// The author and committer are git's configured identity. When the working tree is HEAD's
    /// tree and the root signed HEAD, the commit is HEAD as it stands. HEAD's branch moves as
    /// `git commit` moves it, with git's reflog entry, and the index is rewritten to the commit's
    /// tree.
    ///
    /// # Errors
    ///
    /// [`Error::Detached`] when HEAD names no branch, [`Error::Author`] when git's configuration
    /// names no author identity, [`Error::Declared`] when the working tree holds a nested
    /// repository, and [`Error::Git`] when a git operation fails, including a branch that moved
    /// during the commit.
    pub fn commit(&self, root: &Seed<Root>, message: &str) -> Result<ObjectId> {
        let repo = self.open()?;
        let (_, parent) = branch(&repo)?;
        let tree = commit::snapshot(&repo)?;
        if let Some(parent) = parent {
            let unchanged = repo.find_commit(parent)?.tree_id()?.detach() == tree;
            if unchanged && commit::signed_by(&repo, parent, root.id()).is_ok() {
                return Ok(parent);
            }
        }
        let author = repo.author().ok_or(Error::Author)??.to_owned()?;
        let committer = repo.committer().ok_or(Error::Author)??.to_owned()?;
        let mut message = message.to_owned();
        if !message.ends_with('\n') {
            message.push('\n');
        }
        let unsigned = gix::objs::Commit {
            tree,
            parents: parent.into_iter().collect(),
            author,
            committer,
            encoding: None,
            message: message.into(),
            extra_headers: Vec::new(),
        };
        let reflog = gix::reference::log::message(
            "commit",
            unsigned.message.as_ref(),
            unsigned.parents.len(),
        );
        let id = repo.write_object(commit::sign(root, unsigned))?.detach();
        let head = FullName::try_from("HEAD").map_err(gix::Error::from_error)?;
        let expected = parent.map_or(PreviousValue::MustNotExist, |parent| {
            PreviousValue::MustExistAndMatch(Target::Object(parent))
        });
        repo.edit_reference(RefEdit::update(head, id, expected, reflog).with_deref(true))?;
        let mut index = repo.index_from_tree(&tree)?;
        index.write(gix::index::write::Options::default())?;
        Ok(id)
    }

    /// Pushes HEAD's branch to the same branch of `remote`, authenticated by the root's key, and
    /// returns the commit pushed. The commit is one the root signed, so a cluster reaches its
    /// remote only through a commit [`Repository::commit`] made.
    ///
    /// The push fast-forwards: it refuses a remote branch that holds a commit this repository's
    /// branch does not descend from, and the remote refuses one that moved since it advertised it.
    ///
    /// # Errors
    ///
    /// [`Error::Detached`] when HEAD names no branch, [`Error::Unborn`] when the branch holds no
    /// commit, [`Error::Unsigned`] and [`Error::Signature`] when the root did not sign it, and
    /// [`Error::Remote`] when the remote's branch is ahead, the remote refuses the update, or the
    /// session fails.
    pub async fn push(&self, remote: &Remote, root: &Seed<Root>) -> Result<ObjectId> {
        let repo = self.open()?;
        let (branch, tip) = branch(&repo)?;
        let tip = tip.ok_or_else(|| Error::Unborn {
            branch: branch.to_string(),
        })?;
        commit::signed_by(&repo, tip, root.id())?;
        let repository = self.clone();
        let pushed = remote.clone();
        ssh::run(
            remote,
            PrivateKey::from(root),
            Service::ReceivePack,
            move |transport| push::push(transport, &repository.open()?, &branch, tip, &pushed),
        )
        .await?;
        Ok(tip)
    }

    /// Fetches `revision` from `remote`, authenticated by `key`, and returns the commit it names: a
    /// branch's tip or the commit. What a fetch brings is fetched state, kept under the references
    /// [`Revision`] names, with the local branches as they were; [`Repository::verify`] decides
    /// whether a fetched head deploys.
    ///
    /// # Errors
    ///
    /// [`Error::Remote`] when the remote holds no such branch or commit, or the session or the
    /// exchange fails.
    pub async fn fetch(
        &self,
        remote: &Remote,
        key: &ReadKey,
        revision: &Revision,
    ) -> Result<ObjectId> {
        let repository = self.clone();
        let fetched = remote.clone();
        let revision = revision.clone();
        ssh::run(
            remote,
            PrivateKey::from(key),
            Service::UploadPack,
            move |transport| fetch::fetch(transport, &repository.open()?, &fetched, &revision),
        )
        .await
    }

    /// Accepts `head` when the root signed it and it descends from `deployed`, the commit last
    /// deployed, when there is one, and returns it as a [`Commit`].
    ///
    /// # Errors
    ///
    /// [`Error::Unsigned`] when the commit carries no signature, [`Error::Signature`] when its
    /// signature is other than the root's over its bytes, [`Error::Ancestry`] when it descends
    /// from elsewhere than `deployed`, and [`Error::Git`] when either commit is absent.
    pub fn verify(
        &self,
        head: ObjectId,
        root: Id<Root>,
        deployed: Option<ObjectId>,
    ) -> Result<Commit<'_>> {
        let repo = self.open()?;
        commit::signed_by(&repo, head, root)?;
        match deployed {
            Some(deployed) if !commit::descends(&repo, head, deployed)? => {
                Err(Error::Ancestry { head, deployed })
            }
            _ => Ok(Commit::new(self, head)),
        }
    }

    /// Returns the working tree, where intakes are written.
    ///
    /// # Errors
    ///
    /// [`Error::Bare`] when the repository has no working tree, and [`Error::Git`] when it fails to
    /// open.
    pub fn workdir(&self) -> Result<PathBuf> {
        self.open()?
            .workdir()
            .map(Path::to_owned)
            .ok_or_else(|| Error::Bare {
                path: self.path.clone(),
            })
    }

    /// Opens the repository, isolated from configuration around it when it is a builder's copy.
    pub(crate) fn open(&self) -> Result<gix::Repository> {
        let options = if self.isolated {
            gix::open::Options::isolated()
        } else {
            gix::open::Options::default()
        };
        Ok(gix::open_opts(&self.path, options)?)
    }
}

/// Returns HEAD's branch and the commit it names, if any.
fn branch(repo: &gix::Repository) -> Result<(FullName, Option<ObjectId>)> {
    match repo.head()?.kind {
        gix::head::Kind::Symbolic(reference) => {
            let tip = reference.target.try_id().map(ToOwned::to_owned);
            Ok((reference.name, tip))
        }
        gix::head::Kind::Unborn(name) => Ok((name, None)),
        gix::head::Kind::Detached { .. } => Err(Error::Detached),
    }
}
