//! Changes to a pull request to offer the user, such as stacking it with others, worded for them.

use poorgit_core::merging;
use poorgit_hosting::pull_request::{
    AutoMerge, Merge, MergedBase, ReviewChange, Reviewable, StackLink, StackMember,
};

/// A change to a pull request that the user can have made with `BridgeCommand::MakeChange`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What to call it next to others.
    pub label: String,
    /// What to ask before making it, or `None` where having chosen it says enough.
    pub question: Option<Question>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    /// What it does, and to which pull requests, on several lines.
    pub detail: String,
    /// What the button that makes it says, in lower case.
    pub verb: String,
    /// The message to start from of the commit that it makes, which the user edits first. The first
    /// line is the summary.
    pub message: Option<String>,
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
        question: Some(Question {
            title,
            detail,
            verb: merging::verb(&change).to_owned(),
            message: None,
        }),
    };
    (offer, change)
}

/// How to offer to merge `pull_request` in each of the ways `merges`, where `listed` are the open
/// ones, or to have it go into another branch first, if it goes into that of a merged one.
pub(crate) fn merges(
    listed: &[Reviewable],
    pull_request: &Reviewable,
    merges: Vec<Merge>,
) -> Vec<(Offer, ReviewChange)> {
    let base_merged = merges.first().and_then(|merge| merge.base_merged.clone());
    let change_base = base_merged.map(|MergedBase { into, .. }| {
        let offer = Offer {
            label: format!("Change its base to {into}"),
            question: None,
        };
        (offer, ReviewChange::ChangeBase(into))
    });
    let ways = merges.into_iter().map(|merge| {
        let label = merging::method_label(merge.method).to_owned();
        let title = merging::merge_title(listed, pull_request, &merge);
        let detail = merge_detail(pull_request, &merge);
        let message = merge.message.as_ref().map(merging::message_text);
        let change = ReviewChange::Merge(merge);
        let question = Some(Question {
            title,
            detail,
            verb: merging::verb(&change).to_owned(),
            message,
        });
        (Offer { label, question }, change)
    });
    change_base.into_iter().chain(ways).collect()
}

/// How to offer to turn `auto_merge` off.
pub(crate) fn turning_off(auto_merge: AutoMerge) -> (Offer, ReviewChange) {
    let (title, detail) = merging::turning_off(&auto_merge);
    let change = ReviewChange::TurnOffAutoMerge(auto_merge);
    let offer = Offer {
        label: title.clone(),
        question: Some(Question {
            title,
            detail,
            verb: merging::verb(&change).to_owned(),
            message: None,
        }),
    };
    (offer, change)
}

/// The pull requests that `merge` merges with `pull_request`, in the order they do, those of its
/// stack that stay open, and what it does unless there is a message to write.
fn merge_detail(pull_request: &Reviewable, merge: &Merge) -> String {
    let stack = merge.stack.as_ref();
    let merging = stack.filter(|stack| !stack.below.is_empty()).map(|stack| {
        let own = &pull_request.summary;
        let mut members = stack.below.clone();
        members.push(StackMember {
            number: own.number,
            title: own.title.clone(),
        });
        numbered(1, &members)
    });
    let staying = stack.filter(|stack| !stack.above.is_empty()).map(|stack| {
        let above: Vec<_> = (stack.above.iter())
            .map(|it| format!("#{} {}", it.number, it.title))
            .collect();
        let stay = if above.len() == 1 { "Stays" } else { "Stay" };
        format!("{stay} open: {}", above.join(", "))
    });
    let prompt = (merge.message.is_none()).then(|| merging::merge_prompt(pull_request, merge));
    let parts: Vec<_> = [merging, staying, prompt].into_iter().flatten().collect();
    parts.join("\n\n")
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
