---
title: The JSON CLI and the VS Code extension
description: How the JSON CLI serves the core to frontends that aren't written in Rust, and how the VS Code extension draws what it gives.
page_type: concept
weight: 165
---

# The JSON CLI and the VS Code extension

Both are a prototype for [the VS Code extension](https://github.com/garthdw/poorgit/milestone/4). They read pull requests, and write nothing: no comments, viewed marks or reviews yet.

`apps/poorgit-json` is a process for each open repository. It takes the commands of [the bridge](desktop-app.md#the-bridge) over stdin, and sends its events over stdout. It keeps no state of its own. It stops when stdin closes. Logs go to stderr.

## The protocol

Messages are JSON-RPC 2.0, one on each line. The types are in `apps/poorgit-json/src/protocol.rs`, and `extensions/vscode/src/client.ts` restates them by hand, so change both.

`initialize` comes first, with `protocolVersion`, `repository` and `isDark`. It is the only request. Its answer has `renderers`, the names of the diff renderers, and `canOrderFiles`, whether one of them has a `fileOrderCommand`. It fails if the version isn't the CLI's.

All else is a notification, named after a `BridgeCommand` or a `BridgeEvent`. Only those that the extension uses are there:

| Command | Events that tell of it |
| --- | --- |
| `loadPullRequests` | `pullRequestsLoaded`, or `baseRemoteNeeded` if it isn't known which remote they go into |
| `openPullRequest` | `pullRequestReady` with the commits its diff is between, `commitFilesLoaded` and `threadsLoaded`, in any order |
| `loadPullRequestLineCounts`, after `pullRequestReady` | `commitFilesLoaded` again, with how many lines each file adds and deletes |
| `layOutCommitFiles`, `flat` or `ordered` | `commitFilesLoaded` for each pull request open, and again once a renderer gave the order |
| `diffCommit` for a whole diff, `diffCommitFile` for a file's | `rendered`, with some of the rows each time, until `done` |
| `stopDiff` | None |

- `failed` says what couldn't be loaded, a pull request or a diff. It says nothing for what the frontend doesn't wait for, such as the marks on viewed files.
- A whole diff is in the order that the files are laid out in. If that order takes long, it goes by path, and `diffOrderReady` says when to ask for it again.
- A path that isn't UTF-8 is an array of its bytes. Send `path` back as it came, and show `displayPath`.
- A JSON string can have U+2028 in it, so split stdout at `\n` only. Node's `readline` splits there too.
- Git can't ask for a credential, so a fetch that needs one fails.
- The CLI doesn't refresh or fetch by itself, as nothing shows the state of the repository yet.

## The extension

`extensions/vscode` lists the pull requests in a view of its own, under a pull request icon in the activity bar. Its files are in a section that collapses, in dependency order where a renderer gives one, as in the TUI, and by path until it is known. A button switches between the two. A file opens its diff, and the section itself the whole diff, in the same order as the list. Either is a read-only document of its rows, with their colours as decorations and the threads as VS Code's comments. A pull request opens its description, laid out as in the TUI, and **Comments** its remarks and every thread, those no longer on the diff included. Both are Markdown documents in VS Code's own preview, which loads images from where they are, not through GitHub as the TUI does, and doesn't break lines where the source does.

It serves the first folder of a workspace, and does nothing in one that isn't trusted, as a repository's configuration can run commands. An extension can't tell how wide an editor is, so `poorgit.diffColumns` sets how wide diffs are laid out.

`reviews.ts` turns the events into promises for what is loaded, and `extension.ts` draws it. Diffs are rendered one at a time, as opening many ptys at once can fail on macOS. The renderer is the first in `config.yml`, or git's own diff without one. Each document has a slot of its own for its diff until it is closed.

`just run vscode <repository>` builds both and opens a VS Code window with the extension.
