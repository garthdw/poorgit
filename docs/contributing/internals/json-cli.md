---
title: The JSON CLI and the VS Code extension
description: How the JSON CLI serves the core to frontends that aren't written in Rust, and how the VS Code extension draws what it gives.
page_type: concept
weight: 165
---

# The JSON CLI and the VS Code extension

Both are a prototype for [the VS Code extension](https://github.com/garthdw/poorgit/milestone/4). They read pull requests, and write nothing: no comments, viewed marks or reviews yet.

`apps/poorgit-json` is a process for each open repository. It takes requests over stdin, sends them to a [session](core.md) as commands, and answers over stdout from the events. It stops when stdin closes. Logs go to stderr.

## The protocol

Messages are JSON-RPC 2.0, one on each line. The types are in `apps/poorgit-json/src/protocol.rs`, and `extensions/vscode/src/client.ts` restates them by hand, so change both.

| Method | Parameters | Result |
| --- | --- | --- |
| `initialize` | `protocolVersion`, `repository`, `isDark` | `protocolVersion`. Comes first, and fails if the version isn't the CLI's. |
| `pullRequests` | None | The open pull requests |
| `openPullRequest` | `number`, of one listed | Its files, threads and remarks, and how many lines it adds and deletes |
| `diff` | `pullRequest`, of one opened, `path` and `columns` | The rows of the file's diff in runs of one style, and the rows that each thread is on |

- A JSON string can have U+2028 in it, so split stdout at `\n` only. Node's `readline` splits there too.
- Diffs are rendered one at a time, and answered whole. Opening many ptys at once can fail on macOS.
- The renderer is the first in `config.yml`, or git's own diff without one.
- Git can't ask for a credential, so a fetch that needs one fails.
- A path that isn't UTF-8 has its other bytes replaced.

## The extension

`extensions/vscode` lists the pull requests in a view of its own, under a pull request icon in the activity bar. A file opens as a read-only document of the diff's rows, with their colours as decorations and the threads as VS Code's comments. A pull request opens its description, laid out as in the TUI, and **Comments** its remarks and every thread, those no longer on the diff included. Both are Markdown documents in VS Code's own preview, which loads images from where they are, not through GitHub as the TUI does, and doesn't break lines where the source does.

It serves the first folder of a workspace, and does nothing in one that isn't trusted, as a repository's configuration can run commands. An extension can't tell how wide an editor is, so `poorgit.diffColumns` sets how wide diffs are laid out.

`just run vscode <repository>` builds both and opens a VS Code window with the extension.
