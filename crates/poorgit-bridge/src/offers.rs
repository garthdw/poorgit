//! Changes to a pull request to offer the user, such as stacking it with others, worded for them.

use poorgit_core::merging;
use poorgit_hosting::pull_request::{ReviewChange, Reviewable, StackLink, StackMember};

/// A change to a pull request that the user can have made with `BridgeCommand::MakeChange`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What to call it next to others.
    pub label: String,
    /// What to ask before making it.
    pub question: Question,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    /// What it does, and to which pull requests, on several lines.
    pub detail: String,
    /// What the button that makes it says, in lower case.
    pub verb: String,
}

/// What was offered for a pull request, each beside how it is worded.
pub(crate) struct Offered {
    pub pull_request: Reviewable,
    pub changes: Vec<ReviewChange>,
}

/// How to offer to stack pull requests as `link` says.
pub(crate) fn stacking(link: StackLink) -> (Offer, ReviewChange) {
    let title = merging::stacking_title(&link);
    let first = link.on.as_ref().map_or(0, |top| top.position) + 1;
    let detail = format!(
        "{}\n\n{}",
        numbered(first, &link.pull_requests),
        merging::STACKING_PROMPT
    );
    let change = ReviewChange::LinkStack(link);
    let offer = Offer {
        label: title.clone(),
        question: Question {
            title,
            detail,
            verb: merging::verb(&change).to_owned(),
        },
    };
    (offer, change)
}

/// A line for each pull request, by its number and title, counting from `first`. The last is the
/// one that it was asked for.
fn numbered(first: usize, pull_requests: &[StackMember]) -> String {
    let lines = (first..).zip(pull_requests);
    let lines: Vec<_> = lines
        .map(|(place, it)| format!("{place}. #{} {}", it.number, it.title))
        .collect();
    format!("{}  ← selected", lines.join("\n"))
}
