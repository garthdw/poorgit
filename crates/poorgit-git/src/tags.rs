//! The tags, and making and deleting them.

use anyhow::Result;
use gix::ObjectId;
use gix::bstr::ByteSlice as _;

use crate::{GitCommand, Repo};

/// A tag, as lazygit's tags panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// The commit it tags.
    pub hash: String,
    /// The first line of an annotated tag's message, or of a lightweight tag's commit's, as
    /// `git tag -n` shows it.
    pub message: String,
}

/// The tags, and changing them.
#[derive(Clone, Copy)]
pub struct RepoTags<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The tags.
    pub fn tags(&self) -> RepoTags<'_> {
        RepoTags { repo: self }
    }
}

impl RepoTags<'_> {
    /// The tags, newest first, as `git tag --sort=-creatordate` lists them: by when an
    /// annotated tag was made, or a lightweight tag's commit was. gix can't read reftable refs,
    /// so there git lists them.
    pub fn list(&self) -> Result<Vec<Tag>> {
        if self.repo.uses_reftable() {
            return self.cli_list();
        }
        let mut tags = Vec::new();
        for reference in self.repo.gix.references()?.tags()? {
            let reference = reference.map_err(|error| anyhow::anyhow!("{error}"))?;
            let name = reference.name().shorten().to_str_lossy().into_owned();
            let Some(id) = reference.target().try_id().map(ToOwned::to_owned) else {
                continue;
            };
            // Peeled by hand: gix's peeling makes a lightweight tag, which isn't a tag object,
            // an error, and that error reloads the object store's indices to name the commit.
            let mut object = self.repo.gix.find_object(id)?;
            let mut annotation = None;
            while object.kind == gix::object::Kind::Tag {
                let tag = object.into_tag();
                let decoded = tag.decode()?;
                if annotation.is_none() {
                    let created = match decoded.tagger()? {
                        Some(tagger) => tagger.time()?.seconds,
                        None => 0,
                    };
                    annotation = Some((first_line(decoded.message), created));
                }
                let target = decoded.target();
                object = self.repo.gix.find_object(target)?;
            }
            if object.kind != gix::object::Kind::Commit {
                continue;
            }
            let commit = object.into_commit();
            // A lightweight tag's message and date are its commit's.
            let (message, created) = match annotation {
                Some(annotation) => annotation,
                None => (first_line(commit.message_raw()?), commit.time()?.seconds),
            };
            tags.push((
                created,
                Tag {
                    name,
                    hash: commit.id.to_string(),
                    message,
                },
            ));
        }
        tags.sort_by(|(a_created, a), (b_created, b)| {
            b_created.cmp(a_created).then_with(|| a.name.cmp(&b.name))
        });
        Ok(tags.into_iter().map(|(_, tag)| tag).collect())
    }

    fn cli_list(&self) -> Result<Vec<Tag>> {
        let output = self.repo.reading([
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:strip=2)%01%(objectname)%01%(*objectname)%01%(contents:subject)",
            "refs/tags",
        ]).stdout()?;
        let mut tags = Vec::new();
        for line in output.lines() {
            let mut fields = line.splitn(4, |&byte| byte == 1);
            let (Some(name), Some(id), Some(peeled), Some(subject)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("unexpected git for-each-ref line {:?}", line.as_bstr());
            };
            let hash = if peeled.is_empty() { id } else { peeled };
            let message = if peeled.is_empty() {
                // A lightweight tag's subject is its commit's.
                let commit = self.repo.gix.find_commit(ObjectId::from_hex(hash)?)?;
                first_line(commit.message_raw()?)
            } else {
                subject.to_str_lossy().into_owned()
            };
            tags.push(Tag {
                name: name.to_str_lossy().into_owned(),
                hash: hash.to_str_lossy().into_owned(),
                message,
            });
        }
        Ok(tags)
    }

    /// The names of the tags at commit `hash`, a line each.
    pub fn at(&self, hash: &str) -> Result<String> {
        self.repo.reading(["tag", "--points-at", hash]).line()
    }

    /// Tags `at`, or `HEAD`, as `name`: annotated with `message` unless it is blank, else
    /// lightweight, as lazygit's tag commands. A lightweight tag can't be signed, so
    /// `tag.gpgSign`, with which git would demand a message, is overridden for it.
    pub fn create_command(&self, name: &str, at: Option<&str>, message: &str) -> GitCommand {
        let mut args = vec!["tag"];
        if message.trim().is_empty() {
            args.extend(["--no-sign", "--", name]);
            args.extend(at);
        } else {
            args.push(name);
            args.extend(at);
            args.extend(["-m", message]);
        }
        self.repo.writing(args)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        self.repo.run_git(&["tag", "-d", name])
    }

    /// `git push` of tag `name` to `remote`.
    pub fn push_command(&self, remote: &str, name: &str) -> GitCommand {
        self.repo.writing(["push", remote, "tag", name])
    }
}

fn first_line(message: &gix::bstr::BStr) -> String {
    message
        .lines()
        .next()
        .unwrap_or_default()
        .to_str_lossy()
        .trim()
        .to_owned()
}
