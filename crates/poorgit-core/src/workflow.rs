//! What goes on over several commands and refreshes, which a session sees through itself.

use poorgit_git::{Discards, File, Operation, OperationStep, PatchStep};

use crate::protocol::Event;
use crate::rebase::{RebaseFailure, RebaseOp};
use crate::staging::DiscardOp;

/// What the operation under way has left the session to do, as refreshes see it through.
#[derive(Debug, Default)]
pub(crate) struct Workflow {
    /// Whether the operation under way stopped for conflicts at the frontend's asking, so that
    /// `Event::ConflictsResolved` says when they are resolved.
    stopped_here: bool,
    /// Whether the last refresh found conflicted files.
    had_conflicts: bool,
    /// What a custom patch's move has left to do once the conflicts it stopped for are resolved,
    /// in place of continuing the rebase.
    steps_left: Vec<PatchStep>,
    /// Whether every change of something was just discarded, for the refresh after to end a
    /// squash merge left with none.
    discarded_all: bool,
}

/// What a refresh leaves the session to do.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AfterRefresh {
    /// The operation whose conflicts are all resolved, to offer to continue.
    pub resolved: Option<Operation>,
    /// Whether to abort the squash merge under way, as lazygit's
    /// `AbortSquashMergeIfNoChangesAreLeft`.
    pub aborts_squash_merge: bool,
}

impl Workflow {
    /// What to run in place of `op`, if anything: continuing or skipping a rebase that a custom
    /// patch's move stopped takes the steps it has left, as lazygit's `onSuccessfulContinue`.
    pub(crate) fn resume(&mut self, op: &RebaseOp) -> Result<Option<RebaseOp>, RebaseFailure> {
        if self.steps_left.is_empty() {
            return Ok(None);
        }
        let (stage, skip) = match op {
            RebaseOp::Step(Operation::Rebase, OperationStep::Continue) => (Vec::new(), false),
            RebaseOp::StageAndContinue {
                operation: Operation::Rebase,
                stage,
            } => (stage.clone(), false),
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

    /// Takes back `steps`, which `resume` gave and weren't started.
    pub(crate) fn not_resumed(&mut self, mut steps: Vec<PatchStep>) {
        if let Some(step) = steps.first_mut()
            && *step == PatchStep::Skip
        {
            *step = PatchStep::Continue;
        }
        self.steps_left = steps;
    }

    /// Takes in what `event` says the operation under way has become.
    pub(crate) fn saw(&mut self, event: &Event) {
        match event {
            Event::Rebased {
                op,
                result: Err(RebaseFailure::Conflicts { left, .. }),
            } => {
                self.stopped_here = !matches!(op, RebaseOp::SquashMerge { commit: false, .. });
                // Others can stop for conflicts in a rebase that a patch's move has stopped.
                if !left.is_empty() {
                    self.steps_left.clone_from(left);
                }
            }
            Event::Rebased {
                result: Err(RebaseFailure::StepFailed { left, .. }),
                ..
            } => self.steps_left.clone_from(left),
            Event::Discarded {
                op: DiscardOp::Files { discards, .. },
                result: Ok(losses),
            } if losses.is_empty() => self.discarded_all = *discards == Discards::All,
            _ => {}
        }
    }

    /// Takes in a refresh finding `files` while `operation` is under way.
    pub(crate) fn refreshed(
        &mut self,
        files: &[File],
        operation: Option<Operation>,
    ) -> AfterRefresh {
        if operation.is_none() {
            self.stopped_here = false;
            self.steps_left.clear();
        }
        let conflicted = files.iter().any(File::has_merge_conflicts);
        let resolved = self.had_conflicts && !conflicted && self.stopped_here;
        self.had_conflicts = conflicted;
        // A squash merge whose changes are all discarded is kept under way by its `SQUASH_MSG`,
        // and would give the next commit its message. Untracked files don't count, as it stages
        // those it adds.
        let aborts_squash_merge = std::mem::take(&mut self.discarded_all)
            && operation == Some(Operation::SquashMerge)
            && !files
                .iter()
                .any(|file| file.is_tracked() || file.has_staged_changes());
        AfterRefresh {
            resolved: operation.filter(|_| resolved),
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
        }]
    }

    fn stopped(op: RebaseOp, operation: Operation, left: Vec<PatchStep>) -> Event {
        Event::Rebased {
            op,
            result: Err(RebaseFailure::Conflicts {
                operation: Some(operation),
                left,
            }),
        }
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
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left.clone())));
        assert_eq!(workflow.resume(&CONTINUE), Ok(None), "taken once");

        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        let stage = RebaseOp::StageAndContinue {
            operation: Operation::Rebase,
            stage: vec!["a".into()],
        };
        assert_eq!(workflow.resume(&stage), Ok(resume(&["a"], left.clone())));

        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left));
        let merge = RebaseOp::Step(Operation::Merge, OperationStep::Continue);
        assert_eq!(workflow.resume(&merge), Ok(None), "a merge has no steps");
        workflow.refreshed(&[], None);
        assert_eq!(
            workflow.resume(&CONTINUE),
            Ok(None),
            "aborting forgets them"
        );
        Ok(())
    }

    #[test]
    fn takes_back_what_wasnt_resumed() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        let Ok(Some(RebaseOp::Resume { steps, .. })) = workflow.resume(&SKIP) else {
            panic!("nothing to resume");
        };
        workflow.not_resumed(steps);
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_as_continuing_fails() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        workflow.saw(&Event::Rebased {
            op: CONTINUE,
            result: Err(RebaseFailure::StepFailed {
                error: "file: needs merge".into(),
                left: left.clone(),
            }),
        });
        workflow.refreshed(&file_a(b"UU"), Some(Operation::Rebase));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_through_another_operation() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        let merge = RebaseOp::Merge {
            branch: "feature".into(),
            variant: poorgit_git::MergeVariant::Regular,
        };
        workflow.saw(&stopped(merge, Operation::Merge, Vec::new()));
        workflow.refreshed(&[], Some(Operation::Rebase));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn skips_a_commit_a_patchs_move_stopped_at() {
        let mut workflow = Workflow::default();
        workflow.saw(&stopped(
            CONTINUE,
            Operation::Rebase,
            vec![PatchStep::Continue, PatchStep::StashPop(None)],
        ));
        assert_eq!(
            workflow.resume(&SKIP),
            Ok(resume(
                &[],
                vec![PatchStep::Skip, PatchStep::StashPop(None)]
            ))
        );

        let left = vec![PatchStep::AmendHead, PatchStep::Continue];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        assert!(
            matches!(workflow.resume(&SKIP), Err(RebaseFailure::Failed(_))),
            "the patch itself conflicts"
        );
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
        let mut workflow = Workflow::default();
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, Vec::new()));
        let rebase = Some(Operation::Rebase);
        assert_eq!(
            workflow.refreshed(&file_a(b"UU"), rebase),
            AfterRefresh::default()
        );
        assert_eq!(workflow.refreshed(&file_a(b"M "), rebase).resolved, rebase);
        assert_eq!(workflow.refreshed(&file_a(b"M "), rebase).resolved, None);
    }

    #[test]
    fn leaves_conflicts_it_didnt_stop_for_to_be_continued_by_hand() {
        let mut workflow = Workflow::default();
        let merge = Some(Operation::Merge);
        workflow.refreshed(&file_a(b"UU"), merge);
        assert_eq!(workflow.refreshed(&file_a(b"M "), merge).resolved, None);
    }

    #[test]
    fn leaves_a_squash_merge_left_uncommitted_to_the_user() {
        for (commit, offered) in [(false, None), (true, Some(Operation::SquashMerge))] {
            let mut workflow = Workflow::default();
            let squash = RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: String::new(),
                commit,
            };
            workflow.saw(&stopped(squash, Operation::SquashMerge, Vec::new()));
            workflow.refreshed(&file_a(b"UU"), Some(Operation::SquashMerge));
            let refreshed = workflow.refreshed(&file_a(b"M "), Some(Operation::SquashMerge));
            assert_eq!(refreshed.resolved, offered);
        }
    }

    #[test]
    fn ends_a_squash_merge_whose_changes_are_all_discarded() {
        let mut workflow = Workflow::default();
        let squash = Some(Operation::SquashMerge);
        workflow.saw(&Event::Discarded {
            op: DiscardOp::Files {
                discards: poorgit_git::Discards::All,
                files: file_a(b"A "),
                directories: Vec::new(),
            },
            result: Ok(Vec::new()),
        });
        assert!(
            workflow
                .refreshed(&file_a(b"??"), squash)
                .aborts_squash_merge
        );
        assert!(
            !workflow.refreshed(&[], squash).aborts_squash_merge,
            "only on the refresh after a discard"
        );
    }
}
