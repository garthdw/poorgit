---
title: Pull requests
description: Fetching pull requests through `gh`, and building the URLs of hosting services.
page_type: concept
weight: 110
---

# Pull requests

## Creating one

As in lazygit, `o` on a local branch opens the page that creates its pull request into the default branch, `O` offers where it goes, and `ctrl+y` copies the URL `o` opens. A pull request is made from the branch's upstream, by the upstream's name on its remote, so a branch with no upstream, or one that tracks another local branch, is refused.

`O` offers, for the selected branch, the default branch or a branch picked from a remote, and the same for the checked-out branch when it is another, after the checked-out branch into the selected one. lazygit asks for the remote and the branch in prompts that suggest them; poorgit, whose prompts don't suggest, offers them as menus, which `/` filters. With one remote, its branches come at once. As in lazygit, the page is on `origin`'s hosting service even when the branch was picked from another remote.

## GitHub's pull requests

As lazygit's `refreshGithubPullRequests`, poorgit fetches the pull requests of the local branches whose upstream is on a remote, through `gh api graphql`: up to five of the newest from each upstream's name, in requests of a fifth of the branches each, or ten if that is more, all sent at once and given 10 seconds. A pull request belongs to a branch whose upstream is its head: the same name, on a remote whose repository's owner, ignoring case, is the head repository's, a fork's for a pull request from one. The newest wins.

The remotes asked about are those on an enabled forge (below), here GitHub, whose host gh is logged in to (`gh auth token --hostname`). gh is found as `$GH_PATH`, else on `PATH`. Without it, or logged out, there are none, and nothing is said. If gh fails for another reason, the fetch fails with what gh printed. Pull requests go into the base remote's repository: the remote `gh repo set-default` chose (`remote.<name>.gh-resolved`), else the only one, else `upstream`. The forge names that setting (`Forge::base_setting`), and `poorgit-git` reads and writes it. Where that leaves none, a menu asks, and writes the answer as gh does: once a session for the branches, and each time the list of open pull requests is loaded. `b` in the list opens the same menu to change it, which lazygit can't, with the remotes that `ReviewCommand::FindBaseRemotes` finds. The setting is taken from the remote that had it, as the first one found is used.

lazygit fetches them with each refresh of the branches, but its timer refreshes only the files; poorgit's timer reads everything. So poorgit fetches at startup, on a refresh asked for (`R`), after each fetch, pull or push, after a background fetch that succeeds, and when a refresh finds a branch's upstream or a remote's URL changed, never two at once. A failed fetch is logged in the command log rather than interrupting. The next fetch asked for, or background fetch that succeeds, tries again; the timed refresh and a background fetch that fails don't, as they would fill the log every few seconds while the network is down.

The pull requests are cached by repository path in `github_pull_requests.json` in poorgit's directory of the platform's cache directory (`~/Library/Caches/poorgit/` on macOS, `$XDG_CACHE_HOME/poorgit/` elsewhere), and shown from it at startup until a fetch answers. Each save drops the entries of repositories whose path no longer exists.

## Showing them

As in lazygit, a branch's pull request is shown between its recency and its name: its service's icon with Nerd Fonts, else `●`, in GitHub's colour for its state, or for an open one whose checks have run, their state's `✓`, `●`, `✗`, `!` or `○`. Once any branch has one, every line has the column. A branch in `git.mainBranches` shows only an open or draft pull request, as one that is merged or closed is taken for a mistake.

Above the selected branch's log is lazygit's header: the state, badged with Nerd Fonts, the checks' state, and the title and number, each an OSC 8 link to the pull request, the checks' to its checks, with a rule under it. The runner writes it to the log's terminal before the log, as lazygit's `PrefixForWidth` prefixes its task's output, and the log is rendered again when pull requests read from a fetch or the cache change its header.

## Opening one

As in lazygit, `G` opens the selected branch's pull request in the branches panel, and the checked-out branch's in the commits panel. It is refused where the branch has none: "No pull request found for this branch". Unlike their column and header, it opens a main branch's merged or closed pull request too, as lazygit's does. Once a branch has a pull request, `ctrl+y` copies its URL rather than that of the page that creates one.

Focused on the diff of commits, from the commits panel, a local branch's commits or the files of a commit of either, `G` opens the pull request's `/changes/` page for those commits at the selected line, as the fork's `openPullRequestAtSelectedLine` does. A single commit is named by its hash, and a range as the commit it starts after, or `BASE` where it starts where the pull request does, then its newest commit. The line is `#diff-<SHA-256 of the path>`, then `R` and the new file's line for an added or unchanged line or a hunk header, or `L` and the old file's for a deleted one; a row that is no line of the file, such as the header naming it, opens the file. In a stack of branches, each with a pull request, the commits are in the pull request of the branch the newest of them is on. `G` is refused for commits in several pull requests, a branch with none, and commits the pull request doesn't hold: those not pushed. It isn't offered over other diffs, such as the working tree's, which no pull request shows. lazygit also refuses it in diffing mode and over the custom patch, which poorgit doesn't have or doesn't show.

## Browsing the open ones

The last tab of the branches panel lists the 50 open pull requests of the base remote's repository that were updated last. lazygit has no such tab. `reviews.rs` in `poorgit-ui` holds the list, `reviews.rs` in `poorgit-core` runs the review commands in the session and has what every frontend shows of a review, such as its marks and stacks, and `github/review.rs` in `poorgit-hosting` asks for them. It is loaded on switching to the tab, on `R` there, after the menu above chooses a base remote and after each change poorgit makes to a pull request, never two at once. While the list is shown, it is also loaded again, without a status, after each background fetch that succeeds (`Event::FetchedInBackground`), and on going back to it from the files of a pull request. That leaves out the threads, and waits while the diff has focus or the files are open, as a pull request merged meanwhile would go from under whoever reads it. If one is opened before such a load is done, what it found is dropped, as going back to the list loads it again. `G` there opens the selected one. Each load is cached by repository path in `open_pull_requests.json`, beside the branches' cache above, and the first load of a session shows what is there (`Event::ReviewsCached`) until GitHub answers, which takes seconds for a large repository. It isn't shown if the base remote or its repository is another by then. Threads and viewed marks aren't cached. GitHub works out whether a pull request conflicts (`mergeable`) only once asked, and again after each push to either of its branches, and answers `UNKNOWN` until then. So while any is unknown, the list is loaded again without a status after 3 seconds, at most 3 times (`Reviews::wait_for_service`). The same goes after a merge from poorgit, while a pull request still goes into the merged one's branch: GitHub has it go into another only once that branch is deleted, a moment after the merge, or never if the branch is kept. The selected one stays selected by its number, as each comment or push moves a pull request to the top.

`Reviews::load` puts each GitHub stack (`Reviewable::stack`) together, from the lowest up. After it come those based on the branch of one of its pull requests without being in it (`Reviewable::based_on`), which is worked out from the branches' names. Merging treats the two differently, so `pull_request::place_in_list` gives a stack a rail and the others a `↳`. A stack's position and size count its merged pull requests, and the list may lack some of its open ones, so the rail joins only those listed. An older GitHub Enterprise Server has no stacks, so `Gh::graphql_of_stacks` asks again without them, and every pull request on another's branch is then based on it.

GitHub's diff is from the merge base of the base and head branches to the head, so `Commands::fetch_merge_base` finds that commit, after fetching both tips by hash if either is missing. No ref keeps them, so `git gc` may drop them later, and they are then fetched again. Only the selected pull request's commits are fetched, one fetch at a time, so moving through the list doesn't fetch each one passed. The fetch doesn't hold the repository, which can be refreshed and changed meanwhile. One that fails shows why, and is tried again once the list is loaded again.

GitHub says that a pull request conflicts, but not in which files. So once the commits of one that does are fetched, `Commands::fetch_conflicts` merges it with `git merge-tree`, which needs git 2.38 but no working tree, and lists the files that conflict. It merges into the branch's tip (`Reviewable::base_tip`), as the commit that GitHub diffs from (`baseRefOid`) moves only with a push to the pull request, and may be from before the change that conflicts. The files are found again when either tip moves (`Review::load_conflicts`). The tip is fetched along with the commits if those have to be, and otherwise by itself if it is missing, in turn with the fetches above.

The diff is a `Source::CommitRange`, drawn as the diff of a range of commits is. The commits needn't be on any local branch, so discarding lines from them and opening the branch's pull request at a line aren't offered there.

The main pane has tabs over a pull request, `reviews::Tab`. The diff is rendered whichever is shown, so that it is ready to switch to. `App::review_page` is the tab shown in its place, if one is, and then the pane takes none of the diff's keys. Selecting another pull request goes back to the description.

`markdown.rs` lays the description and the comments out from `pulldown-cmark`'s events, as rows that know where their links are. As on GitHub, a line break in the source breaks the line, HTML comments are left out, and a URL is a link. HTML elements aren't drawn, but their text is, broken into lines where the elements are. Only a link to a web page opens, as a `lazygit-edit://` one written by someone else would open any file in the editor.

Where the terminal draws images, as it must for [a renderer's](diff-renderers.md#images), `pictures.rs` has those of the text on screen loaded, a few at a time, and fits the ones in view to their cells on a background thread. `images.rs` then sends them to the terminal as it does a diff's. Until an image is loaded, and if it can't be, its description shows.

`Gh::source` first has GitHub render the image's address as Markdown, for the address that GitHub's own pages load it from:

- **An attachment** in a private repository is only at an address that GitHub signs for whoever asks.
- **An image on another site** comes through GitHub's proxy, so opening a pull request doesn't tell that site who reads it. An address that isn't GitHub's isn't loaded.

A video is an attachment's address alone on its line, as its author uploaded it. Only GitHub can tell whether that is a video, so `markdown.rs` goes by the line and asks nothing until it is clicked. `Gh::video` then finds its address as it does an image's, and saves it to a temporary directory that the session's `Reviews` deletes as it closes. The address is found anew for each play, as it expires in minutes, and anyone who has it can load the video, so errors leave it out. The file opens in the default program for its extension, so only those of the videos that GitHub shows are let through.

The comments tab lists `pull_request::items`: the remarks on the pull request as a whole, then the threads by path and line. Unlike the diff's marks, these include threads whose lines have changed since (`Thread::is_outdated`), and they show whatever commit the diff is of. Each thread is under the end of the hunk that GitHub keeps from when it was written. Going from one to its lines reads the diff as far as it has to. A remark can't be replied to: GitHub publishes it at once, and everything else here waits for the review to be submitted.

## A pull request's files

`universal.goInto` opens the files of the selected pull request in place of the list, as `View::ReviewFiles`. `reviews::Files` holds their tree and what is selected in it, and `Review`, in `poorgit-core`, what both apps know of the pull request: its threads, and which files are listed and viewed. The main pane then has the diff alone, without the tabs: a `Source::CommitRange` limited to the paths selected, or for the root item, the same whole diff as the list shows. `App::is_reviewing` is whether either view has focus, so comments and their marks work in both.

`RepoHistory::changes_between` lists the files, from the merge base to the head, so they show before GitHub answers. They are listed again when the head moves. A file that GitHub doesn't list, as where the two pair up renames differently, has no mark and can't be given one, and the count leaves it out.

The files can be laid out in the order of a `fileOrderCommand`, as those of a commit can ([Commit files](commit-files.md#dependency-order)).

GitHub keeps a viewed state for each file and user: `VIEWED`, `UNVIEWED`, or `DISMISSED` for one that has changed since it was viewed. `Gh::viewed_files` reads them, a page of 100 at a time, when the files are opened or refreshed, and once the pull request has new commits. A comment or a review changes none of them, so the list alone is loaded after one. `Gh::mark_viewed` sets them, 20 files to a request, as each is a mutation of its own and a request has 10 seconds.

- **At once:** a mark shows before it is sent. If it can't be sent, the states are loaded again.
- **Together:** the session's `ViewedMarks` holds marks back until two seconds after the last one, or until there are five files. One thread sends them, so a later mark on a file is made after an earlier one. Reading the states, closing the session and quitting send them without the wait.
- **Racing a load:** states asked for before a mark may come after it, without it. `Review::viewed_loaded` drops them, and they are asked for again once no mark is on its way. They are asked for one at a time, as a later answer could otherwise come first.
- **New commits:** GitHub marks a file as it is at the head. A mark is refused if the head isn't the commit whose files are listed, or it would hide changes that the user hasn't seen.

`branches.nextUnviewedFile` (`u`) goes through the files in the order they are shown, from the selected one and round again, leaving [generated ones](commit-files.md) until no other is left. The order doesn't change as files are viewed.

`universal.select` marks the files selected in the list, or the one that the diff has at the selection, and then goes to the next in the same way. If they are all viewed it takes the marks off, and stays. In the diff, it does nothing while another file's diff is rendering: pressing the key again before that shows neither marks a file unseen nor takes the last mark off.

While the key is held it only marks, or only takes marks off, whichever it did first (`Reviews::toggle_viewed`), so it doesn't take the last file's mark off again. Few terminals say when a key is released, so the event loop goes by the time between presses (`LastKey`), and sends `Message::KeyRepeat` for one that is held: the same key within 550 ms, then within 250 ms of each repeat. A second long wait means that it was released. The kitty keyboard protocol does say, but it also changes how other keys arrive, such as `<ctrl+[>` for escape.

### A pull request's commits

While a pull request's files show in the branches panel, the commits tab is `View::ReviewCommits` (`App::lists_review_commits`). The view follows from that, so switching the branches panel to another tab, or closing the files, brings the branch's commits back with their selection. `reviews::Files` holds the list.

- **Reading them:** `FetchReviewCommits` gives them with the merge base, by `RepoHistory::commits_since`, so opening the files reads nothing more. The commits that a merge of the base branch brought in are left out. When the head moves, the last ones stay until the new ones are fetched.
- **A commit's diff** is a plain `Source::Commit`, not one under review. A comment on it goes to an agent, and a custom patch of it can't be moved out of the commit.
- **A commit's files** belong to the list that they were opened from (`CommitFiles::of_review`), so they close with the pull request.
- **Going to the branch's commits**, as filtering the log or a bisect does (`App::focus_commits`), closes the pull request.
- **The log's filter** doesn't apply to them.
- **[Changes since](#changes-since)** a commit leave out that one and those before it (`Review::history_shown`). They are all listed if it isn't among them, as after a rebase.

### Changes since

`branches.showChangesSince` (`W`) narrows a pull request's diff and files to the changes since an earlier head: that of the user's last submitted review, which GitHub gives even while another is pending, or one of the last commits. `Review::show_since` holds the choice, and the diff's `Source::CommitRange` then starts from that commit instead of the merge base.

There is no choice of the changes since each file was viewed. GitHub says that a file has changed since then, but not when that was, and poorgit can't know it for a mark made elsewhere.

- **A rebase, or a merge of the base branch:** `RepoHistory::diff_start` moves the earlier head onto the current merge base with `git merge-tree --merge-base`, which needs git 2.40, and the diff starts from the commit that makes. No ref keeps it, and it is the same each time, so its diff is known as the same one. Otherwise the diff would hold everything that the base branch brought, or that a rebase onto an older commit of it took away. A file that conflicts in that is taken as it was, so its diff can hold some of it.
- **Leaving a stack:** the commits of the pull requests below aren't on the base branch, so nothing tells them from the pull request's own. If they are gone from it, the diff shows them as removed.
- **A force push:** the earlier head is fetched by hash if it is missing.
- **New commits:** where the changes start is found again.
- **Deleted lines:** GitHub numbers them as in the merge base, which they needn't be in this diff. `Review::threads_on` leaves threads on them out, `<enter>` in the comments tab doesn't go to them, and `Review::place_of` refuses comments on them.

## Reviewing

`main.comment` (`t`) comments on the selected rows of a pull request's diff, and `branches.submitReview` (`S`) submits the review. `main.comment` is meant to be the one key for commenting on any diff, whoever the comment is for. The box it opens, `Popup::TextBox`, is generic too: what its text is for is its `Written`.

`main.sendToAgent` (`<ctrl+t>`) in the box gives a comment or reply to a coding agent instead, so `main.comment` stays the one key to start with. The box then waits in `Drafts` until an agent has the comment. `TextBox::for_agent` holds the text that the agent gets, which for a reply quotes the thread too, and tells that box from one typed since.

`reviews::place_of` maps the rows to the lines that GitHub takes a comment on, `RIGHT` for the new file's and `LEFT` for the old one's:

- **Lines** are the first and last one selected, which may be on different sides, as from a deleted line to an added one.
- **Change units and entities** are the first to the last of their new lines. Starting from a deletion would take in the neighbouring units' changes, as git puts a hunk's deletions first. Only where nothing is added are they the old lines.
- **A file's header** is the file.

GitHub's documentation says little about these, but its GraphQL API takes a range across sides and hunks. It refuses one that runs backwards, or a line outside the 3 lines of context it shows, by giving no thread and no error.

`Gh::review` makes the change that a `ReviewRequest` asks for. A comment adds to the user's pending review, of which GitHub allows one for each pull request, so the session sends one thing at a time. If there is none, it starts one at the commit shown, and deletes it if GitHub then refuses the comment and nothing is in it. Comments are refused once the pull request has moved on from the commit shown, as its lines may be others. The TUI keeps the box while the request is in flight, and opens it again with the reason if it fails.

The threads on the selected pull request are loaded with the list, and as another is selected whose threads haven't been since, for the marks in the gutter (`reviews::Mark`). They come with the head they are on, and aren't shown over a diff of another. If they can't be loaded, the last ones stay, or else the comments tab says why. Each brings its first 100 comments, the replies included, and is pending if one of them is. On a row with several, one that ends there comes first, then a pending one, then an open one. An entity's header gets no mark, as its span covers all its units. A thread across both sides is marked only at its ends, as only the whole diff says which lines lie between.

`universal.goInto` (`<enter>`) reads the threads of the diff in `Popup::Threads`, one at a time, which `universal.prevBlock` and `universal.nextBlock` move between. They are all those on a row of the rendering, in the order of the rows they end on, rather than only those on the selection: a comment on an unchanged line is in no hunk or change unit, so moving by those never selects it. The first is the one the gutter marks at the selection, else one that goes on over it, else the next below it. They are those loaded for the marks, so nothing is fetched then. The popup moves below or above the selected rows if it would cover them and there is room. The rows that the thread shown is on are selected, by line even in hunk mode, as a thread needn't be on whole hunks. Closing the popup goes back to what was selected, unless the diff was drawn again meanwhile and its rows may be others. `main.comment` there replies to the one shown, by `ReviewChange::Reply`. `Written::Reply` holds the reader, so the thread stays on screen above the box, and closing the box goes back to it. The reply joins the pending review as a comment does, under the same checks, though GitHub could also take it at once: one key then always means that nothing is seen until the review is submitted.

`universal.remove` (`d`) deletes a pending comment on the selected rows. `Gh::delete_pending_comment` first checks that it is still pending, as it may have been submitted elsewhere and others may have read it. GitHub deletes the review itself with its last comment.

## Hosting services

In `poorgit-hosting`, `pull_request.rs` holds what is the same on any service: the pull requests, their threads, the changes to a review, matching them to branches, and the cache. `forge.rs` holds the `Forge` trait, which a service implements to have its pull requests and reviews read and written, and `Forges`, the ones enabled, which picks the base remote and the forge of each remote, pull request and repository. A pull request names its service (`PullRequest::provider`), so its URLs come from its own forge. The UI reaches services only through `Forges`, so a frontend can enable any of them, or none. `github.rs` and `github/review.rs` hold GitHub's: `Gh`, its queries and responses, and the URLs of a pull request's lines and checks. They build only with the `github` feature of `poorgit-hosting`, which is on by default.

`poorgit-hosting` ports lazygit's `hosting_service`. It finds the service by the first domain that the remote's host is, or is a subdomain of: those lazygit knows (`github.com`, `bitbucket.org`, `gitlab.com`, `dev.azure.com`, `try.gitea.io`, `codeberg.org`), then those of `services`. `services` maps a domain in remote URLs, such as an SSH alias, to `provider:webDomain`. If none matches, an SSH remote whose host is one of these domains and a suffix without a dot, such as `github.com-work`, counts as an alias of it. lazygit takes any URL that contains the domain, which a host such as `github.com.evil.com` could abuse. The provider is one of `github`, `bitbucket`, `gitlab`, `azuredevops`, `bitbucketServer`, `gitea` and `codeberg`, and the web domain may have a port. Branch names are escaped as Go's `url.QueryEscape` escapes them, so the URLs match lazygit's.

lazygit logs a malformed `services` entry and goes on without it. poorgit also goes on without it, and names it in the error when no service matches the remote, as the entry may be the one meant for it.

## Stacking

`branches.stackPullRequest` (`s`), in the list only, puts the selected pull request in a GitHub stack. `pull_request::stack_link` in `poorgit-hosting` works out which ones go in it (`StackLink`), following `Forge::builds_on` down from the selected one. That asks GitHub, as the list holds only 50 and may be old by the time a stack is made of it. The list only tells which ones to ask about in the first request (`pull_request::likely_below`), which is then the only one unless the pull requests have changed since or some aren't listed. Each of those takes a request of its own. It ends at one that builds on no other, for a new stack, or at the highest of a stack, to add them to that one. Those above the selected one are left out, as several may build on the same one and a stack has no branches. It refuses one that goes into the branch of a merged pull request, since `m` doesn't warn of that in a stack, and one whose branch below is that of several open pull requests, as it can't tell which is meant. The options bar names the key only where `pull_request::can_stack` expects it to work from the list, without asking GitHub. The key asks either way, and says why if it can't.

GraphQL has no mutations for stacks, so `Gh::link_stack` uses the REST API: `POST stacks`, or `POST stacks/{number}/add`. It takes at least two for a new stack, and refuses with `422` those that don't each go into the branch of the one before. `stack_link` also refuses what `gh stack link` does: a pull request from a fork, or with auto-merge on. GitHub's own words show for any other refusal, such as `409` while something else changes the stack. A `404` for a new stack is that of a server or repository without stacks, or without write access.

## Merging

`branches.mergePullRequest` (`m`) merges the selected pull request. `Gh::merges` first asks GitHub for its state, the branch it goes into, the methods that the repository allows and the message it suggests for each, as all of them can have changed since the list was loaded. It asks for the stack in the same query, as a second one would nearly double the wait for the menu. If the branch (`Merge::base`) isn't the one listed, the list is loaded again too. `App::ask_to_merge` then offers the ways to merge in a menu if there are several. It asks for a yes or no, with the message that GitHub suggests, and `universal.edit` (`e`) opens a box to edit that, which `<esc>` leaves for the question again. There is none to show or edit for a rebase, a merge queue, or a stack of which several merge. The merge is sent as a `ReviewChange`, so it goes one at a time with comments and reviews, and if it fails the box opens again with the error, or an alert shows it if the message wasn't edited.

- **Blocked:** GitHub lets an administrator merge a pull request through its API without the checks and reviews that its branch requires. `Gh::merges` never offers to merge one now, as `gh pr merge` doesn't without `--admin`. It offers auto-merge instead (`Merge::when_ready`), or says why GitHub doesn't allow that. A draft, or one with conflicts or behind its base, is refused, as waiting alone doesn't make it ready.
- **Auto-merge:** `enablePullRequestAutoMerge` takes what `mergePullRequest` does. GitHub refuses it once nothing is left to wait for, and `Gh::merge` then merges at once. `expectedHeadOid` is only checked when it is turned on: GitHub keeps it on for later commits, unless someone without write access pushes them. While it is on, `m` offers only to turn it off (`MergeOffer::TurnOffAutoMerge`).
- **A merge queue:** GitHub ignores the method and message, so `MergeMethod::Queue` stands in for both. One that is ready joins by `enqueuePullRequest`, and another by auto-merge, which a queue allows whatever the repository's setting is.
- **A merged pull request's branch:** where a repository keeps branches once they are merged, or in the moment before GitHub retargets, a pull request may still go into the branch of a merged one, and merging it there brings it no further. The question then says that the branch is that of a merged pull request (`Merge::base_merged`), and a menu always comes first, to offer the branch that one was merged into (`ReviewChange::ChangeBase`), as GitHub would choose. A branch with commits since then, and the default branch, count as in use.
- **New commits:** the merge names the head that the user has loaded, `expectedHeadOid`, so GitHub refuses it if there is a newer one.
- **A stack:** GitHub's mutation refuses a pull request in a stack, so `Gh::merge_stack` uses the REST API's background merge, and asks for its result every second, for up to 5 minutes. GitHub merges the open pull requests below it too, so `Gh::merges` asks for them with their titles, as the list may lack some, and `GitHubStack::merging_with` refuses if any of them can't be merged, with the reason under each. `merge_order` in `popup.rs` lists those that merge and those above, which GitHub leaves open, over the menu's items or the question. It works from the `Merge` that either would do, and shortens the list to what the screen has room for. The API takes one message, so where several merge, GitHub writes them.
- **A stack's auto-merge:** GitHub refuses auto-merge for one in a stack without `includeStack`, which covers those below too. One pull request holds the request, and the others show it only when asked with `includeStack`, which in turn leaves out the auto-merge of a pull request in no stack. So `Gh::reviewable` and `Gh::merges` ask for both. An older GitHub Enterprise Server doesn't know the argument, so `Gh::graphql_of_stacks` asks again without it.
- **A rebase or merge under way:** `m` stays the key for its options.
