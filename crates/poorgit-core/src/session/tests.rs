//! Tests for `Session`, split by area.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use poorgit_diff::{ChangeLine, CustomPatch};
use poorgit_git::bstr::BString;
use poorgit_git::test_support::{git, isolate, open_repo, repo_with_commits, seed_repo};
use poorgit_git::{
    DiffSide, DiscardLoss, File, Head, LineCounts, MergeStrategy, Reset, ResetMode, undo,
};
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use poorgit_hosting::forge::Forges;
#[cfg(feature = "pull-requests")]
use poorgit_hosting::pull_request::{Cache, PullRequest};
#[cfg(feature = "reviews")]
use poorgit_hosting::{
    forge::Fetched,
    pull_request::{MergeOffer, ReviewRequest, Reviewable, Threads, ViewedState},
};
#[cfg(feature = "consumers")]
use poorgit_renderer::ConsumersRequest;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::*;
#[cfg(feature = "agents")]
use crate::DiffSelection;
#[cfg(feature = "pull-requests")]
use crate::pull_requests::PullRequests;
use crate::{
    AfterSquashMerge, BisectOp, BranchFailure, BranchOp, Cancelled, CheckoutOp, CommitsOf,
    CountedDiff, DefaultBisectTerm, DiffRequest, DiscardOp, GeneratedFiles, LossFailure, PaneFile,
    RebaseFailure, RemoteOp, SelectedLines, SentChange, Snapshot, Source, StashOp, SubmoduleOp,
    SyncOp, TagOp, UndoDirection, Unfinished,
};

mod ops;
mod queue;
mod rebase;
mod rendering;
mod reviews;
mod sync;
mod timers;

/// Settings that neither refresh nor fetch on their own, nor watch once either is on.
fn quiet() -> Settings {
    Settings {
        git: config::Git {
            auto_refresh: false,
            auto_fetch: false,
            ..config::Git::default()
        },
        watches: false,
        #[cfg(any(feature = "pull-requests", feature = "reviews"))]
        forges: Forges::none(),
        ..Settings::default()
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
    open_with(path, settings, fetched, |_| {})
}

/// As `open`, calling `before` with each event before passing it on.
fn open_with(
    path: &Path,
    settings: Settings,
    fetched: FetchTimes,
    before: impl Fn(&Event) + Send + Sync + 'static,
) -> Result<(Session, UnboundedReceiver<Event>)> {
    isolate();
    let (events, received) = mpsc::unbounded_channel();
    let session = Session::open(open_repo(path)?, settings, fetched, move |event| {
        before(&event);
        if events.send(event).is_err() {
            // The test is over.
        }
    });
    Ok((session, received))
}

/// The next event, but for `Event::QueueChanged` and `Event::CommandLogged`, which come with every
/// change.
async fn next(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
    loop {
        let event = next_of_all(events).await?;
        if !matches!(event, Event::QueueChanged(_) | Event::CommandLogged(_)) {
            return Ok(event);
        }
    }
}

async fn next_of_all(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
    tokio::time::timeout(Duration::from_secs(60), events.recv())
        .await?
        .context("the session went away")
}

/// The event after the one that says a change started, which is to be next.
async fn made(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
    match next(events).await? {
        Event::Started(_) => next(events).await,
        event => anyhow::bail!("{event:?} before a change started"),
    }
}

async fn refreshed(events: &mut UnboundedReceiver<Event>) -> Result<Box<Snapshot>> {
    match next(events).await? {
        Event::Refreshed(snapshot) => snapshot.map_err(anyhow::Error::msg),
        event => anyhow::bail!("{event:?} rather than a refresh"),
    }
}

fn repo_with_file(before: &str, after: &str) -> Result<tempfile::TempDir> {
    let key = format!("session:repo_with_file:{before}");
    let dir = seed_repo(&key, |path| {
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "1"])?;
        std::fs::write(path.join("file1"), before)?;
        git(path, &["add", "file1"])?;
        git(path, &["commit", "-q", "-m", "file1"])?;
        Ok(())
    })?;
    std::fs::write(dir.path().join("file1"), after)?;
    Ok(dir)
}

fn unstaged_lines(lines: &[u32]) -> Vec<SelectedLines> {
    let lines = lines.iter().map(|&line| ChangeLine {
        line,
        deleted: false,
    });
    vec![SelectedLines {
        file: PaneFile {
            path: "file1".into(),
            previous_path: None,
            side: DiffSide::Unstaged,
        },
        lines: lines.collect(),
    }]
}

fn index(dir: &tempfile::TempDir) -> Result<String> {
    git(dir.path(), &["show", ":file1"])
}

fn head(dir: &tempfile::TempDir) -> Result<String> {
    let contents = std::fs::read_to_string(dir.path().join(".git/HEAD"))?;
    Ok(contents
        .trim()
        .strip_prefix("ref: refs/heads/")
        .unwrap_or_default()
        .to_owned())
}

async fn done(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
    loop {
        match next(events).await? {
            Event::Started(_) | Event::Refreshed(_) => {}
            event => return Ok(event),
        }
    }
}

async fn answers(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<Event>> {
    let mut answers = Vec::new();
    while answers.len() < count {
        let event = next(events).await?;
        if event.changed_repository() {
            answers.push(event);
        }
    }
    Ok(answers)
}

async fn until_exists(path: &Path) -> Result<()> {
    let exists = async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    Ok(tokio::time::timeout(Duration::from_secs(60), exists).await?)
}

/// A clone, on `main` and with `other` at the same commit, whose remote's `main` has moved on.
fn behind_its_remote() -> Result<(tempfile::TempDir, tempfile::TempDir)> {
    let remote = repo_with_commits(1)?;
    let dir = tempfile::tempdir()?;
    let url = remote.path().to_string_lossy();
    git(dir.path(), &["clone", "-q", &url, "."])?;
    git(dir.path(), &["branch", "-q", "--no-track", "other"])?;
    let commit = ["commit", "-q", "--allow-empty", "-m", "new"];
    git(remote.path(), &commit)?;
    Ok((remote, dir))
}

/// Has fetches in `dir` make the file `fetching`, then wait for `let_go`.
fn hold_fetches(dir: &Path) -> Result<()> {
    // Stops too once a failing test has removed the repository.
    let slow =
        "touch fetching; while [ -e fetching -a ! -e go ]; do sleep 0.02; done; git-upload-pack";
    git(dir, &["config", "remote.origin.uploadpack", slow])?;
    Ok(())
}

fn let_go(dir: &Path) -> Result<()> {
    Ok(std::fs::write(dir.join("go"), "")?)
}

/// A session of `dir` where `fetching` runs until `let_go`.
async fn open_held(dir: &Path, fetching: Command) -> Result<(Session, UnboundedReceiver<Event>)> {
    hold_fetches(dir)?;
    let (session, events) = open(dir, quiet(), FetchTimes::default())?;
    session.send(fetching);
    until_exists(&dir.join("fetching")).await?;
    Ok((session, events))
}

fn pull(branch: &str) -> Command {
    Command::Change(Change::Sync(SyncOp::Pull {
        branch: branch.into(),
        upstream: None,
        reconcile: None,
    }))
}

fn create_tag(name: &str) -> Command {
    Command::Change(Change::Tag(TagOp::Create {
        name: name.into(),
        at: None,
        message: String::new(),
    }))
}
