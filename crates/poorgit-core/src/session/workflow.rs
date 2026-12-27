//! What goes on over several commands and refreshes, which a session sees through itself.

use poorgit_git::{Discards, File, Operation, OperationStep, PatchStep, ReflogEntry, Stop};

use crate::protocol::Event;
use crate::rebase::{AfterSquashMerge, RebaseFailure, RebaseOp};
use crate::staging::DiscardOp;

/// What the operation under way has left the session to do, as refreshes see it through.
#[derive(Debug, Default)]
pub(crate) struct Workflow {
    /// Where the operation under way stopped for conflicts at the frontend's asking, so that
    /// `Event::ConflictsResolved` says when they are resolved.
    stopped_here: Option<Stop>,
    /// Whether the last refresh found conflicted files.
    had_conflicts: bool,
    /// What a custom patch's move has left to do once the conflicts it stopped for are resolved,
    /// in place of continuing the rebase.
    steps_left: Vec<PatchStep>,
    /// The rebase they are for, unless it is done.
    steps_rebase: Option<String>,
    /// Whether every change of something was just discarded, for the refresh after to end a
    /// squash merge left with none.
    discarded_all: bool,
}

/// What a refresh leaves the session to do.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AfterRefresh {
    /// Where the operation is whose conflicts are all resolved, to offer to continue.
    pub resolved: Option<Stop>,
    /// The message of the stash entry with the changes that a patch's move, given up on, stashed.
    pub left_stashed: Option<String>,
    /// Whether to abort the squash merge under way, as lazygit's
    /// `AbortSquashMergeIfNoChangesAreLeft`.
    pub aborts_squash_merge: bool,
}

impl Workflow {
    /// What to run in place of `op`, if anything: continuing or skipping a rebase that a custom
    /// patch's move stopped takes the steps it has left, as lazygit's `onSuccessfulContinue`.
    pub(crate) fn resume(
        &mut self,
        op: &RebaseOp,
        stop: Option<&Stop>,
    ) -> Result<Option<RebaseOp>, RebaseFailure> {
        if self.steps_left.is_empty() || !self.are_steps_for(stop) {
            return Ok(None);
        }
        let (stage, skip) = match op {
            RebaseOp::Step(Operation::Rebase, OperationStep::Continue) => (Vec::new(), false),
            RebaseOp::StageAndContinue { stop, stage } if stop.operation == Operation::Rebase => {
                (stage.clone(), false)
            }
            RebaseOp::Step(Operation::Rebase, OperationStep::Skip) => (Vec::new(), true),
            _ => return Ok(None),
        };
        if skip {
            match self.steps_left.first_mut() {
                Some(step) if *step == PatchStep::Continue => *step = PatchStep::Skip,
                _ => {
                    return Err(RebaseFailure::Failed(
                        "Can't skip: the patch being moved would be lost".into(),
                    ));
                }
            }
        }
        let steps = std::mem::take(&mut self.steps_left);
        Ok(Some(RebaseOp::Resume { stage, steps }))
    }

    /// Whether the steps left are for the rebase under way at `stop`.
    fn are_steps_for(&self, stop: Option<&Stop>) -> bool {
        let rebase = stop.and_then(|stop| stop.rebase.as_ref());
        rebase.is_some() && self.steps_rebase.as_ref() == rebase
    }

    /// Takes back `steps`, which `resume` gave at `stop` and weren't started.
    pub(crate) fn not_resumed(&mut self, mut steps: Vec<PatchStep>, stop: Option<Stop>) {
        if let Some(step) = steps.first_mut()
            && *step == PatchStep::Skip
        {
            *step = PatchStep::Continue;
        }
        self.keep_steps(steps, stop.as_ref());
    }

    fn keep_steps(&mut self, steps: Vec<PatchStep>, stop: Option<&Stop>) {
        self.steps_left = steps;
        self.steps_rebase = stop.and_then(|stop| stop.rebase.clone());
    }

    /// Takes in how `op` went, leaving what is under way at `stop`.
    pub(crate) fn rebased(
        &mut self,
        op: &RebaseOp,
        result: &Result<(), RebaseFailure>,
        stop: Option<Stop>,
    ) {
        match result {
            Err(RebaseFailure::Conflicts { left, .. }) => {
                // Others can stop for conflicts in a rebase that a patch's move has stopped.
                if !left.is_empty() {
                    self.keep_steps(left.clone(), stop.as_ref());
                }
                self.stopped_here = stop.filter(|_| {
                    !matches!(
                        op,
                        RebaseOp::SquashMerge {
                            after: AfterSquashMerge::LeaveUncommitted,
                            ..
                        }
                    )
                });
            }
            Err(RebaseFailure::StepFailed { left, .. }) => {
                self.keep_steps(left.clone(), stop.as_ref());
            }
            _ => {}
        }
    }

    /// Takes in what `event` says was discarded.
    pub(crate) fn saw(&mut self, event: &Event) {
        if let Event::Discarded {
            op: DiscardOp::Files { discards, .. },
            result: Ok(()),
        } = event
        {
            self.discarded_all = *discards == Discards::All;
        }
    }

    /// Takes in a refresh finding `files` and `stash` while what is under way is at `stop`.
    pub(crate) fn refreshed(
        &mut self,
        files: &[File],
        stop: Option<&Stop>,
        stash: &[ReflogEntry],
    ) -> AfterRefresh {
        // A merge that a rebase makes again can be aborted alone, leaving the rebase stopped there.
        let place = |stop: &Stop| (stop.rebase.clone(), stop.at.clone());
        if self.stopped_here.as_ref().map(place) != stop.map(place) {
            self.stopped_here = None;
        }
        let left_stashed = if self.are_steps_for(stop) {
            None
        } else {
            std::mem::take(&mut self.steps_left)
                .into_iter()
                .find_map(|step| match step {
                    PatchStep::StashPop(entry) => entry,
                    _ => None,
                })
                .and_then(|hash| stash.iter().find(|entry| entry.hash == hash))
                .map(|entry| entry.message.clone())
        };
        let conflicted = files.iter().any(File::has_merge_conflicts);
        let resolved = self.had_conflicts && !conflicted && self.stopped_here.is_some();
        self.had_conflicts = conflicted;
        // A squash merge whose changes are all discarded is kept under way by its `SQUASH_MSG`,
        // and would give the next commit its message. Untracked files don't count, as it stages
        // those it adds.
        let aborts_squash_merge = std::mem::take(&mut self.discarded_all)
            && stop.is_some_and(|stop| stop.operation == Operation::SquashMerge)
            && !files
                .iter()
                .any(|file| file.is_tracked() || file.has_staged_changes());
        AfterRefresh {
            resolved: stop.filter(|_| resolved).cloned(),
            left_stashed,
            aborts_squash_merge,
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use pretty_assertions::assert_eq;

    use super::*;

    fn file_a(status: &[u8; 2]) -> Vec<File> {
        vec![File {
            path: "a".into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }]
    }

    /// Where `operation` has stopped, in no rebase but its own.
    fn at(operation: Operation) -> Stop {
        Stop {
            operation,
            rebase: (operation == Operation::Rebase).then(|| "one".into()),
            at: "pick".into(),
        }
    }

    /// Has `op` stop for conflicts at `stop`, with these steps `left`.
    fn stopped(workflow: &mut Workflow, op: &RebaseOp, stop: Option<Stop>, left: &[PatchStep]) {
        let result = Err(RebaseFailure::Conflicts {
            operation: stop.as_ref().map(|stop| stop.operation),
            left: left.to_vec(),
        });
        workflow.rebased(op, &result, stop);
    }

    fn resumed(workflow: &mut Workflow, op: &RebaseOp) -> Result<Option<RebaseOp>, RebaseFailure> {
        workflow.resume(op, Some(&at(Operation::Rebase)))
    }

    fn resume(stage: &[&str], steps: Vec<PatchStep>) -> Option<RebaseOp> {
        Some(RebaseOp::Resume {
            stage: stage.iter().map(|&path| path.into()).collect(),
            steps,
        })
    }

    const CONTINUE: RebaseOp = RebaseOp::Step(Operation::Rebase, OperationStep::Continue);
    const SKIP: RebaseOp = RebaseOp::Step(Operation::Rebase, OperationStep::Skip);

    #[test]
    fn resumes_a_patchs_move_once_its_conflicts_are_resolved() -> Result<()> {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::AmendHead, PatchStep::Continue];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        assert_eq!(
            resumed(&mut workflow, &CONTINUE),
            Ok(resume(&[], left.clone()))
        );
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(None), "taken once");

        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        let stage = RebaseOp::StageAndContinue {
            stop: at(Operation::Rebase),
            stage: vec!["a".into()],
        };
        assert_eq!(
            resumed(&mut workflow, &stage),
            Ok(resume(&["a"], left.clone()))
        );

        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        let merge = RebaseOp::Step(Operation::Merge, OperationStep::Continue);
        assert_eq!(
            resumed(&mut workflow, &merge),
            Ok(None),
            "a merge has no steps"
        );
        workflow.refreshed(&[], None, &[]);
        assert_eq!(
            resumed(&mut workflow, &CONTINUE),
            Ok(None),
            "aborting forgets them"
        );
        Ok(())
    }

    #[test]
    fn takes_back_what_wasnt_resumed() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        let Ok(Some(RebaseOp::Resume { steps, .. })) = resumed(&mut workflow, &SKIP) else {
            panic!("nothing to resume");
        };
        workflow.not_resumed(steps, Some(at(Operation::Rebase)));
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_as_continuing_fails() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        let failed = Err(RebaseFailure::StepFailed {
            error: "file: needs merge".into(),
            left: left.clone(),
        });
        workflow.rebased(&CONTINUE, &failed, Some(at(Operation::Rebase)));
        workflow.refreshed(&file_a(b"UU"), Some(&at(Operation::Rebase)), &[]);
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_through_another_operation() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        let merge = RebaseOp::Merge {
            branch: "feature".into(),
            variant: poorgit_git::MergeVariant::Regular,
        };
        let in_rebase = Stop {
            operation: Operation::Merge,
            ..at(Operation::Rebase)
        };
        stopped(&mut workflow, &merge, Some(in_rebase), &[]);
        workflow.refreshed(&[], Some(&at(Operation::Rebase)), &[]);
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn skips_a_commit_a_patchs_move_stopped_at() {
        let mut workflow = Workflow::default();
        let left = [PatchStep::Continue, PatchStep::StashPop(None)];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        assert_eq!(
            resumed(&mut workflow, &SKIP),
            Ok(resume(
                &[],
                vec![PatchStep::Skip, PatchStep::StashPop(None)]
            ))
        );

        let left = vec![PatchStep::AmendHead, PatchStep::Continue];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        assert!(
            matches!(resumed(&mut workflow, &SKIP), Err(RebaseFailure::Failed(_))),
            "the patch itself conflicts"
        );
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
        let mut workflow = Workflow::default();
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &[]);
        let stop = at(Operation::Rebase);
        let mut refreshed = |status| workflow.refreshed(&file_a(status), Some(&stop), &[]);
        assert_eq!(refreshed(b"UU"), AfterRefresh::default());
        assert_eq!(refreshed(b"M ").resolved, Some(stop.clone()));
        assert_eq!(refreshed(b"M ").resolved, None);
    }

    #[test]
    fn leaves_conflicts_it_didnt_stop_for_to_be_continued_by_hand() {
        let mut workflow = Workflow::default();
        let merge = at(Operation::Merge);
        workflow.refreshed(&file_a(b"UU"), Some(&merge), &[]);
        let refreshed = workflow.refreshed(&file_a(b"M "), Some(&merge), &[]);
        assert_eq!(refreshed.resolved, None);

        // Nor those that what it did stop for was continued to elsewhere, or another rebase's.
        let here = at(Operation::Rebase);
        for elsewhere in [
            Stop {
                at: "pick, then pick".into(),
                ..here.clone()
            },
            Stop {
                rebase: Some("another".into()),
                ..here.clone()
            },
        ] {
            stopped(&mut workflow, &CONTINUE, Some(here.clone()), &[]);
            workflow.refreshed(&file_a(b"UU"), Some(&here), &[]);
            workflow.refreshed(&file_a(b"UU"), Some(&elsewhere), &[]);
            let refreshed = workflow.refreshed(&file_a(b"M "), Some(&elsewhere), &[]);
            assert_eq!(refreshed.resolved, None);
        }
    }

    #[test]
    fn offers_to_continue_a_rebase_whose_merge_was_aborted_alone() {
        let mut workflow = Workflow::default();
        let rebase = at(Operation::Rebase);
        let merge = Stop {
            operation: Operation::Merge,
            ..rebase.clone()
        };
        stopped(&mut workflow, &CONTINUE, Some(merge.clone()), &[]);
        workflow.refreshed(&file_a(b"UU"), Some(&merge), &[]);
        let refreshed = workflow.refreshed(&[], Some(&rebase), &[]);
        assert_eq!(refreshed.resolved, Some(rebase));
    }

    #[test]
    fn runs_what_a_patchs_move_has_left_in_no_other_rebase() {
        let mut workflow = Workflow::default();
        let left = [PatchStep::AmendHead, PatchStep::Continue];
        stopped(&mut workflow, &CONTINUE, Some(at(Operation::Rebase)), &left);
        let another = Stop {
            rebase: Some("another".into()),
            ..at(Operation::Rebase)
        };
        assert_eq!(workflow.resume(&CONTINUE, Some(&another)), Ok(None));
        workflow.refreshed(&[], Some(&another), &[]);
        assert_eq!(resumed(&mut workflow, &CONTINUE), Ok(None), "forgotten");
    }

    #[test]
    fn says_what_a_patchs_move_given_up_on_left_stashed() {
        let entry = ReflogEntry {
            hash: "abc".into(),
            timestamp: 0,
            message: "On main: Auto-stashing changes".into(),
            amends: None,
        };
        let stash = std::slice::from_ref(&entry);
        let pop = PatchStep::StashPop(Some("abc".into()));
        for (stop, left) in [
            // Applying the patch to the index conflicted, its rebase done.
            (None, vec![pop.clone()]),
            (Some(at(Operation::Rebase)), vec![PatchStep::Continue, pop]),
        ] {
            let mut workflow = Workflow::default();
            stopped(&mut workflow, &CONTINUE, stop.clone(), &left);
            if stop.is_some() {
                let refreshed = workflow.refreshed(&[], stop.as_ref(), stash);
                assert_eq!(refreshed.left_stashed, None, "still to be put back");
            }
            let refreshed = workflow.refreshed(&[], None, stash);
            assert_eq!(refreshed.left_stashed.as_ref(), Some(&entry.message));
            assert_eq!(workflow.refreshed(&[], None, stash).left_stashed, None);

            stopped(&mut workflow, &CONTINUE, stop, &left);
            let refreshed = workflow.refreshed(&[], None, &[]);
            assert_eq!(refreshed.left_stashed, None, "popped by hand");
        }
    }

    #[test]
    fn leaves_a_squash_merge_left_uncommitted_to_the_user() {
        for (after, offered) in [
            (AfterSquashMerge::LeaveUncommitted, None),
            (AfterSquashMerge::Commit, Some(Operation::SquashMerge)),
        ] {
            let mut workflow = Workflow::default();
            let squash = RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: String::new(),
                after,
            };
            let stop = at(Operation::SquashMerge);
            stopped(&mut workflow, &squash, Some(stop.clone()), &[]);
            workflow.refreshed(&file_a(b"UU"), Some(&stop), &[]);
            let refreshed = workflow.refreshed(&file_a(b"M "), Some(&stop), &[]);
            assert_eq!(refreshed.resolved.map(|stop| stop.operation), offered);
        }
    }

    #[test]
    fn ends_a_squash_merge_whose_changes_are_all_discarded() {
        let mut workflow = Workflow::default();
        let squash = at(Operation::SquashMerge);
        workflow.saw(&Event::Discarded {
            op: DiscardOp::Files {
                discards: poorgit_git::Discards::All,
                files: file_a(b"A "),
                directories: Vec::new(),
            },
            result: Ok(()),
        });
        assert!(
            workflow
                .refreshed(&file_a(b"??"), Some(&squash), &[])
                .aborts_squash_merge
        );
        assert!(
            !workflow
                .refreshed(&[], Some(&squash), &[])
                .aborts_squash_merge,
            "only on the refresh after a discard"
        );
    }
}
