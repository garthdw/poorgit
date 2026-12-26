//! What merging and stacking pull requests is called and asked as, alike in every frontend.

use poorgit_hosting::pull_request::{
    AutoMerge, Checks, Merge, MergeMessage, MergeMethod, MergedBase, ReviewChange, ReviewRequest,
    Reviewable, StackLink, Verdict,
};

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

/// What a title calls pull requests: one by its number, more by how many.
fn counted(numbers: &[u64]) -> String {
    match numbers {
        [number] => format!("#{number}"),
        numbers => format!("{} pull requests", numbers.len()),
    }
}
