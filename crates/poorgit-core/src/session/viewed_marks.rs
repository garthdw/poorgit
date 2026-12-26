//! The files that the user marks as viewed, or as not, held back a moment for one request to send
//! several.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use poorgit_hosting::pull_request::Reviewable;

use crate::lock;

/// How long marks wait for another after the last one.
const DELAY: Duration = Duration::from_secs(2);
/// How many files are enough not to wait for more.
const ENOUGH_FILES: usize = 5;
/// How long `finish` waits, as the user may be waiting for it to quit.
pub(crate) const FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Marks on files of one pull request, to send together.
#[derive(Debug)]
pub(crate) struct Batch {
    pub pull_request: Reviewable,
    /// Whether each file is viewed, as it was marked last.
    files: BTreeMap<String, bool>,
    /// How many `ReviewCommand::MarkViewed` it answers.
    pub marks: usize,
    last_added: Instant,
}

impl Batch {
    /// The files to mark as `viewed`, or as not.
    pub fn paths(&self, viewed: bool) -> Vec<String> {
        let files = self.files.iter().filter(|&(_, &is)| is == viewed);
        files.map(|(path, _)| path.clone()).collect()
    }
}

/// How long marks on as many `files` still wait for more, `waited` after the last one.
fn time_left(files: usize, waited: Duration) -> Duration {
    if files >= ENOUGH_FILES {
        return Duration::ZERO;
    }
    DELAY.saturating_sub(waited)
}

#[derive(Debug, Default)]
struct State {
    /// The next to send first.
    waiting: Vec<Batch>,
    /// Whether a thread is going through `waiting`, which sends one batch at a time for a later
    /// mark on a file to be made after an earlier one.
    is_sending: bool,
    /// Whether to send what waits without waiting for more, until nothing is left.
    is_hurried: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ViewedMarks {
    state: Mutex<State>,
    changed: Condvar,
}

impl ViewedMarks {
    /// Adds marks on the files at `paths`, and says whether the caller is to start a thread that
    /// sends each batch `next_due` gives, as none is running.
    #[must_use]
    pub fn add(&self, pull_request: Reviewable, paths: Vec<String>, viewed: bool) -> bool {
        let mut state = lock(&self.state);
        let files = paths.into_iter().map(|path| (path, viewed));
        // A mark is only for the head whose files the user was shown.
        let batch = state.waiting.iter_mut().find(|batch| {
            batch.pull_request.id == pull_request.id && batch.pull_request.head == pull_request.head
        });
        if let Some(batch) = batch {
            batch.files.extend(files);
            batch.marks += 1;
            batch.last_added = Instant::now();
        } else {
            state.waiting.push(Batch {
                pull_request,
                files: files.collect(),
                marks: 1,
                last_added: Instant::now(),
            });
        }
        self.changed.notify_all();
        !std::mem::replace(&mut state.is_sending, true)
    }

    /// Waits for the next batch to be due, or gives none once all are sent.
    pub fn next_due(&self) -> Option<Batch> {
        let mut state = lock(&self.state);
        loop {
            let Some(next) = state.waiting.first() else {
                state.is_sending = false;
                state.is_hurried = false;
                self.changed.notify_all();
                return None;
            };
            let time_left = time_left(next.files.len(), next.last_added.elapsed());
            if state.is_hurried || time_left.is_zero() {
                return Some(state.waiting.remove(0));
            }
            (state, _) = (self.changed.wait_timeout(state, time_left))
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether marks are waiting to be sent or are being sent now.
    pub fn is_sending(&self) -> bool {
        lock(&self.state).is_sending
    }

    /// Has the marks waiting sent without waiting for more.
    pub fn hurry(&self) {
        let mut state = lock(&self.state);
        state.is_hurried = state.is_sending;
        self.changed.notify_all();
    }

    /// Has the marks waiting sent, and waits until they are, though not for ever.
    pub fn finish(&self) {
        self.hurry();
        let state = lock(&self.state);
        drop(
            self.changed
                .wait_timeout_while(state, FINISH_TIMEOUT, |state| state.is_sending)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_more_until_a_while_after_the_last_or_there_are_enough() {
        assert_eq!(time_left(1, Duration::ZERO), DELAY);
        assert_eq!(time_left(4, DELAY / 4), DELAY * 3 / 4);
        assert_eq!(time_left(1, DELAY * 2), Duration::ZERO);
        assert_eq!(time_left(5, Duration::ZERO), Duration::ZERO);
    }
}
