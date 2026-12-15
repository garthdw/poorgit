//! A repository open in a frontend: it takes commands and answers with events.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use poorgit_config as config;
use poorgit_git::Repo;

use crate::{COMMIT_LIMIT, Snapshot, read_snapshot};

/// What a frontend asks of its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Reads the repository's state again, answered by `Event::Refreshed`.
    Refresh,
    /// Refreshes, reading every commit from now on rather than the first `COMMIT_LIMIT`.
    LoadAllCommits,
}

/// What a session tells its frontend.
#[derive(Debug)]
pub enum Event {
    /// The repository's state, or why it couldn't be read.
    Refreshed(Result<Snapshot, String>),
}

/// The settings a session works by.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub git: config::Git,
}

/// One repository open in a frontend. Its work runs on the tokio runtime it was opened on.
pub struct Session {
    shared: Arc<Shared>,
}

struct Shared {
    repo: Arc<Mutex<Repo>>,
    git: config::Git,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
    /// Whether a refresh reads only the first commits.
    limit_commits: AtomicBool,
}

impl Session {
    /// Opens `repo`, telling `on_event` what happens, from whichever thread it happens on.
    pub fn open(
        repo: Repo,
        settings: Settings,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            repo: Arc::new(Mutex::new(repo)),
            git: settings.git,
            on_event: Box::new(on_event),
            limit_commits: AtomicBool::new(true),
        });
        Self { shared }
    }

    pub fn send(&self, command: Command) {
        match command {
            Command::Refresh => self.shared.refresh(),
            Command::LoadAllCommits => {
                self.shared.limit_commits.store(false, Ordering::Relaxed);
                self.shared.refresh();
            }
        }
    }

    /// The repository, for the work a frontend still does itself.
    pub fn repo(&self) -> &Arc<Mutex<Repo>> {
        &self.shared.repo
    }
}

impl Shared {
    fn refresh(self: &Arc<Self>) {
        let shared = self.clone();
        tokio::task::spawn_blocking(move || {
            let commit_limit = shared
                .limit_commits
                .load(Ordering::Relaxed)
                .then_some(COMMIT_LIMIT);
            let snapshot = read_snapshot(&shared.repo, &shared.git, commit_limit)
                .map_err(|error| format!("{error:#}"));
            (shared.on_event)(Event::Refreshed(snapshot));
        });
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use anyhow::{Context as _, Result};
    use poorgit_git::Head;
    use poorgit_git::test_support::{git, git_command};
    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::*;

    /// A repository on `main` with `commits` commits.
    fn repo_with_commits(commits: usize) -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        let mut import = git_command(dir.path())
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()?;
        let mut stream = String::new();
        for commit in 1..=commits {
            stream.push_str(&format!(
                "commit refs/heads/main\ncommitter poorgit <poorgit@example.com> {commit} +0000\n\
                 data <<END\n{commit}\nEND\n\n"
            ));
        }
        import
            .stdin
            .take()
            .context("no stdin for fast-import")?
            .write_all(stream.as_bytes())?;
        anyhow::ensure!(import.wait()?.success(), "fast-import failed");
        git(dir.path(), &["reset", "-q", "--hard"])?;
        Ok(dir)
    }

    /// A session of the repository at `path`, and its events.
    fn open(path: &Path) -> Result<(Session, UnboundedReceiver<Event>)> {
        let (events, received) = mpsc::unbounded_channel();
        let session = Session::open(Repo::open(path)?, Settings::default(), move |event| {
            if events.send(event).is_err() {
                // The test is over.
            }
        });
        Ok((session, received))
    }

    async fn refreshed(events: &mut UnboundedReceiver<Event>) -> Result<Snapshot> {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await?
            .context("the session went away")?;
        let Event::Refreshed(snapshot) = event;
        snapshot.map_err(anyhow::Error::msg)
    }

    #[tokio::test]
    async fn refreshes_with_the_repositorys_state() -> Result<()> {
        let dir = repo_with_commits(2)?;
        git(dir.path(), &["branch", "topic"])?;
        std::fs::write(dir.path().join("new"), "new")?;
        let (session, mut events) = open(dir.path())?;

        session.send(Command::Refresh);
        let snapshot = refreshed(&mut events).await?;

        assert_eq!(snapshot.head, Head::Branch("main".into()));
        let branches: Vec<_> = snapshot.branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(branches, ["main", "topic"]);
        let files: Vec<_> = snapshot.files.iter().map(|f| f.path.to_string()).collect();
        assert_eq!(files, ["new"]);
        assert_eq!(snapshot.commits.commits.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn reads_the_first_commits_until_asked_for_all() -> Result<()> {
        let dir = repo_with_commits(COMMIT_LIMIT + 1)?;
        let (session, mut events) = open(dir.path())?;

        session.send(Command::Refresh);
        let limited = refreshed(&mut events).await?;
        assert_eq!(limited.commits.commits.len(), COMMIT_LIMIT);
        assert_eq!(limited.commit_limit, Some(COMMIT_LIMIT));

        session.send(Command::LoadAllCommits);
        let all = refreshed(&mut events).await?;
        assert_eq!(all.commits.commits.len(), COMMIT_LIMIT + 1);
        assert_eq!(all.commit_limit, None);

        session.send(Command::Refresh);
        let still_all = refreshed(&mut events).await?;
        assert_eq!(still_all.commits.commits.len(), COMMIT_LIMIT + 1);
        Ok(())
    }
}
