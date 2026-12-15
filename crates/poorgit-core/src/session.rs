//! A repository open in a frontend: it takes commands and answers with events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use poorgit_config as config;
use poorgit_git::{GitCommand, Repo};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};

use crate::{COMMIT_LIMIT, Snapshot, lock, read_snapshot};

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
    Refreshed(Result<Box<Snapshot>, String>),
    /// The background fetch finished, whether or not it succeeded, and its refresh follows.
    Fetched,
}

/// The settings a session works by.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub git: config::Git,
    pub refresher: config::Refresher,
}

/// When each working tree was last fetched in the background, shared by the sessions of one
/// process so that a repository opened again isn't fetched again within the interval.
#[derive(Debug, Clone, Default)]
pub struct FetchTimes(Arc<Mutex<HashMap<PathBuf, Instant>>>);

impl FetchTimes {
    /// When the working tree at `workdir` is next fetched: at once, unless it was within
    /// `period`, as lazygit's `onSwitchToNewRepo` has it.
    fn next(&self, workdir: &Path, period: Duration) -> Instant {
        let now = Instant::now();
        lock(&self.0)
            .get(workdir)
            .map_or(now, |fetched| (*fetched + period).max(now))
    }

    fn fetching(&self, workdir: &Path) {
        lock(&self.0).insert(workdir.to_owned(), Instant::now());
    }
}

/// One repository open in a frontend. It refreshes and fetches in the background as its
/// settings say, on the tokio runtime it was opened on, until it is dropped.
pub struct Session {
    shared: Arc<Shared>,
    timers: Vec<JoinHandle<()>>,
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
        fetched: FetchTimes,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let Settings { git, refresher } = settings;
        let refresh_every = (git.auto_refresh && refresher.refresh_interval > 0)
            .then(|| Duration::from_secs(refresher.refresh_interval));
        let fetch_every = (git.auto_fetch && refresher.fetch_interval > 0)
            .then(|| Duration::from_secs(refresher.fetch_interval));
        let workdir = repo.workdir().to_owned();
        let shared = Arc::new(Shared {
            repo: Arc::new(Mutex::new(repo)),
            git,
            on_event: Box::new(on_event),
            limit_commits: AtomicBool::new(true),
        });
        let mut timers = Vec::new();
        if let Some(period) = refresh_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(Instant::now() + period, period);
                loop {
                    ticks.tick().await;
                    shared.refresh();
                }
            }));
        }
        // As lazygit's `startBackgroundFetch`.
        if let Some(period) = fetch_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(fetched.next(&workdir, period), period);
                loop {
                    ticks.tick().await;
                    fetched.fetching(&workdir);
                    shared.fetch_in_background();
                }
            }));
        }
        Self { shared, timers }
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

impl Drop for Session {
    fn drop(&mut self) {
        for timer in &self.timers {
            timer.abort();
        }
    }
}

fn every(start: Instant, period: Duration) -> Interval {
    let mut interval = tokio::time::interval_at(start, period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

impl Shared {
    fn refresh(self: &Arc<Self>) {
        let shared = self.clone();
        tokio::task::spawn_blocking(move || shared.refresh_now());
    }

    fn refresh_now(&self) {
        let commit_limit = self
            .limit_commits
            .load(Ordering::Relaxed)
            .then_some(COMMIT_LIMIT);
        let snapshot = read_snapshot(&self.repo, &self.git, commit_limit)
            .map(Box::new)
            .map_err(|error| format!("{error:#}"));
        (self.on_event)(Event::Refreshed(snapshot));
    }

    /// Fetches without asking for credentials, then refreshes, as lazygit's background fetch
    /// does: a fetch that would need them is stopped.
    fn fetch_in_background(self: &Arc<Self>) {
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            // As lazygit's `FetchBackgroundCmdObj`, which isn't logged.
            let command = GitCommand {
                logged: false,
                ..lock(&shared.repo).fetch_command(shared.git.fetch_all)
            };
            if command.run_with_credentials(|_| None).is_err() {
                // As lazygit, a background fetch that fails, offline say, says nothing: the
                // next one may succeed, and the user can fetch to see why.
            }
            (shared.on_event)(Event::Fetched);
            shared.refresh_now();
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

    /// Settings that neither refresh nor fetch on their own.
    fn quiet() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                auto_fetch: false,
                ..config::Git::default()
            },
            refresher: config::Refresher::default(),
        }
    }

    fn auto_refreshing() -> Settings {
        Settings {
            git: config::Git {
                auto_fetch: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    fn auto_fetching() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    /// A session of the repository at `path`, and its events.
    fn open(
        path: &Path,
        settings: Settings,
        fetched: FetchTimes,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        let (events, received) = mpsc::unbounded_channel();
        let session = Session::open(Repo::open(path)?, settings, fetched, move |event| {
            if events.send(event).is_err() {
                // The test is over.
            }
        });
        Ok((session, received))
    }

    async fn next(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await?
            .context("the session went away")
    }

    async fn refreshed(events: &mut UnboundedReceiver<Event>) -> Result<Box<Snapshot>> {
        match next(events).await? {
            Event::Refreshed(snapshot) => snapshot.map_err(anyhow::Error::msg),
            event => anyhow::bail!("{event:?} rather than a refresh"),
        }
    }

    #[tokio::test]
    async fn refreshes_with_the_repositorys_state() -> Result<()> {
        let dir = repo_with_commits(2)?;
        git(dir.path(), &["branch", "topic"])?;
        std::fs::write(dir.path().join("new"), "new")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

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
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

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

    #[tokio::test(start_paused = true)]
    async fn refreshes_at_the_interval() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let started = Instant::now();
        let (_session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
        refreshed(&mut events).await?;
        assert_eq!(started.elapsed(), Duration::from_secs(10));
        refreshed(&mut events).await?;
        assert_eq!(started.elapsed(), Duration::from_secs(20));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_only_when_asked_without_auto_refresh() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (_session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        assert!(event.is_err(), "{event:?}");
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn stops_refreshing_once_closed() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
        drop(session);
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        assert!(matches!(event, Err(_) | Ok(None)), "{event:?}");
        Ok(())
    }

    #[tokio::test]
    async fn fetches_at_once_then_refreshes() -> Result<()> {
        let remote = repo_with_commits(1)?;
        let dir = tempfile::tempdir()?;
        let url = remote.path().to_string_lossy();
        git(dir.path(), &["clone", "-q", &url, "."])?;
        git(
            remote.path(),
            &["commit", "-q", "--allow-empty", "-m", "new"],
        )?;
        let (_session, mut events) = open(dir.path(), auto_fetching(), FetchTimes::default())?;

        let fetched = next(&mut events).await?;
        assert!(matches!(fetched, Event::Fetched), "{fetched:?}");
        let snapshot = refreshed(&mut events).await?;

        let origin = snapshot
            .remotes
            .iter()
            .find(|remote| remote.name == "origin");
        let main = origin.and_then(|origin| origin.branches.iter().find(|b| b.name == "main"));
        let new = git(remote.path(), &["rev-parse", "main"])?;
        assert_eq!(main.map(|main| main.hash.as_str()), Some(new.trim()));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn waits_to_fetch_a_repository_fetched_within_the_interval() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let workdir = Repo::open(dir.path())?.workdir().to_owned();
        let fetched = FetchTimes::default();
        fetched.fetching(&workdir);
        let last = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        let (_session, _events) = open(dir.path(), auto_fetching(), fetched.clone())?;
        let last_fetched = || lock(&fetched.0).get(&workdir).copied();

        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(last_fetched(), Some(last));
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(last_fetched(), Some(last + Duration::from_secs(60)));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn fetches_a_repository_opened_again_an_interval_after_it_last_was() {
        let period = Duration::from_secs(60);
        let (repo, submodule) = (Path::new("repo"), Path::new("repo/submodule"));
        let fetched = FetchTimes::default();
        let started = Instant::now();
        assert_eq!(fetched.next(repo, period), started, "at once, at first");
        fetched.fetching(repo);

        tokio::time::advance(Duration::from_secs(20)).await;
        let now = Instant::now();
        assert_eq!(
            fetched.next(submodule, period),
            now,
            "at once, never fetched"
        );
        assert_eq!(fetched.next(repo, period), started + period);

        tokio::time::advance(Duration::from_secs(50)).await;
        let now = Instant::now();
        assert_eq!(
            fetched.next(repo, period),
            now,
            "at once, the interval is up"
        );
    }

    #[test]
    fn quits_while_fetching_in_the_background() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["remote", "add", "origin", "."])?;
        let slow = "touch fetching; sleep 3;";
        git(dir.path(), &["config", "remote.origin.uploadpack", slow])?;
        let runtime = tokio::runtime::Runtime::new()?;
        let _session = runtime.block_on(async {
            let opened = open(dir.path(), auto_fetching(), FetchTimes::default());
            tokio::time::sleep(Duration::from_millis(200)).await;
            opened
        })?;
        let quitting = std::time::Instant::now();
        drop(runtime);
        assert!(quitting.elapsed() < Duration::from_secs(2));
        assert!(dir.path().join("fetching").exists());
        Ok(())
    }
}
