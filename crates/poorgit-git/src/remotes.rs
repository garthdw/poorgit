//! The remotes and the branches fetched from them.

use anyhow::Result;
use gix::bstr::ByteSlice as _;

use crate::command::check_output;
use crate::sync::distinct;
use crate::{GitCommand, NewUpstream, Refs, Repo};

/// A remote, with the branches fetched from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// Where it is fetched from.
    pub url: String,
    pub branches: Vec<RemoteBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBranch {
    /// Its name on the remote, such as `main`.
    pub name: String,
    pub hash: String,
    pub timestamp: i64,
}

impl Repo {
    /// The configured remotes by name, each with its remote-tracking branches newest first.
    pub fn remotes(&self, refs: &Refs) -> Result<Vec<Remote>> {
        let refs = &refs.map;
        let mut remotes: Vec<Remote> = (self.remote_urls().into_iter())
            .map(|(name, url)| Remote {
                name,
                url,
                branches: Vec::new(),
            })
            .collect();
        for (name, &id) in refs {
            let Some(rest) = name.strip_prefix(b"refs/remotes/") else {
                continue;
            };
            let rest = rest.to_str_lossy();
            let Some(remote) = remotes
                .iter_mut()
                .find(|remote| rest.starts_with(&format!("{}/", remote.name)))
            else {
                continue;
            };
            let branch = &rest[remote.name.len() + 1..];
            // `origin/HEAD` names the remote's default branch, which is listed already.
            if branch == "HEAD" {
                continue;
            }
            remote.branches.push(RemoteBranch {
                name: branch.to_owned(),
                hash: id.to_string(),
                timestamp: self.history().commit_time(id)?,
            });
        }
        for remote in &mut remotes {
            remote.branches.sort_by(|a, b| {
                b.timestamp
                    .cmp(&a.timestamp)
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        remotes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(remotes)
    }

    /// The configured remotes' names and URLs.
    pub fn remote_urls(&self) -> Vec<(String, String)> {
        let url = |name: &gix::bstr::BStr| {
            let remote = self.gix.find_remote(name).ok()?;
            let url = remote.url(gix::remote::Direction::Fetch)?;
            Some(url.to_bstring().to_str_lossy().into_owned())
        };
        (self.gix.remote_names().iter())
            .map(|name| {
                let url = url(name.as_bstr()).unwrap_or_default();
                (name.to_str_lossy().into_owned(), url)
            })
            .collect()
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.run_git(&["remote", "add", name, url])
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.run_git(&["remote", "remove", name])
    }

    /// Renames remote `name` to `new_name`, if that differs, and points it at `url`.
    pub fn edit_remote(&self, name: &str, new_name: &str, url: &str) -> Result<()> {
        if name != new_name {
            self.run_git(&["remote", "rename", name, new_name])?;
        }
        self.run_git(&["remote", "set-url", new_name, url])
    }

    /// `git fetch` of `remote` alone.
    pub fn fetch_remote_command(&self, remote: &str) -> GitCommand {
        self.writing(["fetch", "--no-write-fetch-head", remote])
    }

    /// `git push --delete` of `branches`, a command for each remote.
    pub fn delete_remote_branches_commands(&self, branches: &[NewUpstream]) -> Vec<GitCommand> {
        let remotes = distinct(branches.iter().map(|branch| branch.remote.as_str()));
        remotes
            .iter()
            .map(|remote| {
                let refs = branches
                    .iter()
                    .filter(|branch| branch.remote == *remote)
                    .map(|branch| format!("refs/heads/{}", branch.branch));
                let args = ["push", remote, "--delete"].map(String::from);
                self.writing(args.into_iter().chain(refs))
            })
            .collect()
    }

    /// The first remote with the setting `key`, `remote.<name>.<key>`, of this repository. git
    /// reads it, as another program may have set it since the repository was opened.
    pub fn remote_with_setting(&self, key: &str) -> Result<Option<String>> {
        let pattern = format!(r"^remote\..*\.{key}$");
        let args = ["config", "--local", "--get-regexp", &pattern];
        let output = self.reading(args).output()?;
        // git exits with 1 when no key matches.
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        let stdout = check_output(&args, output)?;
        Ok(stdout.lines().next().and_then(|line| {
            let setting = line.split_str(" ").next()?.to_str().ok()?;
            let remote = setting.strip_prefix("remote.")?.strip_suffix(key)?;
            Some(remote.strip_suffix('.')?.to_owned())
        }))
    }

    /// Gives `remote` the setting `key`, and takes it from any other remote.
    pub fn move_remote_setting(&self, remote: &str, key: &str, value: &str) -> Result<()> {
        while let Some(marked) = self.remote_with_setting(key)? {
            let key = format!("remote.{marked}.{key}");
            self.run_git(&["config", "--local", "--unset-all", &key])?;
        }
        let key = format!("remote.{remote}.{key}");
        self.run_git(&["config", "--local", &key, value])
    }
}
