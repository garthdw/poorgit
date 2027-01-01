//! The commits that the commits panel lists, and the filter of the log.

use std::collections::HashSet;

use poorgit_core::{COMMIT_LIMIT, Command, GraphedCommits};
use poorgit_git::{Commit, LogFilter};

use crate::commits::CommitList;
use crate::list::{List, Listed};

/// How near the last commit read a selected one is for the rest to be read, as lazygit's
/// `loadAllCommitsMargin`.
const LOAD_ALL_COMMITS_MARGIN: usize = 100;

/// The filter of the log, while the commits panel lists only what it leaves.
#[derive(Debug)]
struct Filtering {
    filter: LogFilter,
    /// All the commits, which refreshes go on reading.
    all: CommitList,
    /// Whether what the filter leaves has been read, at least once.
    applied: bool,
    /// Whether it is being read.
    reading: bool,
    /// Whether it has to be read again, once what is being read is there or at the next refresh.
    stale: bool,
}

/// What reading the commits that the filter leaves came to.
pub struct Filtered {
    pub error: Option<String>,
    /// Whether they have to be read again already.
    pub is_stale: bool,
}

#[derive(Debug, Default)]
pub struct CommitLog {
    /// Those that the filter leaves, if there is one.
    listed: CommitList,
    filtering: Option<Filtering>,
}

/// Reads what `filter` leaves, `limit` commits at most.
fn load(filter: &LogFilter, limit: Option<usize>) -> Command {
    Command::LoadFilteredCommits {
        filter: filter.clone(),
        limit,
    }
}

impl CommitLog {
    /// The commits to list.
    pub fn listed(&self) -> &CommitList {
        &self.listed
    }

    pub fn listed_mut(&mut self) -> &mut Listed<Commit> {
        &mut self.listed.listed
    }

    /// The commits as a refresh reads them, whether or not only some are listed.
    pub fn all(&self) -> &CommitList {
        match &self.filtering {
            Some(filtering) => &filtering.all,
            None => &self.listed,
        }
    }

    fn all_mut(&mut self) -> &mut CommitList {
        match &mut self.filtering {
            Some(filtering) => &mut filtering.all,
            None => &mut self.listed,
        }
    }

    /// Takes in those that a refresh `read`, at most `limit`, in a view `height` rows tall.
    pub fn refreshed(&mut self, read: GraphedCommits, limit: Option<usize>, height: usize) {
        let all = self.all_mut();
        if !all.has_more_than(limit) {
            all.set(read, limit, height);
        }
    }

    /// Marks the commits that are the heads of the stack's branches.
    pub fn mark_stack(&mut self, heads: HashSet<String>) {
        self.all_mut().stack_branch_heads = heads;
    }

    pub fn filter(&self) -> Option<&LogFilter> {
        self.filtering.as_ref().map(|filtering| &filtering.filter)
    }

    /// Whether what the filter leaves is still to be read for the first time.
    pub fn is_applying_filter(&self) -> bool {
        (self.filtering.as_ref()).is_some_and(|filtering| !filtering.applied)
    }

    /// Lists only what `filter` leaves from now on, once it is read.
    pub fn start_filtering(&mut self, filter: LogFilter) -> Command {
        let shown = std::mem::take(&mut self.listed);
        let all = self.filtering.take().map_or(shown, |before| before.all);
        self.listed.limit = Some(COMMIT_LIMIT);
        let load = load(&filter, self.listed.limit);
        self.filtering = Some(Filtering {
            filter,
            all,
            applied: false,
            reading: true,
            stale: false,
        });
        load
    }

    /// Lists every commit again, and gives the one that was selected.
    pub fn stop_filtering(&mut self) -> Option<Commit> {
        let filtered = std::mem::replace(&mut self.listed, self.filtering.take()?.all);
        self.listed.listed.list.range = None;
        filtered.listed.selected().cloned()
    }

    /// Selects `commit` in a view `height` rows tall, if it is among those listed.
    pub fn select_again(&mut self, commit: Option<&Commit>, height: usize) {
        let place = commit
            .filter(|commit| !commit.hash.is_empty())
            .and_then(|commit| self.listed.position_of(&commit.hash));
        let Listed { items, list, .. } = &mut self.listed.listed;
        match place {
            Some(place) => list.select(place, items.len(), height),
            None => list.scroll_as_little(items.len(), height),
        }
    }

    /// Whether to read the commits that a refresh doesn't give again. Filtering them can be a walk
    /// through the whole history, so that is only for a log that may have changed.
    pub fn must_read_again(&self, log_may_have_changed: bool) -> bool {
        (self.filtering.as_ref()).is_none_or(|filtering| log_may_have_changed || filtering.stale)
    }

    /// Has the next refresh read what the filter leaves again, whether or not the log changed.
    pub fn filter_again_after_refresh(&mut self) {
        if let Some(filtering) = &mut self.filtering {
            filtering.stale = true;
        }
    }

    /// Reads what the filter leaves again. Only once at a time, as it can take longer than it does
    /// for the next refresh to come.
    pub fn refresh_filtered(&mut self) -> Option<Command> {
        let filtering = self.filtering.as_mut()?;
        if std::mem::replace(&mut filtering.reading, true) {
            filtering.stale = true;
            return None;
        }
        filtering.stale = false;
        Some(load(&filtering.filter, self.listed.limit))
    }

    /// Takes in what `filter` leaves, at most `limit`, in a view `height` rows tall, unless another
    /// is in use by now.
    pub fn filtered(
        &mut self,
        filter: &LogFilter,
        limit: Option<usize>,
        read: Result<GraphedCommits, String>,
        height: usize,
    ) -> Option<Filtered> {
        let filtering = self.filtering.as_mut().filter(|it| it.filter == *filter)?;
        filtering.reading = false;
        filtering.applied = true;
        let is_stale = std::mem::take(&mut filtering.stale);
        let error = match read {
            Ok(_) if self.listed.has_more_than(limit) => None,
            Ok(read) => {
                let heads = filtering.all.stack_branch_heads.clone();
                self.listed.set(read, limit, height);
                self.listed.stack_branch_heads = heads;
                None
            }
            Err(error) => {
                filtering.stale = true;
                Some(error)
            }
        };
        Some(Filtered { error, is_stale })
    }

    /// Reads the rest of the commits listed, if there may be more, once `row` is near the last.
    pub fn read_rest(&mut self, row: usize) -> Option<Command> {
        start_reading_rest(&mut self.listed, row)?;
        Some(match &mut self.filtering {
            Some(filtering) => {
                filtering.reading = true;
                load(&filtering.filter, None)
            }
            None => Command::LoadAllCommits,
        })
    }

    /// Reads all the commits, filtered or not, unless they are.
    pub fn read_all(&mut self) -> Option<Command> {
        let all = self.all_mut();
        all.limit.take()?;
        all.listed.start_reading();
        Some(Command::LoadAllCommits)
    }

    #[cfg(test)]
    pub fn commits_mut(&mut self) -> &mut CommitList {
        &mut self.listed
    }
}

/// Starts reading the rest of `commits`, if there may be more, once `row` is near the last one
/// read, as lazygit does.
pub fn start_reading_rest(commits: &mut CommitList, row: usize) -> Option<()> {
    let len = commits.listed.len();
    let near_end = |limit: &mut usize| len >= *limit && row + LOAD_ALL_COMMITS_MARGIN > *limit;
    commits.limit.take_if(near_end)?;
    commits.listed.start_reading();
    Some(())
}
