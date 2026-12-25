//! The fetch that a session makes on a timer, and that a sync stops.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use poorgit_git::{GitCommand, Stopper};
use tokio::time::Instant;

use crate::lock;

/// When each working tree was last fetched in the background, shared by the sessions of one
/// process so that a repository opened again isn't fetched again within the interval.
#[derive(Debug, Clone, Default)]
pub struct FetchTimes(Arc<Mutex<HashMap<PathBuf, Instant>>>);

impl FetchTimes {
    /// When the working tree at `workdir` is next fetched: at once, unless it was within
    /// `period`, as lazygit's `onSwitchToNewRepo` has it.
    pub(crate) fn next(&self, workdir: &Path, period: Duration) -> Instant {
        let now = Instant::now();
        lock(&self.0)
            .get(workdir)
            .map_or(now, |fetched| (*fetched + period).max(now))
    }

    pub(crate) fn fetching(&self, workdir: &Path) {
        lock(&self.0).insert(workdir.to_owned(), Instant::now());
    }

    #[cfg(test)]
    pub(crate) fn last(&self, workdir: &Path) -> Option<Instant> {
        lock(&self.0).get(workdir).copied()
    }
}

/// A session's background fetch, of which one is under way at a time.
#[derive(Default)]
pub(crate) struct BackgroundFetch {
    /// What stops the one under way, if any.
    under_way: Mutex<Option<Arc<Stopper>>>,
    /// Told once `under_way` is none.
    ended: Condvar,
}

impl BackgroundFetch {
    /// Has a fetch be under way until it is `run`, giving what stops it, or `None` if one is
    /// already.
    pub(crate) fn start(&self) -> Option<Arc<Stopper>> {
        let mut under_way = lock(&self.under_way);
        if under_way.is_some() {
            return None;
        }
        Some(under_way.insert(Arc::default()).clone())
    }

    /// Runs the fetch started, which `stopper` stops, without asking for credentials, as lazygit's
    /// background fetch does: one that would need them is stopped. Gives only whether it succeeded,
    /// as lazygit says nothing of one that fails, offline say: the next one may succeed, and the
    /// user can fetch to see why.
    pub(crate) fn run(&self, command: GitCommand, stopper: &Stopper) -> bool {
        // As lazygit's `FetchBackgroundCmdObj`, which isn't logged.
        let command = GitCommand {
            logged: false,
            ..command
        };
        let succeeded = command.run_stoppable(stopper, |_| None).is_ok();
        *lock(&self.under_way) = None;
        self.ended.notify_all();
        succeeded
    }

    /// Stops the background fetch, if one is under way, so that what the user asked for has the
    /// remote and the refs to itself.
    pub(crate) fn stop(&self) {
        let under_way = lock(&self.under_way);
        let Some(stopper) = &*under_way else {
            return;
        };
        stopper.stop();
        // git lets go of its locks as it ends. Something that it left behind, such as ssh sharing
        // its connection, may keep the terminal open for longer, and isn't worth waiting for.
        let ended = self
            .ended
            .wait_timeout_while(under_way, Duration::from_secs(1), |under_way| {
                under_way.is_some()
            });
        drop(ended.unwrap_or_else(PoisonError::into_inner));
    }

    #[cfg(test)]
    pub(crate) fn is_under_way(&self) -> bool {
        lock(&self.under_way).is_some()
    }
}
