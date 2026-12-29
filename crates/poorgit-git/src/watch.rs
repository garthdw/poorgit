//! Watching a repository for changes made outside poorgit.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use gix::notify::{AsyncRepositoryMonitor, Changes, CoverageStatus, Options, Outcome};

use crate::Repo;
use crate::command_log::{CommandLog, Logged};

/// The least time between two changes to the working tree that `Watch::changed` tells of, so that
/// a program that keeps writing files doesn't have them read without a break.
const WORKTREE_INTERVAL: Duration = Duration::from_millis(500);

/// Watches a repository's git dir, and the files of its working tree that aren't ignored.
pub struct Watch {
    /// With the working tree's path, which outlasts a git dir that moves.
    monitor: AsyncRepositoryMonitor<PathBuf>,
    /// Whether a failure is logged already, as each retry of a watch fails again.
    has_failed: bool,
    /// The index as `changed` last told of it.
    index: Option<Stamp>,
    log: CommandLog,
}

/// When a file was written, and its length.
type Stamp = (SystemTime, u64);

impl Repo {
    /// Watches the repository from the first call to `Watch::changed` on. Needs a tokio runtime.
    pub fn watch(&self) -> Result<Watch> {
        let monitor = self.repo.monitor(Options {
            worktree_batch_interval: WORKTREE_INTERVAL,
            ..Options::default()
        })?;
        Ok(Watch {
            monitor: monitor.into_async(self.workdir.clone()),
            has_failed: false,
            index: None,
            log: self.git.log().clone(),
        })
    }
}

impl Watch {
    /// Waits for the repository to change, or to have changed since the last call. The first call
    /// returns as soon as the watch is in place. What a program is still writing may be half done.
    pub async fn changed(mut self) -> Result<Self> {
        loop {
            let (monitor, outcome) = self
                .monitor
                .with_blocking(|monitor, workdir| {
                    monitor.service(Instant::now(), || crate::repo::discover(workdir))
                })
                .await?;
            self.monitor = monitor;
            if let Some(error) = outcome.errors.first()
                && !self.has_failed
            {
                self.has_failed = true;
                let error = format!("Error watching the repository: {error:#}");
                self.log.log(Logged::Command(error));
            }
            if outcome.coverage == CoverageStatus::Healthy {
                self.has_failed = false;
            }
            let index = stamp(&self.monitor.monitor().layout().index);
            if outcome.has_invalidations() && !(is_only_of_index(&outcome) && index == self.index) {
                self.index = index;
                return Ok(self);
            }
            self.monitor.monitor().ready_async().await;
        }
    }
}

/// Whether nothing but the index is said to have changed. macOS says so when it is only copied, as
/// it is for each diff with untracked files.
fn is_only_of_index(outcome: &Outcome) -> bool {
    outcome.changes == Changes::index() && outcome.primary.is_none()
}

/// None without a file at `path`, or if it can't be read, which a refresh says.
fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = path.metadata().ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}
