//! What merging and stacking pull requests is called and asked as, alike in every frontend.

use poorgit_hosting::pull_request::{
    AutoMerge, Checks, Merge, MergeMessage, MergeMethod, MergedBase, ReviewChange, ReviewRequest,
    Reviewable, StackLink, StackMember, Verdict,
};

/// A change to a pull request that the user can choose to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What to call it next to others.
    pub label: String,
    /// What to ask before making it, or `None` where having chosen it says enough.
    pub question: Option<Question>,
}

/// What to ask the user before making a change to a pull request.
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

/// How to offer to stack pull requests as `link` says.
pub fn stacking_offer(link: StackLink) -> (Offer, ReviewChange) {
    let title = stacking_title(&link);
    let first = link.on.as_ref().map_or(0, |top| top.position) + 1;
    let detail = format!(
        "{}\n\n{}",
        numbered(first, &link.pull_requests),
        STACKING_PROMPT
    );
    let change = ReviewChange::LinkStack(link);
    let offer = Offer {
        label: title.clone(),
        question: Some(Question {
            title,
            detail,
            verb: verb(&change).to_owned(),
            message: None,
        }),
    };
    (offer, change)
}

/// How to offer to merge `pull_request` in each of the ways `merges`, where `listed` are the open
/// ones, or to have it go into another branch first, if it goes into that of a merged one.
pub fn merge_offers(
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
    let ways = merges
        .into_iter()
        .map(|merge| merge_offer(listed, pull_request, merge));
    change_base.into_iter().chain(ways).collect()
}

/// How to offer a single `merge` of `pull_request`, where `listed` are the open pull requests.
pub fn merge_offer(
    listed: &[Reviewable],
    pull_request: &Reviewable,
    merge: Merge,
) -> (Offer, ReviewChange) {
    let label = method_label(merge.method).to_owned();
    let title = merge_title(listed, pull_request, &merge);
    let detail = merge_detail(pull_request, &merge);
    let message = merge.message.as_ref().map(message_text);
    let change = ReviewChange::Merge(merge);
    let question = Some(Question {
        title,
        detail,
        verb: verb(&change).to_owned(),
        message,
    });
    (Offer { label, question }, change)
}

/// How to offer to turn `auto_merge` off.
pub fn turning_off_offer(auto_merge: AutoMerge) -> (Offer, ReviewChange) {
    let (title, detail) = turning_off(&auto_merge);
    let change = ReviewChange::TurnOffAutoMerge(auto_merge);
    let offer = Offer {
        label: title.clone(),
        question: Some(Question {
            title,
            detail,
            verb: verb(&change).to_owned(),
            message: None,
        }),
    };
    (offer, change)
}

/// The icon and words of the state of a pull request's checks, as lazygit's
/// `checksStatePresentation` has them.
pub fn checks_state(checks: Checks) -> (&'static str, &'static str) {
    match checks {
        Checks::Success => ("✓", "Passing"),
        Checks::Pending => ("●", "Pending"),
        Checks::Failure => ("✗", "Failing"),
        Checks::Error => ("!", "Error"),
        Checks::Expected => ("○", "Expected"),
    }
}

/// What a menu of ways to merge calls `method`.
pub fn method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Queue => "Add to the merge queue",
        MergeMethod::Merge => "Create a merge commit",
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
    }
}

/// The title of a menu of ways to merge `pull_request`, of which `merge` is one, where `listed` are
/// the open pull requests.
pub fn merges_title(listed: &[Reviewable], pull_request: &Reviewable, merge: &Merge) -> String {
    format!(
        "Merge {} into {}{}",
        merged(pull_request, merge),
        merged_into(listed, pull_request, merge),
        when_ready(merge)
    )
}

/// The title to ask whether to do `merge` under, or for its message, with the state of the checks
/// unless they have passed.
pub fn merge_title(listed: &[Reviewable], pull_request: &Reviewable, merge: &Merge) -> String {
    let merged = merged(pull_request, merge);
    let base = merged_into(listed, pull_request, merge);
    let what = match merge.method {
        MergeMethod::Merge => format!("Merge {merged} into {base}"),
        MergeMethod::Squash => format!("Squash {merged} into {base}"),
        MergeMethod::Rebase => format!("Rebase {merged} onto {base}"),
        MergeMethod::Queue => format!("Add {merged} to the merge queue of {base}"),
    };
    // Those that `base` requires have passed, unless it merges only once they have.
    let checks = (pull_request.summary.checks)
        .filter(|checks| *checks != Checks::Success)
        .map(checks_state)
        .map(|(icon, words)| format!(" · {icon} {words}"))
        .unwrap_or_default();
    format!("{what}{}{checks}", when_ready(merge))
}

/// What `merge` does to `pull_request` where there is no message to write.
pub fn merge_prompt(pull_request: &Reviewable, merge: &Merge) -> String {
    let base = &merge.base;
    let is_alone = merge.numbers(pull_request).len() == 1;
    let its = if is_alone { "Its" } else { "Their" };
    let mut prompt = match merge.method {
        MergeMethod::Queue => {
            format!("{its} way of merging and commit messages are up to the queue.")
        }
        MergeMethod::Merge | MergeMethod::Squash if !is_alone => {
            "Each merges by a commit of its own.".to_owned()
        }
        MergeMethod::Merge | MergeMethod::Squash | MergeMethod::Rebase => {
            format!("{its} commits will be added to {base} as they are, without a merge commit.")
        }
    };
    if merge.when_ready {
        let it_has = if is_alone { "it has" } else { "they all have" };
        prompt.push_str(&format!(
            " This waits until {it_has} the checks and reviews that {base} requires."
        ));
    }
    prompt
}

/// The text to start writing the message of a merge from.
pub fn message_text(message: &MergeMessage) -> String {
    let text = format!("{}\n\n{}", message.headline, message.body);
    text.trim_end().to_owned()
}

/// The message that the user wrote as `text`: its first line is the summary.
pub fn written_message(text: &str) -> MergeMessage {
    let (headline, body) = text.split_once('\n').unwrap_or((text, ""));
    MergeMessage {
        headline: headline.trim_end().to_owned(),
        body: body.trim_start_matches('\n').to_owned(),
    }
}

/// The title and the prompt to ask whether to turn `auto_merge` off with.
pub fn turning_off(auto_merge: &AutoMerge) -> (String, String) {
    let numbers = listed(&auto_merge.covers);
    let once = match &auto_merge.covers[..] {
        [_] => "it is",
        _ => "they are all",
    };
    (
        format!("Turn off auto-merge of {numbers}"),
        format!("GitHub will no longer merge {numbers} once {once} ready."),
    )
}

pub const STACKING_PROMPT: &str = "Merging one will also merge those that it builds on.";

/// The title to ask whether to stack pull requests as `link` says under.
pub fn stacking_title(link: &StackLink) -> String {
    let what = counted(&link.numbers());
    let base = &link.base;
    match &link.on {
        Some(top) => format!(
            "Add {what} to the stack of #{} into {base}",
            top.pull_request
        ),
        None => format!("Stack {what} into {base}"),
    }
}

/// What the button that does `change` says.
pub fn verb(change: &ReviewChange) -> &'static str {
    match change {
        ReviewChange::Merge(merge) if merge.method == MergeMethod::Queue => "add to queue",
        ReviewChange::Merge(merge) if merge.when_ready => "merge when ready",
        ReviewChange::Merge(_) => "merge",
        ReviewChange::TurnOffAutoMerge(_) => "turn off",
        ReviewChange::LinkStack(_) => "stack",
        ReviewChange::Comment { .. }
        | ReviewChange::Reply { .. }
        | ReviewChange::Submit { .. }
        | ReviewChange::ChangeBase(_) => "send",
    }
}

/// Says that `request` was done.
pub fn done(request: &ReviewRequest) -> String {
    let number = request.pull_request.summary.number;
    match &request.change {
        ReviewChange::Comment { .. } | ReviewChange::Reply { .. } => {
            format!("Added to your pending review of #{number}")
        }
        ReviewChange::Submit { verdict, .. } => match verdict {
            Verdict::Comment => format!("Reviewed #{number}"),
            Verdict::Approve => format!("Approved #{number}"),
            Verdict::RequestChanges => format!("Requested changes to #{number}"),
        },
        ReviewChange::Merge(merge) => {
            let numbers = listed(&merge.numbers(&request.pull_request));
            let base = &merge.base;
            match (merge.method, merge.when_ready) {
                (MergeMethod::Queue, true) => {
                    format!("{numbers} will join the merge queue of {base} when ready")
                }
                (MergeMethod::Queue, false) => {
                    format!("Added {numbers} to the merge queue of {base}")
                }
                (_, true) => format!("{numbers} will merge into {base} when ready"),
                (_, false) => format!("Merged {numbers} into {base}"),
            }
        }
        ReviewChange::TurnOffAutoMerge(auto_merge) => {
            format!("Turned off auto-merge of {}", listed(&auto_merge.covers))
        }
        ReviewChange::ChangeBase(base) => format!("#{number} goes into {base} now"),
        ReviewChange::LinkStack(link) => {
            let numbers = listed(&link.numbers());
            match &link.on {
                Some(top) => format!("Added {numbers} to the stack of #{}", top.pull_request),
                None => format!("Stacked {numbers}"),
            }
        }
    }
}

/// Whether what `merge` merges goes into another branch than when the pull requests were `listed`.
pub fn has_moved(listed: &[Reviewable], pull_request: &Reviewable, merge: &Merge) -> bool {
    lowest_merged(listed, pull_request, merge)
        .is_some_and(|lowest| lowest.base_ref_name != merge.base)
}

/// The branch that `merge` brings `pull_request` into, and whose it is if it is that of another
/// one, open or merged.
fn merged_into(listed: &[Reviewable], pull_request: &Reviewable, merge: &Merge) -> String {
    let base = &merge.base;
    if let Some(MergedBase { number, .. }) = &merge.base_merged {
        return format!("{base} (the branch of #{number}, already merged)");
    }
    let based_on = lowest_merged(listed, pull_request, merge)
        .filter(|lowest| lowest.base_ref_name == *base)
        .and_then(|lowest| lowest.based_on);
    match based_on {
        Some(number) => format!("{base} (the branch of #{number})"),
        None => base.clone(),
    }
}

/// The first that `merge` merges with `pull_request`, as it was `listed`, if it is there.
fn lowest_merged<'a>(
    listed: &'a [Reviewable],
    pull_request: &'a Reviewable,
    merge: &Merge,
) -> Option<&'a Reviewable> {
    let lowest = merge.numbers(pull_request).first().copied();
    std::iter::once(pull_request)
        .chain(listed)
        .find(|it| Some(it.summary.number) == lowest)
}

/// Pull requests by their numbers, such as `#1, #2 and #3`.
fn listed(numbers: &[u64]) -> String {
    let numbers: Vec<_> = numbers.iter().map(|number| format!("#{number}")).collect();
    match &numbers[..] {
        [others @ .., last] if !others.is_empty() => format!("{} and {last}", others.join(", ")),
        _ => numbers.concat(),
    }
}

/// What to add to a title for a `merge` that waits.
fn when_ready(merge: &Merge) -> &'static str {
    if merge.when_ready { " when ready" } else { "" }
}

/// What a title calls the pull requests that `merge` merges.
fn merged(pull_request: &Reviewable, merge: &Merge) -> String {
    counted(&merge.numbers(pull_request))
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
    let prompt = (merge.message.is_none()).then(|| merge_prompt(pull_request, merge));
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

/// What a title calls pull requests: one by its number, more by how many.
fn counted(numbers: &[u64]) -> String {
    match numbers {
        [number] => format!("#{number}"),
        numbers => format!("{} pull requests", numbers.len()),
    }
}
