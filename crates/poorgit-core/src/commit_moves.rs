//! Where commits can be moved to among the others and the branches of a stack.

use poorgit_git::Commit;

/// Where commits are moved to, by the commits and branches there, whatever is loaded by then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveTo {
    /// Just below this commit.
    Below(String),
    /// Just above `commit`, and below those of the stack's branches at it that are `branches`,
    /// which then point at the last commit moved.
    Above {
        commit: String,
        branches: Vec<String>,
    },
}

/// Where moved commits go among those a frontend lists, as lazygit's `commitsDestination`: just
/// above the commit at `index`, or below the last one for `index` past it, and below the first
/// `refs_above` of the stack's branches pointing at that commit.
///
/// The stack is what `poorgit_git::update_ref_branches` gives for the commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destination {
    pub index: usize,
    pub refs_above: usize,
}

impl Destination {
    pub fn is_above(self, other: Self) -> bool {
        (self.index, self.refs_above) < (other.index, other.refs_above)
    }

    /// Whether moving the commits from `start` to `end` here leaves them, and the stack's
    /// branches around them, where they are.
    pub fn leaves_in_place(self, stack: &[Vec<String>], start: usize, end: usize) -> bool {
        if self.index == start {
            self.refs_above == refs_at(stack, start).len()
        } else if self.index == end + 1 {
            self.refs_above == 0
        } else {
            self.index > start && self.index <= end
        }
    }

    /// Just above the commit at `index`, below all its branches.
    pub fn below_refs(stack: &[Vec<String>], index: usize) -> Self {
        Self {
            index,
            refs_above: refs_at(stack, index).len(),
        }
    }

    /// One place down, or up, for the commits from `start` to `end`, as lazygit's `moveDown` and
    /// `moveUp`: at a branch of the stack they go past only that, into its end or out of it.
    /// `None` up from the top.
    pub fn next(stack: &[Vec<String>], start: usize, end: usize, down: bool) -> Option<Self> {
        let neighbour = if down { end + 1 } else { start };
        let is_at_branch = !refs_at(stack, neighbour).is_empty();
        Some(match (down, is_at_branch) {
            (true, true) => Self::below_refs(stack, neighbour),
            (true, false) => Self {
                index: neighbour + 1,
                refs_above: 0,
            },
            (false, true) => Self {
                index: neighbour,
                refs_above: 0,
            },
            (false, false) => Self::below_refs(stack, neighbour.checked_sub(1)?),
        })
    }

    /// How many rows the commits from `start` to `end` move to get here, negative if up.
    pub fn offset(self, start: usize, end: usize) -> isize {
        let signed = |index: usize| isize::try_from(index).unwrap_or(isize::MAX);
        if self.index > end {
            signed(self.index - end - 1)
        } else {
            signed(self.index) - signed(start)
        }
    }

    /// This place by the names of what is there. `None` if it isn't among `commits`.
    pub fn named(self, commits: &[Commit], stack: &[Vec<String>]) -> Option<MoveTo> {
        let hash = |index: usize| commits.get(index).map(|commit| commit.hash.clone());
        // The commit above is listed even where the one below isn't loaded yet.
        if self.refs_above == 0
            && let Some(above) = self.index.checked_sub(1)
        {
            return Some(MoveTo::Below(hash(above)?));
        }
        Some(MoveTo::Above {
            commit: hash(self.index)?,
            branches: refs_at(stack, self.index).get(..self.refs_above)?.to_vec(),
        })
    }
}

pub fn refs_at(stack: &[Vec<String>], index: usize) -> &[String] {
    stack.get(index).map_or(&[], Vec::as_slice)
}

/// lazygit's `moveCommitsToArgs`: the commit that the commits from `start` to `end` go above to be
/// above that at `index`, below its branches `branches_above`, and the branches pointing at it that
/// are to point at them instead.
pub(crate) fn move_commits_to_args(
    stack: &[Vec<String>],
    start: usize,
    end: usize,
    index: usize,
    mut branches_above: Vec<String>,
) -> (usize, Vec<String>) {
    if index == start {
        // Between the branches of the first moved commit, which point at the commit below them
        // once they are taken out.
        return (end + 1, branches_above);
    }
    if index == end + 1 {
        // Once they are taken out, the first one's branches point at the commit below too, above
        // the ones it has.
        branches_above.extend_from_slice(refs_at(stack, start));
    }
    (index, branches_above)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn works_out_a_moves_destination_among_a_stacks_branches() {
        // The commits at 2 and 3 move. The first is the head of `top`, the one below them of
        // `x1` and `x2`, and the one at 0 of `y`.
        let stack: Vec<Vec<String>> = [&["y"][..], &[], &["top"], &[], &["x1", "x2"], &[]]
            .iter()
            .map(|branches| branches.iter().map(|&branch| branch.to_owned()).collect())
            .collect();
        let args = |stack: &[Vec<String>], destination: Destination| {
            let above = refs_at(stack, destination.index)[..destination.refs_above].to_vec();
            move_commits_to_args(stack, 2, 3, destination.index, above)
        };
        let to = |index, refs_above| Destination { index, refs_above };
        for (name, destination, offset, index, branches) in [
            ("past the commit below", to(5, 0), 1, 5, &[][..]),
            (
                "below the branches of the commit below",
                to(4, 2),
                0,
                4,
                &["x1", "x2", "top"],
            ),
            (
                "between the branches of the commit below",
                to(4, 1),
                0,
                4,
                &["x1", "top"],
            ),
            ("to the bottom", to(6, 0), 2, 6, &[]),
            (
                "above the branches of the first moved commit",
                to(2, 0),
                0,
                4,
                &[],
            ),
            (
                "below the branches of the commit above",
                to(1, 0),
                -1,
                1,
                &[],
            ),
            (
                "to the top, below the branches there",
                to(0, 1),
                -2,
                0,
                &["y"],
            ),
        ] {
            assert_eq!(destination.offset(2, 3), offset, "{name}");
            assert_eq!(
                args(&stack, destination),
                (index, branches.iter().map(|&b| b.to_owned()).collect()),
                "{name}"
            );
        }
        assert_eq!(args(&[], to(5, 0)), (5, Vec::new()));
    }

    #[test]
    fn goes_past_a_branch_before_its_commit() {
        let stack = [
            vec![],
            vec!["top".to_owned()],
            vec!["low".to_owned()],
            vec![],
        ];
        let to = |index, refs_above| Some(Destination { index, refs_above });
        assert_eq!(Destination::next(&stack, 1, 1, true), to(2, 1), "into low");
        assert_eq!(
            Destination::next(&stack, 1, 1, false),
            to(1, 0),
            "out of top"
        );
        assert_eq!(Destination::next(&stack, 2, 3, true), to(5, 0));
        assert_eq!(Destination::next(&stack, 0, 0, false), None);
        assert_eq!(Destination::next(&[], 1, 1, true), to(3, 0));
        assert_eq!(Destination::next(&[], 1, 1, false), to(0, 0));
    }
}
