//! The refs, and the commits they point at.

use std::collections::HashMap;

use anyhow::{Result, ensure};
use gix::ObjectId;
use gix::bstr::{BString, ByteSlice as _};

use crate::{Head, Repo};

/// Every ref, `HEAD` among them, with the commit it points at, and what `HEAD` is: read once
/// for a refresh, whose reads of commits, branches and remotes all look refs up.
pub struct Refs {
    pub(crate) map: RefMap,
    pub(crate) head: Head,
}

impl Refs {
    pub fn head(&self) -> &Head {
        &self.head
    }

    /// Fails unless there is a `reference`, a full name.
    pub fn ensure_has(&self, reference: &str) -> Result<()> {
        ensure!(
            self.map.contains_key(reference.as_bytes().as_bstr()),
            "there is no {reference}"
        );
        Ok(())
    }

    /// The commit that `reference`, a full name, points at.
    pub(crate) fn commit(&self, reference: &str) -> Option<ObjectId> {
        self.map.get(reference.as_bytes().as_bstr()).copied()
    }

    /// The tip of local branch `name`, or the commit whose hash that is.
    pub(crate) fn branch_or_commit(&self, name: &str) -> Result<ObjectId> {
        match self.commit(&format!("refs/heads/{name}")) {
            Some(tip) => Ok(tip),
            None => Ok(ObjectId::from_hex(name.as_bytes())?),
        }
    }

    /// The refs whose full names start with `prefix`, by the rest of it.
    pub(crate) fn under(&self, prefix: &str) -> impl Iterator<Item = (&[u8], ObjectId)> {
        self.map.iter().filter_map(move |(name, &commit)| {
            Some((name.strip_prefix(prefix.as_bytes())?, commit))
        })
    }

    /// The short names of the local branches.
    pub(crate) fn local_branches(&self) -> impl Iterator<Item = &str> {
        self.map
            .keys()
            .filter_map(|name| name.strip_prefix(b"refs/heads/")?.to_str().ok())
    }

    /// The full name of the checked-out branch, if it has no commits yet.
    pub(crate) fn unborn_branch(&self) -> Option<BString> {
        match &self.head {
            Head::Branch(name) if !self.map.contains_key(b"HEAD".as_bstr()) => {
                Some(format!("refs/heads/{name}").into())
            }
            _ => None,
        }
    }
}

pub(crate) type RefMap = HashMap<BString, ObjectId>;

/// The name of a branch or tag without the `refs/heads/`, `refs/remotes/` or `refs/tags/` of its
/// full one.
pub fn short_ref_name(reference: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .unwrap_or(reference)
}

impl Repo {
    /// Every ref, `HEAD` among them, peeled to the commit it points at. gix can't read
    /// reftable refs, so there git lists them.
    pub fn refs(&self) -> Result<Refs> {
        if self.uses_reftable() {
            return self.cli_refs();
        }
        let mut refs = RefMap::new();
        if let Some(head) = self.head_id()? {
            refs.insert("HEAD".into(), head);
        }
        for reference in self.gix.references()?.all()? {
            let mut reference = reference.map_err(|error| anyhow::anyhow!("{error}"))?;
            let name = reference.name().as_bstr().to_owned();
            // Most refs point at a commit, whose kind its header says without decompressing
            // it, as peeling would.
            if let Some(id) = reference.target().try_id().map(ToOwned::to_owned)
                && self.gix.find_header(id)?.kind() == gix::object::Kind::Commit
            {
                refs.insert(name, id);
                continue;
            }
            // A tag of something other than a commit, such as a tree, isn't of the history.
            if let Ok(commit) = reference.peel_to_commit() {
                refs.insert(name, commit.id);
            }
        }
        Ok(Refs {
            map: refs,
            head: self.head()?,
        })
    }

    fn cli_refs(&self) -> Result<Refs> {
        let output = self
            .reading([
                "for-each-ref",
                "--format=%(objectname) %(*objectname) %(objecttype) %(*objecttype) %(refname)",
            ])
            .stdout()?;
        let mut refs = RefMap::new();
        for line in output.lines() {
            let mut fields = line.splitn(5, |&byte| byte == b' ');
            let (Some(id), Some(peeled), Some(kind), Some(peeled_kind), Some(name)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                anyhow::bail!("unexpected git for-each-ref line {:?}", line.as_bstr());
            };
            let id = match (kind, peeled_kind) {
                (b"commit", _) => id,
                (b"tag", b"commit") => peeled,
                _ => continue,
            };
            refs.insert(name.into(), ObjectId::from_hex(id)?);
        }
        if let Some(head) = self.head_id()? {
            refs.insert("HEAD".into(), head);
        }
        Ok(Refs {
            map: refs,
            head: self.head()?,
        })
    }
}
