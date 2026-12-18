---
title: Porting from lazygit
description: How to find what lazygit does, and bring its behaviour over.
page_type: guide
weight: 20
---

# Porting from lazygit

The [garthdw fork of lazygit](https://github.com/garthdw/lazygit) is the reference for what poorgit does. Port behaviour, not structure: read what lazygit does and why, then write it the way the crate it lands in wants ([architecture.md](architecture.md)).

## Setting up

The scripts and commands here find a checkout of the fork through `$LAZYGIT`. Give it the original as `upstream`, to tell what the fork adds:

```sh
git clone https://github.com/garthdw/lazygit && cd lazygit
git remote add upstream https://github.com/jesseduffield/lazygit && git fetch upstream
export LAZYGIT="$PWD"
```

## Where to look

| What | In lazygit |
| --- | --- |
| Git invocations | `pkg/commands/git_commands/` (one file per area), loaders in `pkg/commands/git_commands/*_loader.go` |
| Patch building | `pkg/commands/patch/` |
| Panels | `pkg/gui/context/` |
| Keys and actions | `pkg/gui/controllers/`, shared logic in `pkg/gui/controllers/helpers/` |
| Diff rows and OSC 1717 | `pkg/gui/controllers/helpers/diff_line_*.go`, `pkg/gocui/escape.go`, `pkg/gocui/view.go` |
| Diff renderers | `pkg/config/` (config and manager), `pkg/gui/main_view_render.go`, `pkg/commands/git_commands/diff.go` |
| Streaming output | `pkg/tasks/tasks.go` |
| Interactive rebase | `pkg/app/daemon/` (lazygit as its own `GIT_SEQUENCE_EDITOR`), `pkg/commands/git_commands/rebase.go` |
| Filtering and searching | `pkg/gui/controllers/helpers/search_helper.go`, `pkg/utils/search.go`, `pkg/gocui/view.go` |
| Config docs | `docs-master/Config.md`, `docs-master/Custom_DiffRenderers.md` |

The integration tests in `pkg/integration/tests/<area>/` are the best specification: each drives the real app through keypresses and asserts on the screen. Port the ones covering a feature as poorgit tests.

To see what the fork adds over lazygit: `git -C "$LAZYGIT" log --oneline --no-merges upstream/master..main`.

## Settings

When you implement a feature, add its settings to `poorgit-config` (its keys to `poorgit-ui`'s `keybindings.rs`) and to [Configuration](../configuration.md), with the names and defaults of lazygit's `pkg/config/user_config.go`. Its doc comment becomes its description in the config schema, so [write the schema again](testing.md#update-the-keybindings-page-and-the-config-schema). Don't add a setting ahead of its feature.

`scripts/lazygit-settings.sh` writes the list of lazygit's settings, which poorgit skips without a notice. `scripts/lazygit-icons.sh` writes its file icons. Run both after you update the fork.

## Not ported

- gocui, and the terminal quirks it works around (Windows ConPTY).
- Go templates; templates are minijinja.
- git-flow, and translations until there is a reason.
