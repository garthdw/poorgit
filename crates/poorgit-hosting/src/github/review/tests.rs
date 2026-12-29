use std::path::Path;

use pretty_assertions::assert_eq;

use super::*;
use crate::Provider;
use crate::github::fake_gh;
use crate::pull_request::{Checks, PullRequest, StackTop, State, ThreadState};

#[test]
fn lists_the_open_pull_requests() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = fake_gh(
        dir.path(),
        r#"cat <<'JSON'
{"data": {"repository": {"pullRequests": {"nodes": [
  {"id": "PR_2", "number": 2, "title": "Add feature", "headRefName": "feature",
   "state": "OPEN", "isDraft": false, "url": "https://github.com/me/repo/pull/2",
   "headRef": {"target": {"statusCheckRollup": {"state": "SUCCESS"}}},
   "headRepositoryOwner": {"login": "contributor"},
   "body": "Adds it.", "baseRefName": "main", "baseRefOid": "base", "headRefOid": "head",
   "baseRef": {"target": {"oid": "tip"}},
   "author": {"login": "contributor"}, "mergeable": "CONFLICTING",
   "autoMergeRequest": null, "stackAutoMergeRequest": {"pullRequest": {"number": 3}},
   "reviews": {"nodes": [{"comments": {"totalCount": 3}}]},
   "viewerLatestReview": {"state": "COMMENTED", "commit": {"oid": "older"}}},
  {"id": "PR_1", "number": 1, "title": "Draft", "headRefName": "draft",
   "state": "OPEN", "isDraft": true, "url": "https://github.com/me/repo/pull/1",
   "headRef": null, "headRepositoryOwner": null,
   "body": "", "baseRefName": "feature", "baseRefOid": "base", "headRefOid": "other", "author": null,
   "baseRef": null,
   "mergeable": "UNKNOWN", "autoMergeRequest": null, "reviews": {"nodes": []},
   "viewerLatestReview": {"state": "PENDING", "commit": {"oid": "other"}}}
]}}}}
JSON"#,
    )?;
    let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
    let add_feature = Reviewable {
        repo: repo.clone(),
        id: "PR_2".into(),
        summary: PullRequest {
            head_ref_name: "feature".into(),
            head_owner: "contributor".into(),
            number: 2,
            title: "Add feature".into(),
            state: State::Open,
            checks: Some(Checks::Success),
            url: "https://github.com/me/repo/pull/2".into(),
            provider: Provider::GitHub,
        },
        author: "contributor".into(),
        body: "Adds it.".into(),
        base_ref_name: "main".into(),
        based_on: None,
        stack: None,
        base: "base".into(),
        base_tip: "tip".into(),
        head: "head".into(),
        conflicts: Some(true),
        auto_merge: true,
        pending: 3,
        reviewed: Some("older".into()),
    };
    let draft = Reviewable {
        id: "PR_1".into(),
        summary: PullRequest {
            head_ref_name: "draft".into(),
            head_owner: String::new(),
            number: 1,
            title: "Draft".into(),
            state: State::Draft,
            checks: None,
            url: "https://github.com/me/repo/pull/1".into(),
            provider: Provider::GitHub,
        },
        author: String::new(),
        body: String::new(),
        base_ref_name: "feature".into(),
        based_on: None,
        stack: None,
        base_tip: "base".into(),
        head: "other".into(),
        conflicts: None,
        auto_merge: false,
        pending: 0,
        reviewed: None,
        ..add_feature.clone()
    };
    assert_eq!(gh.reviewable(&repo)?, [add_feature, draft]);
    Ok(())
}

#[test]
fn finds_which_pull_request_each_is_based_on() -> Result<()> {
    let node = |number: u64, owner: &str, head: &str, base: &str, stack: &str| {
        format!(
            r#"{{"id": "PR", "number": {number}, "title": "", "headRefName": "{head}",
                    "state": "OPEN", "isDraft": false, "url": "", "headRef": null,
                    "headRepositoryOwner": {{"login": "{owner}"}}, "body": "",
                    "baseRefName": "{base}", "baseRefOid": "", "headRefOid": "", "author": null,
                    "mergeable": "MERGEABLE", "autoMergeRequest": null, {stack}
                    "reviews": {{"nodes": []}}}}"#
        )
    };
    let stacked = |position: usize| {
        format!(
            r#""stack": {{"number": 9, "baseRefName": "top", "size": 2}},
                    "stackEntry": {{"position": {position}}},"#
        )
    };
    let nodes = [
        node(7, "me", "second", "first", &stacked(2)),
        node(6, "me", "first", "top", &stacked(1)),
        node(5, "me", "main", "release", ""),
        node(4, "me", "top", "bottom", ""),
        node(3, "fork", "bottom", "main", ""),
        node(2, "me", "bottom", "main", ""),
        node(1, "me", "other", "merged", ""),
    ];
    let dir = tempfile::tempdir()?;
    let gh = fake_gh(
        dir.path(),
        &format!(
            r#"cat <<'JSON'
{{"data": {{"repository": {{
  "defaultBranchRef": {{"name": "main"}}, "pullRequests": {{"nodes": [{}]}}
}}}}}}
JSON"#,
            nodes.join(",")
        ),
    )?;
    let repo = HostedRepo::of_remote("git@github.com:Me/repo.git", &BTreeMap::new())?;
    let found = gh.reviewable(&repo)?;
    let based: Vec<_> = found
        .iter()
        .filter_map(|it| Some((it.summary.number, it.based_on?)))
        .collect();
    assert_eq!(based, [(6, 4), (4, 2)], "but not #7, in a stack with #6");
    let entry = |position| StackEntry {
        number: 9,
        base: "top".into(),
        position,
        size: 2,
    };
    let stacks: Vec<_> = found.into_iter().filter_map(|it| it.stack).collect();
    assert_eq!(stacks, [entry(2), entry(1)]);
    Ok(())
}

#[test]
fn finds_what_pull_requests_build_on_now() -> Result<()> {
    let node = |number: u64, state: &str, owner: &str, base: &str| {
        serde_json::json!({
            "id": "PR", "number": number, "title": "", "headRefName": "head", "state": state,
            "isDraft": false, "url": "", "headRef": null,
            "headRepositoryOwner": {"login": owner}, "body": "", "baseRefName": base,
            "baseRefOid": "", "baseRef": null, "headRefOid": "", "author": null,
            "mergeable": "UNKNOWN", "autoMergeRequest": null, "reviews": {"nodes": []},
        })
    };
    let asked = |number: u64, base: &str, merged_head: &str| {
        let mut asked = node(number, "OPEN", "me", base);
        asked["repository"] = serde_json::json!({"defaultBranchRef": {"name": "main"}});
        asked["base"] = serde_json::json!({
            "target": {"oid": "tip"},
            "associatedPullRequests": {"nodes": [
                {"number": 7, "baseRefName": "main", "headRefOid": merged_head}
            ]},
            "open": {"nodes": [node(1, "OPEN", "me", "main"), node(3, "OPEN", "fork", "main")]},
        });
        asked
    };
    let answer = serde_json::json!({"data": {"nodes": [
        asked(4, "topic", "tip"), asked(5, "topic", "older"), asked(6, "main", "tip"),
    ]}});
    let dir = tempfile::tempdir()?;
    let asked = dir.path().join("asked");
    let script = format!(
        "echo \"$*\" >> '{}'\ncat <<'JSON'\n{answer}\nJSON",
        asked.display()
    );
    let ids = ["PR_4", "PR_5", "PR_6"].map(String::from);
    let found = fake_gh(dir.path(), &script)?.builds_on(&reviewed()?.repo, &ids)?;
    let found: Vec<_> = (found.iter())
        .map(|it| {
            let open: Vec<_> = it.open.iter().map(|it| it.summary.number).collect();
            let merged = it.merged.as_ref().map(|it| it.number);
            (it.pull_request.summary.number, open, merged)
        })
        .collect();
    assert_eq!(
        found,
        [
            // Not on #3, which is from a fork.
            (4, vec![1], Some(7)),
            // The branch of #7 went on after it was merged.
            (5, vec![1], None),
            (6, vec![], None),
        ]
    );
    let asked = std::fs::read_to_string(asked)?;
    assert_eq!(asked.matches("api graphql").count(), 1);
    assert!(asked.contains("-f ids[]=PR_4 -f ids[]=PR_5 -f ids[]=PR_6"));
    Ok(())
}

fn reviewed() -> Result<Reviewable> {
    Ok(Reviewable {
        repo: HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?,
        id: "PR_2".into(),
        summary: PullRequest {
            head_ref_name: "feature".into(),
            head_owner: "contributor".into(),
            number: 2,
            title: "Add feature".into(),
            state: State::Open,
            checks: None,
            url: "https://github.com/me/repo/pull/2".into(),
            provider: Provider::GitHub,
        },
        author: "contributor".into(),
        body: String::new(),
        base_ref_name: "main".into(),
        based_on: None,
        stack: None,
        base: "base".into(),
        base_tip: "tip".into(),
        head: "head".into(),
        conflicts: Some(false),
        auto_merge: false,
        pending: 0,
        reviewed: None,
    })
}

/// A `gh` that logs its requests, for a pull request at commit `head` with `reviews` pending.
/// It answers a comment with `thread`, after which a review has `comments` of them.
fn reviewing_gh(
    dir: &Path,
    head: &str,
    reviews: &str,
    thread: &str,
    comments: usize,
) -> Result<Gh> {
    let script = r#"echo "$*" | tr '\n' ' ' | tr -s ' ' >> 'LOG'
echo >> 'LOG'
case "$*" in
  *addPullRequestReviewThread*) echo '{"data": {"addPullRequestReviewThread": {"thread": THREAD}}}' ;;
  *addPullRequestReview*) echo '{"data": {"addPullRequestReview": {"pullRequestReview": {"id": "new"}}}}' ;;
  *'on PullRequestReview '*)
    echo '{"data": {"node": {"state": "PENDING", "body": "", "comments": {"totalCount": COMMENTS}}}}' ;;
  *'on PullRequest '*)
    echo '{"data": {"node": {"headRefOid": "HEAD", "reviews": {"nodes": [REVIEWS]}}}}' ;;
  *) echo '{"data": {}}' ;;
esac"#;
    let script = script
        .replace("LOG", &dir.join("log").display().to_string())
        .replace("THREAD", thread)
        .replace("COMMENTS", &comments.to_string())
        .replace("HEAD", head)
        .replace("REVIEWS", reviews);
    fake_gh(dir, &script)
}

/// What `reviewing_gh` was asked to change, each by its input and variables.
fn changes(dir: &Path) -> Result<Vec<String>> {
    let log = std::fs::read_to_string(dir.join("log"))?;
    Ok(log
        .lines()
        .filter_map(|request| {
            let (_, change) = request.split_once("mutation(")?;
            let (_, change) = change.split_once(") { ")?;
            let (change, variables) = change.split_once("})")?;
            let variables = variables.split_once(" -f ")?.1.trim();
            Some(format!("{change}}}) {variables}"))
        })
        .collect())
}

const PENDING: &str = r#"{"id": "pending"}"#;
const THREAD: &str = r#"{"id": "thread"}"#;

fn place(lines: Option<(DiffLine, DiffLine)>) -> Place {
    Place {
        path: "a.rs".into(),
        lines,
    }
}

#[test]
fn comments_in_the_pending_review() -> Result<()> {
    use DiffLine::{New, Old};
    for (lines, at) in [
        (None, "subjectType: FILE"),
        (Some((New(9), New(9))), "line: 9, side: RIGHT"),
        (
            Some((Old(8), New(9))),
            "line: 9, side: RIGHT, startLine: 8, startSide: LEFT",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
        gh.comment(&reviewed()?, &place(lines), "Why?")?;
        assert_eq!(
            changes(dir.path())?,
            [format!(
                "addPullRequestReviewThread(input: {{ pullRequestReviewId: $review, path: \
                 $path, body: $body, {at} }}) review=pending -f path=a.rs -f body=Why?"
            )]
        );
    }
    Ok(())
}

#[test]
fn starts_a_review_to_comment_in_and_deletes_it_if_the_comment_is_refused() -> Result<()> {
    let start = "addPullRequestReview(input: {pullRequestId: $id, commitOID: $head}) id=PR_2 \
                 -f head=head";
    let comment = "addPullRequestReviewThread(input: { pullRequestReviewId: $review, path: \
                   $path, body: $body, subjectType: FILE }) review=new -f path=a.rs -f \
                   body=Why?";
    let delete = "deletePullRequestReview(input: {pullRequestReviewId: $id}) id=new";
    for (thread, comments, expected) in [
        (THREAD, 1, &[start, comment][..]),
        ("null", 0, &[start, comment, delete]),
        ("null", 1, &[start, comment]),
    ] {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", "", thread, comments)?;
        let result = gh.comment(&reviewed()?, &place(None), "Why?");
        assert_eq!(
            result.map_err(|error| error.to_string()).err().as_deref(),
            (thread == "null").then_some(
                "GitHub only takes comments on changed lines and the 3 lines around them"
            )
        );
        assert_eq!(changes(dir.path())?, expected, "{thread} {comments}");
    }
    Ok(())
}

/// What `merges` answers for pull request 2 with `fields`, where they differ from those of one
/// that can be merged now.
fn merges(fields: &[(&str, serde_json::Value)]) -> Result<MergeOffer, String> {
    let mut node = mergeable();
    for (field, value) in fields {
        node[field] = value.clone();
    }
    merges_of(&node)
}

/// What `merges` answers for pull request 2, of which GitHub says `node` when asked once.
fn merges_of(node: &serde_json::Value) -> Result<MergeOffer, String> {
    let answer = serde_json::json!({"data": {"node": node}});
    let offer = || {
        let dir = tempfile::tempdir()?;
        let asked = dir.path().join("asked");
        let script = format!(
            "echo asked >> '{}'\ncat <<'JSON'\n{answer}\nJSON",
            asked.display()
        );
        let offer = fake_gh(dir.path(), &script)?.merges(&reviewed()?);
        assert_eq!(std::fs::read_to_string(asked)?, "asked\n");
        offer
    };
    offer().map_err(|error| error.to_string())
}

fn mergeable() -> serde_json::Value {
    serde_json::json!({
        "state": "OPEN", "isDraft": false, "baseRefName": "main", "headRefOid": "head",
        "mergeStateStatus": "CLEAN",
        "isMergeQueueEnabled": false, "isInMergeQueue": false,
        "autoMergeRequest": null, "stackAutoMergeRequest": null,
        "viewerCanEnableAutoMerge": true, "viewerCanEnableStackAutoMerge": false,
        "viewerCanDisableAutoMerge": true, "viewerCanDisableStackAutoMerge": false,
        "mergeHeadline": "Merge pull request #2 from contributor/feature",
        "mergeBody": "Add feature",
        "squashHeadline": "Add feature (#2)", "squashBody": "",
        "repository": {"mergeCommitAllowed": true, "squashMergeAllowed": false,
            "rebaseMergeAllowed": true, "viewerDefaultMergeMethod": "REBASE",
            "autoMergeAllowed": true}
    })
}

fn ways(when_ready: bool) -> MergeOffer {
    MergeOffer::Ways(vec![
        Merge {
            method: MergeMethod::Rebase,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: None,
            when_ready,
        },
        Merge {
            method: MergeMethod::Merge,
            base: "main".into(),
            base_merged: None,
            message: Some(MergeMessage {
                headline: "Merge pull request #2 from contributor/feature".into(),
                body: "Add feature".into(),
            }),
            stack: None,
            when_ready,
        },
    ])
}

#[test]
fn offers_the_ways_to_merge_that_the_repository_allows() {
    assert_eq!(
        merges(&[("mergeStateStatus", "UNSTABLE".into())]),
        Ok(ways(false))
    );
    for (field, value, refused) in [
        ("state", "MERGED", "#2 is already merged"),
        (
            "headRefOid",
            "newer",
            "#2 has new commits. Refresh to see them",
        ),
        ("mergeStateStatus", "DIRTY", "#2 has conflicts with main"),
        (
            "mergeStateStatus",
            "BEHIND",
            "#2 has to be brought up to date with main first",
        ),
    ] {
        assert_eq!(merges(&[(field, value.into())]), Err(refused.into()));
    }
}

#[test]
fn merges_into_the_branch_that_a_pull_request_goes_into_by_now() {
    let moved = ("baseRefName", "trunk".into());
    let offer = merges(std::slice::from_ref(&moved));
    assert!(
        matches!(
            &offer,
            Ok(MergeOffer::Ways(ways)) if ways.iter().all(|merge| merge.base == "trunk")
        ),
        "{offer:?}"
    );
    assert_eq!(
        merges(&[moved, ("mergeStateStatus", "DIRTY".into())]),
        Err("#2 has conflicts with trunk".into())
    );
}

#[test]
fn says_where_the_branch_merged_into_is_that_of_a_merged_pull_request() {
    let on = |tip: &str, default_branch: &str| {
        let mut repository = mergeable()["repository"].clone();
        repository["defaultBranchRef"] = serde_json::json!({"name": default_branch});
        let branch = serde_json::json!({
            "target": {"oid": tip},
            "associatedPullRequests": {"nodes": [
                {"number": 1, "baseRefName": "trunk", "headRefOid": "merged"}
            ]},
        });
        [
            ("baseRefName", "one".into()),
            ("baseRef", branch),
            ("repository", repository),
        ]
    };
    let merged = MergedBase {
        number: 1,
        into: "trunk".into(),
    };
    for (fields, expected, why) in [
        (
            on("merged", "main"),
            Some(merged),
            "it was kept as it was merged",
        ),
        (on("newer", "main"), None, "it has commits to merge again"),
        (on("merged", "one"), None, "it is the default branch"),
    ] {
        let offer = merges(&fields);
        assert!(
            matches!(
                &offer,
                Ok(MergeOffer::Ways(ways))
                    if ways.iter().all(|merge| merge.base_merged == expected)
            ),
            "{why}: {offer:?}"
        );
    }
}

#[test]
fn offers_to_merge_a_blocked_pull_request_once_it_is_ready() {
    let blocked = ("mergeStateStatus", "BLOCKED".into());
    assert_eq!(merges(std::slice::from_ref(&blocked)), Ok(ways(true)));

    let mut repository = mergeable()["repository"].clone();
    repository["autoMergeAllowed"] = false.into();
    for (field, value, why) in [
        (
            "repository",
            repository,
            "Its repository doesn't allow auto-merge",
        ),
        (
            "viewerCanEnableAutoMerge",
            false.into(),
            "It doesn't let you turn on auto-merge",
        ),
    ] {
        assert_eq!(
            merges(&[blocked.clone(), (field, value)]),
            Err(format!(
                "GitHub blocks merging #2 until it has the checks and reviews that main \
                 requires. {why}"
            ))
        );
    }
}

#[test]
fn leaves_the_way_to_merge_to_a_merge_queue() {
    let queue = ("isMergeQueueEnabled", true.into());
    // A queue takes one that isn't ready whatever the repository says of auto-merge.
    let mut repository = mergeable()["repository"].clone();
    repository["autoMergeAllowed"] = false.into();
    for (status, when_ready) in [("CLEAN", false), ("BLOCKED", true)] {
        assert_eq!(
            merges(&[
                queue.clone(),
                ("mergeStateStatus", status.into()),
                ("repository", repository.clone()),
            ]),
            Ok(MergeOffer::Ways(vec![Merge {
                method: MergeMethod::Queue,
                base: "main".into(),
                base_merged: None,
                message: None,
                stack: None,
                when_ready,
            }]))
        );
    }
    assert_eq!(
        merges(&[queue, ("isInMergeQueue", true.into())]),
        Err("#2 is already in the merge queue of main".into())
    );
}

#[test]
fn offers_to_turn_off_auto_merge() {
    let request = serde_json::json!({"pullRequest": {"number": 2}});
    let on = ("autoMergeRequest", request);
    assert_eq!(
        merges(&[on.clone(), ("headRefOid", "newer".into())]),
        Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
            covers: vec![2],
            is_stack: false,
        }))
    );
    assert_eq!(
        merges(&[on, ("viewerCanDisableAutoMerge", false.into())]),
        Err("GitHub merges #2 once it is ready, and doesn't let you turn that off".into())
    );
}

#[test]
fn merges_only_the_commit_that_was_seen() -> Result<()> {
    let message = MergeMessage {
        headline: "Merge it".into(),
        body: "Why".into(),
    };
    let stack = || Some(whole_stack());
    for (method, message, stack, when_ready, expected) in [
        (
            MergeMethod::Squash,
            Some(message.clone()),
            None,
            false,
            "mergePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head, \
             mergeMethod: SQUASH, commitHeadline: $headline, commitBody: $body }) id=PR_2 -f \
             head=head -f headline=Merge it -f body=Why",
        ),
        (
            MergeMethod::Rebase,
            None,
            None,
            false,
            "mergePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head, \
             mergeMethod: REBASE }) id=PR_2 -f head=head",
        ),
        (
            MergeMethod::Squash,
            Some(message),
            None,
            true,
            "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head, \
             mergeMethod: SQUASH, commitHeadline: $headline, commitBody: $body }) id=PR_2 -f \
             head=head -f headline=Merge it -f body=Why",
        ),
        (
            MergeMethod::Merge,
            None,
            stack(),
            true,
            "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head, \
             mergeMethod: MERGE, includeStack: true }) id=PR_2 -f head=head",
        ),
        (
            MergeMethod::Queue,
            None,
            None,
            true,
            "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head \
             }) id=PR_2 -f head=head",
        ),
        (
            MergeMethod::Queue,
            None,
            None,
            false,
            "enqueuePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head }) \
             id=PR_2 -f head=head",
        ),
    ] {
        let merge = Merge {
            method,
            base: "main".into(),
            base_merged: None,
            message,
            stack,
            when_ready,
        };
        assert_eq!(changed(ReviewChange::Merge(merge))?, [expected]);
    }
    Ok(())
}

/// What `change` to pull request 2 has GitHub change.
fn changed(change: ReviewChange) -> Result<Vec<String>> {
    let dir = tempfile::tempdir()?;
    let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
    gh.review(&ReviewRequest {
        pull_request: reviewed()?,
        change,
    })?;
    changes(dir.path())
}

#[test]
fn turns_off_the_auto_merge_of_all_that_it_covers() -> Result<()> {
    for (is_stack, include_stack) in [(false, ""), (true, ", includeStack: true")] {
        let auto_merge = AutoMerge {
            covers: vec![2],
            is_stack,
        };
        assert_eq!(
            changed(ReviewChange::TurnOffAutoMerge(auto_merge))?,
            [format!(
                "disablePullRequestAutoMerge(input: {{pullRequestId: $id{include_stack}}}) \
                 id=PR_2"
            )]
        );
    }
    Ok(())
}

#[test]
fn changes_the_branch_that_a_pull_request_goes_into() -> Result<()> {
    assert_eq!(
        changed(ReviewChange::ChangeBase("main".into()))?,
        [
            "updatePullRequest(input: {pullRequestId: $id, baseRefName: $base}) id=PR_2 \
             -f base=main"
        ]
    );
    Ok(())
}

#[test]
fn links_pull_requests_into_a_stack() -> Result<()> {
    let link = |on: Option<StackTop>, answer: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let asked = dir.path().join("asked");
        let gh = fake_gh(
            dir.path(),
            &format!("echo \"$*\" > '{}'\n{answer}", asked.display()),
        )?;
        let member = |number| StackMember {
            number,
            title: String::new(),
        };
        gh.review(&ReviewRequest {
            pull_request: reviewed()?,
            change: ReviewChange::LinkStack(StackLink {
                on,
                base: "main".into(),
                pull_requests: vec![member(1), member(2)],
            }),
        })?;
        Ok(std::fs::read_to_string(asked)?.trim().to_owned())
    };
    let top = || {
        Some(StackTop {
            stack: 9,
            pull_request: 8,
            position: 3,
        })
    };
    let fields = "--hostname github.com --method POST -F pull_requests[]=1 -F pull_requests[]=2";
    assert_eq!(
        link(None, "echo '{}'")?,
        format!("api repos/me/repo/stacks {fields}")
    );
    assert_eq!(
        link(top(), "echo '{}'")?,
        format!("api repos/me/repo/stacks/9/add {fields}")
    );
    let refused = |on, answer: &str| {
        let answer = format!("echo 'gh: {answer}' >&2; exit 1");
        link(on, &answer).map_err(|error| error.to_string())
    };
    assert_eq!(
        refused(None, "Not Found (HTTP 404)"),
        Err("me/repo has no stacks, or you can't write to it".into())
    );
    assert_eq!(
        refused(top(), "Not Found (HTTP 404)"),
        Err("GitHub can't find the stack of #8. Refresh to see whether it is still there".into())
    );
    assert_eq!(
        refused(None, "Pull requests must form a stack (HTTP 422)"),
        Err("gh: Pull requests must form a stack (HTTP 422)".into())
    );
    Ok(())
}

#[test]
fn merges_one_that_became_ready_while_it_was_asked_about() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let asked = dir.path().join("asked");
    let gh = fake_gh(
        dir.path(),
        &format!(
            r#"case "$*" in
  *enablePullRequestAutoMerge*)
    echo 'gh: Pull request Pull request is in clean status' >&2; exit 1 ;;
  *mergePullRequest*) echo "$*" > '{}'; echo '{{"data": {{}}}}' ;;
esac"#,
            asked.display()
        ),
    )?;
    gh.review(&ReviewRequest {
        pull_request: reviewed()?,
        change: ReviewChange::Merge(Merge {
            method: MergeMethod::Rebase,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: None,
            when_ready: true,
        }),
    })?;
    assert!(asked.exists());
    Ok(())
}

#[test]
fn asks_an_older_server_nothing_of_stacks() -> Result<()> {
    for error in [
        "Field 'autoMergeRequest' doesn't accept argument 'includeStack'",
        "Field 'stack' doesn't exist on type 'PullRequest'",
    ] {
        let dir = tempfile::tempdir()?;
        let script = r#"case "$*" in
  *includeStack*|*stackEntry*) echo "gh: ERROR" >&2; exit 1 ;;
  *) echo '{"data": {"repository": {"defaultBranchRef": null, "pullRequests": {"nodes": []}}}}' ;;
esac"#;
        let gh = fake_gh(dir.path(), &script.replace("ERROR", error))?;
        assert_eq!(gh.reviewable(&reviewed()?.repo)?, [], "{error}");
    }
    Ok(())
}

/// What `merges` answers for pull request 2, of which GitHub says `node`, in a stack on 1,
/// which is `below`.
fn stacked_merges(
    node: &serde_json::Value,
    below: &serde_json::Value,
) -> Result<MergeOffer, String> {
    let mut node = node.clone();
    node["stackEntry"] = serde_json::json!({"position": 3});
    node["stack"] = serde_json::json!({"baseRefName": "main", "entries": {"nodes": [
        {"position": 1, "pullRequest": {"number": 9, "title": "", "state": "MERGED",
            "isDraft": false, "mergeStateStatus": "UNKNOWN", "baseRefName": "main"}},
        {"position": 2, "pullRequest": below},
        {"position": 3, "pullRequest": {"number": 2, "title": "Two", "state": "OPEN",
            "isDraft": false, "mergeStateStatus": "CLEAN", "baseRefName": "one"}},
        {"position": 4, "pullRequest": {"number": 8, "title": "Eight", "state": "OPEN",
            "isDraft": true, "mergeStateStatus": "DIRTY", "baseRefName": "feature"}},
    ]}});
    merges_of(&node)
}

/// That of pull request 1, with 2 on it.
fn below(state: &str, is_draft: bool, status: &str) -> serde_json::Value {
    serde_json::json!({"number": 1, "title": "One", "state": state, "isDraft": is_draft,
        "mergeStateStatus": status, "baseRefName": "main"})
}

/// The stack of pull request 2, with 1 below it.
fn whole_stack() -> Stack {
    let member = |number, title: &str| StackMember {
        number,
        title: title.into(),
    };
    Stack {
        below: vec![member(1, "One")],
        above: vec![member(8, "Eight")],
    }
}

fn only_merge_commits() -> serde_json::Value {
    let mut node = mergeable();
    node["repository"]["rebaseMergeAllowed"] = false.into();
    node
}

#[test]
fn says_what_merges_with_a_pull_request_in_a_stack() {
    let node = only_merge_commits();
    assert_eq!(
        stacked_merges(&node, &below("OPEN", false, "CLEAN")),
        Ok(MergeOffer::Ways(vec![Merge {
            method: MergeMethod::Merge,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: Some(whole_stack()),
            when_ready: false,
        }]))
    );
    let alone = stacked_merges(&node, &below("MERGED", false, "UNKNOWN"));
    assert!(
        matches!(
            &alone,
            Ok(MergeOffer::Ways(ways)) if matches!(
                &ways[..],
                [Merge { message: Some(_), stack: Some(stack), .. }] if stack.below.is_empty()
            )
        ),
        "{alone:?}"
    );
    assert_eq!(
        stacked_merges(&node, &below("OPEN", true, "CLEAN")),
        Err(
            "#2 merges with those under it in its stack, which can't all be merged:\n\
             \n1. #1 One\
             \n   #1 is a draft\
             \n2. #2 Two"
                .into()
        )
    );
}

#[test]
fn offers_to_merge_a_stack_once_all_of_it_is_ready() {
    let blocked = below("OPEN", false, "BLOCKED");
    let mut node = only_merge_commits();
    node["viewerCanEnableAutoMerge"] = false.into();
    node["viewerCanEnableStackAutoMerge"] = true.into();
    assert_eq!(
        stacked_merges(&node, &blocked),
        Ok(MergeOffer::Ways(vec![Merge {
            method: MergeMethod::Merge,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: Some(whole_stack()),
            when_ready: true,
        }]))
    );
    // As an older server answers, which can't say.
    node["viewerCanEnableStackAutoMerge"] = serde_json::Value::Null;
    assert_eq!(
        stacked_merges(&node, &blocked),
        Err(
            "#2 merges with those under it in its stack, and GitHub blocks merging #1 until \
             it has the checks and reviews that main requires. It doesn't let you turn on \
             auto-merge"
                .into()
        )
    );
}

#[test]
fn names_all_that_the_auto_merge_of_a_stack_covers() {
    let mut node = only_merge_commits();
    node["viewerCanDisableAutoMerge"] = false.into();
    node["viewerCanDisableStackAutoMerge"] = true.into();
    // It is held by the pull request on 2.
    node["stackAutoMergeRequest"] = serde_json::json!({"pullRequest": {"number": 8}});
    assert_eq!(
        stacked_merges(&node, &below("OPEN", false, "BLOCKED")),
        Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
            covers: vec![1, 2, 8],
            is_stack: true,
        }))
    );
}

#[test]
fn merges_where_github_has_no_stacks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let answer = serde_json::json!({"data": {"node": mergeable()}});
    let script = format!(
        r#"case "$*" in
  *stackEntry*) echo "gh: Field 'stack' doesn't exist on type 'PullRequest'" >&2; exit 1 ;;
  *) echo '{answer}' ;;
esac"#
    );
    let offer = fake_gh(dir.path(), &script)?.merges(&reviewed()?)?;
    assert_eq!(offer, ways(false));
    Ok(())
}

#[test]
fn waits_for_github_to_merge_a_stack() -> Result<()> {
    const PENDING: &str =
        r#"{"status": "pending", "details": {"message": "Pending", "uuid": "u1"}}"#;
    let merge = |answers: &[&str]| -> Result<(Result<(), String>, String)> {
        let dir = tempfile::tempdir()?;
        for (index, answer) in answers.iter().enumerate() {
            std::fs::write(dir.path().join(format!("answer{index}")), answer)?;
        }
        let script = format!(
            r#"cd '{}'
echo "$*" >> asked
cat "answer$(($(wc -l < asked) - 1))""#,
            dir.path().display()
        );
        let gh = fake_gh(dir.path(), &script)?;
        let result = gh.review(&ReviewRequest {
            pull_request: reviewed()?,
            change: ReviewChange::Merge(Merge {
                method: MergeMethod::Squash,
                base: "main".into(),
                base_merged: None,
                message: Some(MergeMessage {
                    headline: "Merge it".into(),
                    body: "Why".into(),
                }),
                stack: Some(Stack {
                    below: vec![],
                    above: vec![],
                }),
                when_ready: false,
            }),
        });
        let asked = std::fs::read_to_string(dir.path().join("asked"))?;
        Ok((result.map_err(|error| error.to_string()), asked))
    };
    let merged = r#"{"status": "merged", "details": {"message": "Merged", "sha": "new"}}"#;
    let (result, asked) = merge(&[PENDING, merged])?;
    assert_eq!(result, Ok(()));
    assert_eq!(
        asked.lines().collect::<Vec<_>>(),
        [
            "api repos/me/repo/pulls/2/merge-async --hostname github.com --method PUT \
             -f sha=head -f merge_method=squash -f merge_action=direct_merge \
             -f commit_title=Merge it -f commit_message=Why",
            "api repos/me/repo/pulls/2/merge-async/u1 --hostname github.com",
        ]
    );
    let failed = r#"{"status": "failed", "details": {"message": "The stack isn't linear"}}"#;
    assert_eq!(merge(&[failed])?.0, Err("The stack isn't linear".into()));
    Ok(())
}

#[test]
fn replies_in_the_pending_review() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
    gh.reply(&reviewed()?, "T1", "Because")?;
    assert_eq!(
        changes(dir.path())?,
        [
            "addPullRequestReviewThreadReply(input: { pullRequestReviewId: $review, \
             pullRequestReviewThreadId: $thread, body: $body }) review=pending -f thread=T1 \
             -f body=Because"
        ]
    );
    Ok(())
}

#[test]
fn refuses_to_review_a_commit_that_is_no_longer_the_head() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = reviewing_gh(dir.path(), "newer", PENDING, THREAD, 1)?;
    let refused = gh.comment(&reviewed()?, &place(None), "Why?");
    assert_eq!(
        refused.map_err(|error| error.to_string()),
        Err("#2 has new commits. Refresh to see them".into())
    );
    assert_eq!(changes(dir.path())?, [""; 0]);
    Ok(())
}

#[test]
fn submits_the_pending_review_or_one_without_comments() -> Result<()> {
    for (reviews, verdict, summary, expected) in [
        (
            PENDING,
            Verdict::Comment,
            "",
            &[
                "submitPullRequestReview(input: {pullRequestReviewId: $review, event: COMMENT}) \
               review=pending",
            ][..],
        ),
        (
            "",
            Verdict::RequestChanges,
            "Not yet",
            &[
                "addPullRequestReview(input: {pullRequestId: $id, commitOID: $head}) id=PR_2 \
                 -f head=head",
                "submitPullRequestReview(input: {pullRequestReviewId: $review, event: \
                 REQUEST_CHANGES, body: $body}) review=new -f body=Not yet",
            ],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", reviews, THREAD, 0)?;
        gh.submit_review(&reviewed()?, verdict, summary)?;
        assert_eq!(changes(dir.path())?, expected);
    }
    Ok(())
}

#[test]
fn reads_which_files_are_viewed_from_every_page() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = fake_gh(
        dir.path(),
        r#"case "$*" in
  *after=next*) echo '{"data": {"node": {"files": {
    "nodes": [{"path": "c", "viewerViewedState": "UNVIEWED"}],
    "pageInfo": {"hasNextPage": false, "endCursor": "last"}}}}}' ;;
  *) echo '{"data": {"node": {"files": {
    "nodes": [{"path": "a", "viewerViewedState": "VIEWED"},
              {"path": "b", "viewerViewedState": "DISMISSED"}],
    "pageInfo": {"hasNextPage": true, "endCursor": "next"}}}}}' ;;
esac"#,
    )?;
    assert_eq!(
        gh.viewed_files(&reviewed()?)?,
        BTreeMap::from([
            ("a".to_owned(), ViewedState::Viewed),
            ("b".to_owned(), ViewedState::ChangedSince),
            ("c".to_owned(), ViewedState::Unviewed),
        ])
    );
    Ok(())
}

#[test]
fn marks_files_as_viewed_a_batch_at_a_time() -> Result<()> {
    let files: Vec<_> = (0..=MARKED_AT_ONCE)
        .map(|file| format!("{file}.rs"))
        .collect();
    for (viewed, mark) in [(true, "markFileAsViewed"), (false, "unmarkFileAsViewed")] {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", "", THREAD, 0)?;
        gh.mark_viewed(&reviewed()?, &files, viewed)?;
        let sent = changes(dir.path())?;
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].contains(" -f path1=0.rs -f path2=1.rs"), "{sent:?}");
        assert_eq!(
            sent[1],
            format!(
                "path1: {mark}(input: {{pullRequestId: $id, path: $path1}}) id=PR_2 -f \
                 path1=20.rs"
            )
        );
    }
    Ok(())
}

#[test]
fn refuses_to_mark_files_of_a_commit_that_is_no_longer_the_head() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gh = reviewing_gh(dir.path(), "newer", "", THREAD, 0)?;
    let refused = gh.mark_viewed(&reviewed()?, &["a.rs".into()], true);
    assert_eq!(
        refused.map_err(|error| error.to_string()),
        Err("#2 has new commits. Refresh to see them".into())
    );
    assert_eq!(changes(dir.path())?, [""; 0]);
    Ok(())
}

#[test]
fn reads_the_comments() -> Result<()> {
    use DiffLine::{New, Old};
    let dir = tempfile::tempdir()?;
    let gh = fake_gh(
        dir.path(),
        r#"cat <<'JSON'
{"data": {"node": {"headRefOid": "head", "reviewThreads": {"nodes": [
  {"id": "T1", "path": "a", "line": 9, "startLine": 9, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T1"}]},
   "comments": {"nodes": [
     {"id": "1", "author": {"login": "me"}, "createdAt": "1970-01-01T00:01:00Z",
      "body": "one line", "state": "PENDING"}]}},
  {"id": "T2", "path": "a", "line": 9, "startLine": 8, "diffSide": "RIGHT", "startDiffSide": "LEFT",
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": 6, "first": {"nodes": [{"diffHunk": "@@ T2"}]},
   "comments": {"nodes": [
     {"id": "2", "author": {"login": "me"}, "createdAt": "1970-01-01T00:02:00Z",
      "body": "range", "state": "SUBMITTED"},
     {"id": "5", "author": null, "createdAt": "1970-01-01T00:05:00Z",
      "body": "reply", "state": "SUBMITTED"}]}},
  {"id": "T3", "path": "a", "line": null, "startLine": null, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T3"}]},
   "comments": {"nodes": [
     {"id": "3", "author": {"login": "me"}, "createdAt": "1970-01-01T00:03:00Z",
      "body": "outdated", "state": "SUBMITTED"}]}},
  {"id": "T4", "path": "b", "line": null, "startLine": null, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "FILE", "isResolved": true,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T4"}]},
   "comments": {"nodes": [
     {"id": "4", "author": {"login": "me"}, "createdAt": "1970-01-01T00:04:00Z",
      "body": "file", "state": "SUBMITTED"}]}}
]},
"comments": {"nodes": [
  {"author": {"login": "me"}, "createdAt": "1970-01-01T00:02:00Z", "body": "talk"}]},
"reviews": {"nodes": [
  {"author": null, "createdAt": "1970-01-01T00:01:00Z", "body": "", "state": "APPROVED"},
  {"author": {"login": "me"}, "createdAt": "1970-01-01T00:03:00Z", "body": "", "state": "COMMENTED"}]}
}}}
JSON"#,
    )?;
    let threads = gh.threads(&reviewed()?)?;
    assert_eq!(threads.head, "head");
    let comment = |id: &str, author: &str, created, body: &str, is_pending| Comment {
        id: id.into(),
        author: author.into(),
        created,
        body: body.into(),
        is_pending,
    };
    let thread = |id: &str, path: &str, lines, is_resolved, comments| Thread {
        is_outdated: id == "T3",
        code: format!("@@ {id}"),
        id: id.into(),
        place: Place {
            path: path.into(),
            lines,
        },
        is_resolved,
        comments,
    };
    assert_eq!(
        threads.threads,
        [
            thread(
                "T1",
                "a",
                Some((New(9), New(9))),
                false,
                vec![comment("1", "me", 60, "one line", true)]
            ),
            thread(
                "T2",
                "a",
                Some((Old(8), New(9))),
                false,
                vec![
                    comment("2", "me", 120, "range", false),
                    comment("5", "", 300, "reply", false)
                ]
            ),
            thread(
                "T3",
                "a",
                Some((New(7), New(7))),
                false,
                vec![comment("3", "me", 180, "outdated", false)]
            ),
            thread(
                "T4",
                "b",
                None,
                true,
                vec![comment("4", "me", 240, "file", false)]
            ),
        ]
    );
    let states: Vec<_> = threads.threads.iter().map(Thread::state).collect();
    assert_eq!(
        states,
        [
            ThreadState::Pending,
            ThreadState::Open,
            ThreadState::Open,
            ThreadState::Resolved
        ]
    );
    let remark = |author: &str, created, body: &str, kind| Remark {
        author: author.into(),
        created,
        body: body.into(),
        kind,
    };
    assert_eq!(
        threads.remarks,
        [
            remark("", 60, "", RemarkKind::Approved),
            remark("me", 120, "talk", RemarkKind::Comment),
        ]
    );
    Ok(())
}

#[test]
fn deletes_a_comment_only_while_it_is_pending() -> Result<()> {
    for (node, refused) in [
        (r#"{"state": "PENDING"}"#, None),
        (
            r#"{"state": "SUBMITTED"}"#,
            Some("The comment has been submitted, so it is no longer pending"),
        ),
        ("null", Some("The comment is already gone")),
    ] {
        let dir = tempfile::tempdir()?;
        let deleted = dir.path().join("deleted");
        let script = r#"case "$*" in
  *deletePullRequestReviewComment*id=comment*) touch 'DELETED'; echo '{"data": {}}' ;;
  *) echo '{"data": {"node": NODE}}' ;;
esac"#;
        let script = script
            .replace("DELETED", &deleted.display().to_string())
            .replace("NODE", node);
        let gh = fake_gh(dir.path(), &script)?;
        let result = gh.delete_pending_comment(&reviewed()?, "comment");
        assert_eq!(
            result.map_err(|error| error.to_string()).err().as_deref(),
            refused
        );
        assert_eq!(deleted.exists(), refused.is_none());
    }
    Ok(())
}
