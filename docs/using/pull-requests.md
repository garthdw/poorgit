---
title: Pull requests
description: See your branches' GitHub pull requests, open them, create new ones, and review the open ones.
page_type: guide
weight: 50
---

# Pull requests

## Create a pull request

Press `o` on a pushed branch to open the page that creates its pull request. Press `O` to choose the branch that it goes into, and `<ctrl+y>` to copy the page's URL.

This works with GitHub, GitLab, Bitbucket, Azure DevOps, Gitea and Codeberg. An SSH alias that adds a suffix to the domain, such as `github.com-work`, works too. For a host on your own domain, or any other alias, add it to `services`:

```yaml
services:
  git.example.com: gitlab:git.example.com
```

The value is the provider and the address of its website. The providers are `github`, `gitlab`, `bitbucket`, `bitbucketServer`, `azuredevops`, `gitea` and `codeberg`.

## See your pull requests

With the [GitHub CLI](https://cli.github.com) logged in, a mark beside each branch shows its pull request. For an open one, the mark shows its checks:

| Mark | Checks |
|------|--------|
| `✓` | All passed. |
| `●` | Some are running, or there are none. |
| `✗`, `!` | One failed, or couldn't run. |
| `○` | One hasn't reported yet. |

Select the branch to see the title and number above its log.

If nothing shows, run `gh auth status`. The [command log](command-log.md) holds the error when a fetch fails.

## Open a pull request

Press `G` on a branch to open its pull request in your browser. In the commits panel, `G` opens that of the current branch.

In the diff of a pushed commit, `G` opens the pull request at the selected line.

## Review a pull request

### Find it

With the GitHub CLI logged in, the **Pull requests** tab lists the repository's 50 most recently updated open pull requests. Press `3` to focus the branches panel, then `[` to switch to the tab.

Select a pull request to see its description, and the branch it goes into, such as `my-fix → main`. For one in a stack, the next line gives its position there and the branch that the stack goes into. Its commits are listed under the description, the newest first. Press `<enter>` to open its files, and `<esc>` to go back. poorgit fetches its commits the first time, without checking them out or adding a branch.

poorgit formats descriptions and comments as GitHub does. Click a link to open it. Ghostty and kitty also show images, but not inside tmux, Zellij or screen. Other terminals show an image's description, as do SVG images in any terminal. Click an image or its description to open it in the browser.

A video attached to a description or comment shows as `[video]`. Click it to download it and play it in your default video player, or the command that `os.open` sets. If it can't be downloaded, it opens in the browser. poorgit deletes the download when you quit or switch repository.

In the list, the main panel has tabs for the description, the whole diff and the comments. Press `0` to focus it, then `]` or `[` to switch between them. The diff is the one that GitHub shows. The description and the top right of the diff count the lines that the pull request adds and deletes, such as `+12 -3`. The count leaves out [generated files](commits.md#generated-files) while they are hidden.

The marks are those of [your branches' pull requests](#see-your-pull-requests). A pull request that has conflicts with the branch it goes into says `conflicts` in red before its title. After a push or a merge, GitHub needs a few seconds to find them. Select the pull request to see which files conflict: its description names them, and its list of files says `conflicts` after each one. One set to [merge when it is ready](#merge-it-when-it-is-ready) says `auto-merge` before its title.

The list groups pull requests that build on each other:

```text
┌✓ #7 Add parser
│✓ #8 Use parser
└✓ #9 Remove old parser
 ↳✓ #10 on #7 Tidy up
✓ #11 Fix crash
↳✓ #12 Test the crash
```

- **A line joins a GitHub [stack](https://docs.github.com/en/pull-requests/get-started/about-stacked-prs)**, from the lowest pull request to the highest. When you merge one, the open ones above it in the list merge too, all into the branch that the stack goes into.
- **`↳` marks a pull request based on another's branch** that isn't in a stack with it. It merges alone, into that branch, unless you [stack them](#stack-it-with-others). Where the rest of a stack comes between the two, it names the other one, such as `on #7`.

Review either from its first row down. The list shows neither mark while you filter it.

When you start poorgit again, the tab shows the list as you last saw it until GitHub answers. While you are in the list, it loads again after each [background fetch](../configuration.md#refreshing-and-fetching), once a minute by default. It also does when you go back to it from a pull request. Press `R` to load it at once, or `/` to filter it by title, author or number.

### Choose the repository

If you have several remotes, such as your fork and the original, the list shows the pull requests into one of them. That is the one you chose here or with `gh repo set-default`, or else the remote called `upstream`. poorgit asks if it can't tell. To change it, press `b` in the list and select the remote. The marks beside your branches change with it.

### Go through its files

The files show in place of the list, each with its diff in the main panel. Select a directory for the diff of all its files, or `/` for the whole diff.

Mark each file as viewed once you have read it. These are the marks of the **Viewed** checkbox on GitHub, so those you make on either show on both. The title counts them, such as `7 of 25 viewed`. poorgit sends marks to GitHub a few at a time, and the bottom line says "Saving viewed files" until they are saved. If you quit before that, poorgit shows what it is finishing on a plain line while it sends them, then clears the line.

| Mark | File |
|------|------|
| `✓`, dimmed | You have viewed it. |
| `●` | You viewed it, but commits since have changed it. |
| None | You have yet to view it. |

A directory has the mark `✓` once you have viewed all its files, and `●` if any of them changed since.

| Key | Action |
|-----|--------|
| `<space>` | Mark the selected files as viewed, and go to the next file to view. If you have viewed them all, take the marks off. |
| `u` | Go to the next file to view, including those that changed since. Generated files come last. |
| `<ctrl+g>` | Show the changes to [generated files](commits.md#generated-files), or hide them again. |
| `<enter>` | Focus the file's diff, or collapse or expand the directory. |
| `v` | Select a range of files. |
| `` ` `` | Switch between a tree, a flat list and, with a `fileOrderCommand`, dependency order. |
| `/` | Filter the files. |

With the files open, the count at the top right is of the selected file or directory. poorgit goes on reading the diff in the background, so the scrollbar soon shows how long it is.

In a file's diff, press `<space>` once you have read it. poorgit marks it as viewed and opens the next file to view, so you can go through them all without leaving the diff. In the diff of a directory, it marks the file that the selection is in. Press `<space>` in the diff of a file you have viewed to take the mark off.

Hold `<space>` to go through several files. It only adds marks, or only takes them off, until you release it. Wait a moment before you press it again to do the other.

Press `R` to load the marks and any new commits. poorgit doesn't mark files while the pull request has commits that you haven't loaded, as you would mark changes you haven't seen.

With [semdiff](../semdiff.md) and its `fileOrderCommand`, the files open in dependency order: the code that the rest of the pull request builds on comes first, then what uses it, then the tests. They are in path order until semdiff has read the code. Press `` ` `` for the tree, and twice for a flat list in path order. poorgit opens the next pull request or commit in the view you chose last. The diff of the whole pull request is in dependency order too, unless you chose another view. The diff of a directory is always in path order.

### Go through its commits

While the files are open, the commits panel lists the pull request's commits instead of your branch's, and its title gives the number, such as `Commits (#7)`. Press `4` to focus it. Select a commit for its diff, or press `<enter>` for its files.

You can copy, check out or branch from these commits, but not reword, squash or move them. Comments and viewed marks are only for the diff of the pull request, so press `3` to go back to its files.

To see your branch's commits again, press `<esc>` in either panel, which closes the pull request.

### See only what changed since

When new commits arrive after you have reviewed a pull request, press `W` to choose which changes to show:

| Key | Changes |
|-----|---------|
| `a` | All of them. |
| `r` | Those since your last review, if there are commits after it. |
| `1` to `9` | Those of the last commits, such as `2` for the last two. Select a menu item for more. |

The files list then holds only the files with such changes, and the commits panel only the commits after the earlier one. If a rebase replaced that one, the panel lists them all. The titles say which changes they are, such as `#7 since 1945cf7e`. Changes that a rebase or a merge of the base branch brought or took away are left out, which needs git 2.40 or later. A file where they conflict with the pull request's may still show some.

To comment on a deleted line, show all changes first.

### Comment on it

In the diff, select some lines, a change unit or an entity, then press `t`. Type the comment, and press `<cmd+enter>` or `<ctrl+s>` to send it. `<enter>` starts a new line.

A comment on a change unit or entity goes on its new lines. If it only deletes lines, the comment goes on those. Select a file's header to comment on the whole file.

Comments go into your pending review, which only you can see. The list shows how many comments are pending. If you close the box with `<esc>`, the text is there when you press `t` in the same place. If GitHub refuses the comment, the box opens again with the reason.

GitHub only takes comments on changed lines and the 3 lines around them. If the pull request has new commits, press `R` to see them before you comment.

### Send a comment to an agent

To give what you typed to a [coding agent](agents.md) instead of your review, press `<ctrl+t>` in the box and pick an agent. Nothing goes to GitHub. The agent gets the pull request's number and branch, the lines, and the selected part of the diff.

To have an agent deal with somebody's comment, press `t` on that comment, then `<ctrl+t>`. The agent gets the comment with its replies. Type something first to add your own instructions, or leave the box empty.

### Read, answer and delete comments in the diff

A mark beside the diff shows each comment: `●` on the line that it ends on, which is where GitHub shows it, and `│` on the lines above. The colour shows its state:

| Colour | Comment |
|--------|---------|
| Yellow | Pending, so only you can see it, or with a pending reply. |
| Blue | Submitted, and not resolved. |
| Grey | Resolved. |

To read the comments, press `<enter>` in the diff. It starts with the one at the selection, or the next one below it, and `<left>` and `<right>` go through all of those in the diff. Each shows who wrote it and how long ago, with the replies below it. poorgit highlights the lines that the comment is on. A resolved comment has a grey border.

| Key | Action |
|-----|--------|
| `j`, `k` | Scroll. |
| `,`, `.` | Scroll by a page. |
| `<left>`, `<right>` | Show the previous or next comment. |
| `t` | Reply. The comment stays above the box, from its latest reply if there is no room for all of it. |
| `<esc>` | Close. |

Your reply goes into your pending review, as a new comment does, so others see it once you submit that.

To delete a pending comment or reply, select a line that it is on and press `d`. poorgit shows the comment and asks first.

The diff has no marks for comments on lines that have changed since. The comments tab lists those too.

### See all the comments

The **Comments** tab lists everything said on the pull request: first the general comments and reviews, then the comments on lines, each under its code. It shows the newest 100 of each.

| Key | Action |
|-----|--------|
| `j`, `k` | Select the next or previous comment. |
| `J`, `K` | Scroll. |
| `<enter>` | Go to the comment's lines in the diff, unless they have changed since. For one on deleted lines, show all changes first. |
| `t` | Reply to a comment on lines. |
| `d` | Delete your pending comment. |

To answer a general comment, press `G` to open the pull request on GitHub.

### Submit the review

Press `S`, in the list or in the diff, and choose how to submit your pending review:

| Key | Verdict |
|-----|---------|
| `c` | Comment, without approving or asking for changes. |
| `a` | Approve. |
| `r` | Request changes. |

Then type a summary. You can leave it empty, unless you request changes or have no pending comments. GitHub doesn't let you approve your own pull request, or request changes to it.

### Stack it with others

If pull requests build on each other but aren't in a GitHub [stack](https://docs.github.com/en/pull-requests/get-started/about-stacked-prs), you can put them in one, so that they merge together. In the list, select the highest one to stack and press `s`. poorgit checks with GitHub what each builds on, shows the stack from the lowest up, and asks you to confirm:

```text
Stack 2 pull requests into main

1. #11 Fix crash
2. #12 Test the crash  ← selected

Merging one will also merge those that it builds on.
```

If the pull request builds on the highest one of a stack, `s` adds it to that stack, with any between the two. It leaves out those that build on the selected one.

GitHub can't stack a pull request from a fork, or one set to [merge when it is ready](#merge-it-when-it-is-ready). A new one can only go on top of a stack. If the lowest one goes into the branch of a merged pull request, change its base first: `m` offers to. If `s` can't stack the selected pull request, poorgit tells you why.

To take a stack apart, press `G` to open the pull request on GitHub.

### Merge it

Press `m`, in the list or in the diff. poorgit asks GitHub whether the pull request can be merged, and tells you why if it can't, such as conflicts. If it still waits for checks or reviews that the branch requires, you can [merge it when it is ready](#merge-it-when-it-is-ready).

If the repository allows several ways to merge, choose one:

| Key | Merge |
|-----|-------|
| `m` | Create a merge commit. |
| `s` | Squash the commits into one. |
| `r` | Rebase the commits onto the branch, without a merge commit. |

poorgit then shows the commit's message, as GitHub suggests it. The title shows the checks if they haven't all passed. Press `<enter>` to merge with that message, or `<esc>` to close the box without merging.

To change the message first, press `e`. The first line is the summary, and the rest is the description. Then press `<cmd+enter>` or `<ctrl+s>` to merge with your message. To go back to the suggested message, press `<esc>`. poorgit keeps your text for the next time that you press `e`.

A pull request in a [stack](https://docs.github.com/en/pull-requests/get-started/about-stacked-prs) merges together with the open ones that it builds on, into the branch that the stack goes into. poorgit lists them in the order that they merge, with the selected one in bold, and asks you to confirm. GitHub writes the messages of their commits:

```text
Squash 3 pull requests into main

1. #7 Add parser
2. #8 Use parser
3. #9 Remove old parser  ← selected

Stays open: #13 Document the parser
```

If GitHub can't merge one of them, poorgit shows the reason under it in the same list.

A pull request that is only based on another's branch merges into that branch, and not the default one. The title says so, such as `Merge #12 into fix-crash (the branch of #11)`. To get it into the default branch, merge the other one first.

GitHub then moves it to the default branch, but only once the other one's branch is deleted. If the repository keeps the branch, the title says `(the branch of #11, already merged)`. Press `b` there to change the pull request's base to the branch that #11 merged into. Then press `m` again to merge it.

poorgit only merges the commits that you have loaded. If there are newer ones, press `R` to see them first. Whether the pull request's branch is deleted afterwards is up to the repository's settings on GitHub.

If the branch has a [merge queue](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/merging-a-pull-request-with-a-merge-queue), `m` offers to add the pull request to it. The queue chooses how to merge and writes the commit's message.

### Merge it when it is ready

Press `m` on a pull request that still waits for required checks or reviews. The title of the menu or box then ends in `when ready`. Choose how to merge as above, and GitHub merges the pull request once it has them all. This is GitHub's auto-merge.

- **Commits pushed later** merge too, even if you haven't seen them. GitHub turns auto-merge off only if someone without write access pushes them.
- **In a stack**, auto-merge covers the open pull requests below too. They merge together, once all of them are ready.
- **Where it isn't offered**, poorgit says why. The repository must allow auto-merge in its settings on GitHub, unless the branch has a merge queue, and you need write access.

Press `m` again to turn auto-merge off. In a stack, that turns it off for all the pull requests that it covers, which poorgit names first.
