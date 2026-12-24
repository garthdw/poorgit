//! What every frontend says alike: what would be lost for good, and what is under way. Titles,
//! buttons and prompts that name keys are each frontend's own.

use poorgit_git::{DiscardLoss, Operation};

/// What `operation` is doing, such as `Rebasing`.
pub fn operation_status(operation: Operation) -> &'static str {
    match operation {
        Operation::Rebase => "Rebasing",
        Operation::Merge | Operation::SquashMerge => "Merging",
        Operation::CherryPick => "Cherry-picking",
        Operation::Revert => "Reverting",
        Operation::ApplyPatches => "Applying patches",
    }
}

/// `operation` as in "Abort the rebase".
pub fn operation_name(operation: Operation) -> &'static str {
    match operation {
        Operation::Rebase => "the rebase",
        Operation::Merge | Operation::SquashMerge => "the merge",
        Operation::CherryPick => "the cherry-pick",
        Operation::Revert => "the revert",
        Operation::ApplyPatches => "applying patches",
    }
}

/// What would be lost, each on a line of its own, for the user to accept.
pub fn list_losses(losses: &[DiscardLoss]) -> String {
    let lines: Vec<String> = losses
        .iter()
        .map(|loss| format!("- {}", lost(loss)))
        .collect();
    first_of(&lines, "\n")
}

fn lost(loss: &DiscardLoss) -> String {
    let files = |what: &str, paths: &[String]| format!("{what}: {}", first_of(paths, ", "));
    match loss {
        DiscardLoss::History(path) => format!("'{path}': the repository with all of its history"),
        DiscardLoss::Submodules(path) => format!("'{path}': the history of its submodules"),
        DiscardLoss::Changes(path) => format!("'{path}': uncommitted changes"),
        DiscardLoss::Commits(path) => format!("'{path}': commits that are on no branch"),
        DiscardLoss::Ignored(paths) => files("ignored", paths),
        DiscardLoss::Overwritten(paths) => files("overwritten, with no copy in git", paths),
        DiscardLoss::Uncommitted(paths) => files("uncommitted changes", paths),
        DiscardLoss::Staged(paths) => files("what is staged of files changed since", paths),
        DiscardLoss::Untracked(paths) => files("untracked", paths),
        DiscardLoss::Operation(operation) => {
            format!("{}, which ends", operation_name(*operation))
        }
        DiscardLoss::Lines { paths, .. } => files("the selected lines of", paths),
    }
}

/// As many of `items` as a question has room for, and how many more there are.
pub fn first_of(items: &[String], separator: &str) -> String {
    const MOST: usize = 10;
    let mut shown = items[..items.len().min(MOST)].join(separator);
    if items.len() > MOST {
        shown.push_str(&format!("{separator}and {} more", items.len() - MOST));
    }
    shown
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn says_what_kind_of_thing_each_loss_is() {
        let paths = |count: usize| (1..=count).map(|n| n.to_string()).collect::<Vec<_>>();
        let losses = [
            DiscardLoss::History("vendor/lib".into()),
            DiscardLoss::Ignored(paths(12)),
            DiscardLoss::Operation(Operation::SquashMerge),
            DiscardLoss::Lines {
                paths: paths(2),
                patch: String::new(),
            },
        ];
        assert_eq!(
            list_losses(&losses),
            "- 'vendor/lib': the repository with all of its history\n\
             - ignored: 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, and 2 more\n\
             - the merge, which ends\n\
             - the selected lines of: 1, 2"
        );
    }
}
