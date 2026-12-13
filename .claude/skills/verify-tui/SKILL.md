---
name: verify-tui
description: Run poorgit in a detached tmux session against a scratch git repo and inspect the real screen. Use after any change to what poorgit draws (panels, diff pane, renderers, themes) before calling it done; passing unit tests is not enough.
---

# Verifying poorgit live

1. Build: `cargo build`.
2. Make a scratch repo in the session's scratchpad (never a real checkout): `git init`, commit a few files, then leave unstaged and staged changes that exercise the change.
3. Start it detached at a fixed size, with the renderer under test on `PATH` and a config directory of its own in the scratchpad, so that the user's config and state don't get in the way. Put a `config.yml` there when the change needs settings, such as `git.diffRenderers`:

   ```sh
   tmux new-session -d -s poorgit-verify -x 160 -y 45 -c <scratch repo> <absolute path to target/debug/poorgit> --use-config-dir <absolute path to scratch config dir>
   ```

4. Drive it with `tmux send-keys -t poorgit-verify <keys>`, then wait for the screen to settle before capturing, polling rather than sleeping a fixed time.
5. Capture with colours: `tmux capture-pane -p -e -t poorgit-verify`. Check the layout, the colours (escape codes) and the diff pane's rows. Repeat for each renderer the change touches (git's raw diff, delta, difftastic, semdiff) and both the focused and unfocused main view.
6. `tmux kill-session -t poorgit-verify`.

Say plainly in your report what you could not verify live, such as a renderer that isn't installed.
