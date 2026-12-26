---
title: The JSON CLI and the VS Code extension
description: How the JSON CLI serves the core to frontends that aren't written in Rust, and how the VS Code extension draws what it gives.
page_type: concept
weight: 165
---

# The JSON CLI and the VS Code extension

Both are a prototype for [the VS Code extension](https://github.com/garthdw/poorgit/milestone/4). They read pull requests and mark their files as viewed. They can review and merge pull requests, and put them in a stack.

`apps/poorgit-json` is a process for each open repository. It takes the commands of [the bridge](desktop-app.md#the-bridge) over stdin, and sends its events over stdout. It keeps no state of its own. It stops when stdin closes, once [the marks on viewed files](pull-requests.md#a-pull-requests-files) that it holds back are sent. Logs go to stderr.

## The protocol

Messages are JSON-RPC 2.0, one on each line. The types are in `apps/poorgit-json/src/protocol.rs`. The extension's, in `extensions/vscode/src/protocol.ts`, are [written from them](../testing.md#update-what-is-written-from-the-code) with [ts-rs](https://github.com/Aleph-Alpha/ts-rs). A field that isn't always sent needs `ts(optional)`, or `serde(default)` if it is a `bool`, or TypeScript is told that it is always there.

`initialize` comes first, with `protocolVersion`, `repository` and `isDark`. It is the only request. Its answer has `renderers`, the names of the diff renderers, and `canOrderFiles`, whether one of them has a `fileOrderCommand`. It fails if the version isn't the CLI's.

All else is a notification, named after a `BridgeCommand` or a `BridgeEvent`. Only those that the extension uses are there:

| Command | Events that tell of it |
| --- | --- |
| `loadPullRequests` | `pullRequestsLoaded`, or `baseRemoteNeeded` if it isn't known which remote they go into |
| `setBaseRemote`, one of those that `baseRemoteNeeded` gave | `pullRequestsLoaded` |
| `answerCredential`, once `credentialRequested` asks | None |
| `openPullRequest` | `pullRequestReady` with the commits its diff is between, `commitFilesLoaded` and `threadsLoaded`, in any order, and if it conflicts, `commitFilesLoaded` again with the files that do |
| `loadPullRequestLineCounts`, after `pullRequestReady` | `commitFilesLoaded` again, with how many lines each file adds and deletes |
| `layOutCommitFiles`, `flat` or `ordered` | `commitFilesLoaded` for each pull request open, and again once a renderer gave the order |
| `diffCommit` for a whole diff, `diffCommitFile` for a file's | `rendered`, with some of the rows each time, until `done` |
| `stopDiff` | None |
| `showChangesSince` a commit, or all changes | `pullRequestReady` and `commitFilesLoaded` again, for only those changes |
| `markViewed` | `commitFilesLoaded` with the mark, `viewedMarksChanged` as it is sent and once it is, and with `goesOn`, `nextToView` |
| `findNextToView` | `nextToView`, with no path once the user has viewed every file |
| `loadStackLink`, `loadMerges` | `changesOffered`, worded for the user to choose from and confirm |
| `makeChange`, by its place in what `changesOffered` gave | `reviewChanged`, then `pullRequestsLoaded` |
| `commentInReview` on rows of the diff in a slot, `replyToThread`, `deleteReviewComment`, `submitReview` | `reviewChanged`, then `threadsLoaded` and `pullRequestsLoaded` |
| `findAgents` | `agentsFound` |
| `sendToAgent`, with rows of the diff in a slot or a thread | `sentToAgent` |

- `failed` says what couldn't be loaded or done: a pull request, a diff, what to offer for a pull request, or choosing changes, marking a file and finding the next. It has no `of` for what the frontend doesn't wait for. A mark that GitHub refuses later is a `failure` in `viewedMarksChanged` instead.
- `pullRequestReady` has the `choices` that `showChangesSince` takes: all changes, those since the user's last review, and those of the last commits. If it can't be found [where the ones chosen start](pull-requests.md#changes-since), `failed` says why and all changes are shown.
- `pullRequestsLoaded` comes again by itself, a few times at most, while GitHub hasn't said which pull requests conflict. If the commits of one that is open changed, all that `openPullRequest` tells of comes again too.
- `threadsLoaded` has the `rows` that the threads are now on, for each diff that is shown. `rendered` has those of its own diff.
- A row of a diff has `path` where it isn't of the same file as the row before it in the message.
- A whole diff is in the order that the files are laid out in. If that order takes long, it goes by path, and `diffOrderReady` says when to ask for it again.
- A path that isn't UTF-8 is an array of its bytes. Send `path` back as it came, and show `displayPath`.
- A JSON string can have U+2028 in it, so split stdout at `\n` only. Node's `readline` splits there too.
- `credentialRequested` comes when a fetch needs a password or the like. Git waits for `answerCredential`, and fails if the answer is empty.
- The CLI doesn't refresh or fetch by itself, as nothing shows the state of the repository yet.

## The extension

`extensions/vscode` lists the pull requests in a view of its own, under a pull request icon in the activity bar. Its files are in a section that collapses, in dependency order where a renderer gives one, as in the TUI, and by path until it is known. A button switches between the two. A file opens its diff, and the section itself the whole diff, in the same order as the list. Either is a read-only document of its rows, with their colours as decorations and the threads as VS Code's comments. Diffs have a language of their own, `poorgit-diff`, so that VS Code doesn't mark brackets, indentation and whitespace in them. A pull request opens its description, laid out as in the TUI, and **Comments** its remarks and every thread, those no longer on the diff included. Both are Markdown documents in VS Code's own preview, which loads images from where they are, not through GitHub as the TUI does, and doesn't break lines where the source does.

The list has the pull requests in the TUI's order, with the same marks for those in a [stack](../../using/pull-requests.md#find-it) and those based on another's branch. The core places them. It marks each pull request with the state of its checks, and says if it conflicts, or if auto-merge is on. The description names the files that conflict, and the list of files marks them. All of it follows what the CLI finds out later, and a diff that is open is read again once its pull request has new commits.

A file's checkbox marks it as viewed. In a diff, `<space>` and `u` do as in the TUI, and so do the buttons in the editor's title: in the whole diff they are for the file that the cursor is in, and go to the next one there. The files are a list without directories, so there are no marks for those.

**Stack with Those It Builds On...**, in a pull request's menu or the command palette, does as `s` in the TUI. **Merge...**, there or `m` in a diff, does as `m` in the TUI, for a stack and for auto-merge too. The core words the questions and says what was done, so neither is in TypeScript.

In a diff, the `+` beside a line or `t` opens a comment box, on several lines if they are selected. **Add to Review** puts the comment, or a reply to a thread, in the user's pending review. **Send to Agent...** gives it to a [coding agent](agents.md) instead, with the thread's comments. That button in a thread's title gives only those. VS Code empties a comment box unless the command of its button fails, so a comment that is refused fails its command. `threads.ts` keeps the threads that were there when others come, as VS Code would lose a reply being written in one.

**Submit Review...**, in a pull request's menu or `S` in a diff, does as `S` in the TUI. The summary is for the commits that were shown when the user chose the verdict, so it isn't sent once there are others. When GitHub has new commits, a message says that the diffs now show them.

VS Code has no box for text of several lines outside the diff, so `messages.ts` opens the message of a merge commit, or the summary of a review, in an editor. A line above the text says what is done with it, and that line, the check mark in the title or `<cmd+enter>` does it. The editor closes once that succeeds, and otherwise stays open with the text.

The clock beside **Files**, or `W` in a diff, chooses which changes to show, as in the TUI. A refresh loads new commits, and keeps that choice.

The extension asks which remote pull requests go into where that isn't clear, and for the credentials that a fetch needs. Without `gh`, or logged out, the list says how to log in.

It serves the first folder of a workspace, and does nothing in one that isn't trusted, as a repository's configuration can run commands. An extension can't tell how wide an editor is, so `poorgit.diffColumns` sets how wide diffs are laid out.

`reviews.ts` turns the events into promises for what is loaded, and `extension.ts` draws it. Diffs are rendered one at a time, as opening many ptys at once can fail on macOS. The renderer is the first in `config.yml`, or git's own diff without one. Each document has a slot of its own for its diff until it is closed.

A refresh starts `poorgit-json` again. The new process waits for the old one to stop, or it would read the viewed files before the last marks on them are sent. One that hasn't stopped after 15 seconds is killed.

If `poorgit-json` stops by itself, the extension refreshes, which loses only the marks that weren't sent. If it stops again within a minute, an error offers to restart it instead. One that can't start says so in the list, and starts on the next refresh.

`just run vscode <repository>` builds both and opens a VS Code window with the extension. [`just check vscode`](../testing.md#test-the-vs-code-extension) tests it in one.
