---
title: Claude Code sessions
description: How poorgit-claude sends messages to running Claude Code sessions.
page_type: concept
weight: 150
---

# Claude Code sessions

`poorgit-claude` sends a message to a Claude Code session that is already running, without starting a model. `poorgit-agents` uses it for [comments on a diff](agents.md). To try it alone, list the sessions, then send one a message:

```sh
claude agents --json
cargo run -p poorgit-agents --example claude-send -- PID 'a message'
```

Claude Code doesn't document the protocol, and any release may change it. This page describes what version 2.1.346 does on macOS.

## Finding a session

Each session registers itself in `~/.claude/sessions`, or in `sessions` under `$CLAUDE_CONFIG_DIR`:

| File | Holds |
| --- | --- |
| `<pid>.json` | The session's name, directory, status, `peerProtocol` and `messagingSocketPath`. |
| `<pid>.<hash>.key` | The `peerToken` that its inbox asks for. The hash is the SHA-256 of the socket's path. |

Both files have the `procStart` of their process. `send` refuses a key whose `procStart` differs, because it belongs to an earlier process with the same ID. It also refuses any `peerProtocol` other than 1.

## Sending a message

`poorgit-claude` writes the message, and leaves how it gets to the inbox to a `Transport`. `poorgit-agents` gives it one that uses `poorgit_platform::socket`.

The inbox is a Unix socket that takes one JSON object per line. The first authenticates, and the second is the message:

```json
{"type":"auth","token":"<peerToken>"}
{"type":"user","msgV":1,"msg_id":"<uuid>","message":{"role":"user","content":"<cross-session-message from-name=\"poorgit\">\nthe text\n</cross-session-message>"},"priority":"next"}
```

The `cross-session-message` tag tells Claude that the text is from another program, and not typed by its user. Claude then won't take the message as approval for a permission prompt. Keep the tag, even for text that the user wrote in poorgit.

Claude Code also sends its own socket as `from`, for replies, and its permission mode as `from-mode`. poorgit has neither, so it leaves them out.

## Limits

A successful `send` means that the message was written to the socket. The session may still hold it for approval, or drop it, and reports that only to a sender with an inbox.
