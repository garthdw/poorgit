//! What is known of the repository, beside what the side panels list.

use poorgit_core::pull_requests::PullRequests;
use poorgit_core::{BisectOp, Snapshot};
use poorgit_git::{Bisect, BisectState, Head, Operation, Stop};

#[derive(Debug, Default)]
pub struct Repository {
    /// `None` until the first refresh.
    head: Option<Head>,
    pushes_to_current: bool,
    updates_refs: bool,
    /// Where the rebase, merge or the like under way has stopped.
    stop: Option<Stop>,
    rebased_branch: Option<String>,
    /// The subject of a merge aborted in the rebase under way, which goes on without it.
    aborted_merge: Option<String>,
    bisect: Option<Bisect>,
    /// The commit of the bisect that was last selected for the user to look at.
    bisect_looked_at: Option<String>,
    /// Those of the branches, as last found.
    pull_requests: PullRequests,
}

impl Repository {
    /// Takes in what a refresh read, but for the bisect, whose commit to look at is among those
    /// that the panels are still to list.
    pub fn refreshed(&mut self, snapshot: &Snapshot) {
        self.head = Some(snapshot.head.clone());
        self.pushes_to_current = snapshot.pushes_to_current;
        self.updates_refs = snapshot.updates_refs;
        self.stop.clone_from(&snapshot.stop);
        self.rebased_branch.clone_from(&snapshot.rebased_branch);
        self.aborted_merge.clone_from(&snapshot.aborted_merge);
    }

    /// Takes in the bisect of a refresh, and gives the commit to look at if that is another now.
    pub fn bisect_refreshed(&mut self, bisect: Option<Bisect>) -> Option<&str> {
        self.bisect = bisect;
        let look_at = self.bisect.as_ref().and_then(Bisect::commit_to_look_at);
        if look_at == self.bisect_looked_at.as_deref() {
            return None;
        }
        self.bisect_looked_at = look_at.map(str::to_owned);
        self.bisect_looked_at.as_deref()
    }

    /// Takes in the bisect as `op` left it.
    pub fn bisected(&mut self, op: &BisectOp, bisect: Option<Bisect>) {
        self.bisect = bisect;
        let Some(bisect) = &self.bisect else {
            return;
        };
        if matches!(bisect.state, BisectState::Found(_)) {
            // It may be the one tested last, which the user may have moved off since.
            self.bisect_looked_at = None;
        } else if let BisectOp::Skip(skipped) = op
            && self.bisect_looked_at.as_ref() != Some(skipped)
        {
            // The selection stays, for the user to go on skipping commits near it.
            self.bisect_looked_at = bisect.commit_to_look_at().map(str::to_owned);
        }
    }

    pub fn pull_requests_found(&mut self, pull_requests: PullRequests) {
        self.pull_requests = pull_requests;
    }

    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// Whether a branch with no upstream is pushed to one of the same name.
    pub fn pushes_to_current(&self) -> bool {
        self.pushes_to_current
    }

    /// Whether a rebase moves the branches pointing at the commits it rebases.
    pub fn updates_refs(&self) -> bool {
        self.updates_refs
    }

    pub fn stop(&self) -> Option<&Stop> {
        self.stop.as_ref()
    }

    /// The rebase, merge or the like under way.
    pub fn operation(&self) -> Option<Operation> {
        self.stop.as_ref().map(|stop| stop.operation)
    }

    /// The branch that the rebase under way rebases.
    pub fn rebased_branch(&self) -> Option<&str> {
        self.rebased_branch.as_deref()
    }

    pub fn aborted_merge(&self) -> Option<&str> {
        self.aborted_merge.as_deref()
    }

    /// The bisect under way.
    pub fn bisect(&self) -> Option<&Bisect> {
        self.bisect.as_ref()
    }

    pub fn pull_requests(&self) -> &PullRequests {
        &self.pull_requests
    }
}

#[cfg(test)]
impl Repository {
    pub fn set_head(&mut self, head: Option<Head>) {
        self.head = head;
    }

    pub fn set_updates_refs(&mut self, updates_refs: bool) {
        self.updates_refs = updates_refs;
    }

    pub fn set_stop(&mut self, stop: Option<Stop>) {
        self.stop = stop;
    }

    pub fn set_aborted_merge(&mut self, subject: &str) {
        self.aborted_merge = Some(subject.to_owned());
    }
}
