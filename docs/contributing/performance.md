---
title: Performance
description: The benchmarks, their budgets, and what profiles found.
page_type: concept
weight: 50
---

# Performance

poorgit's speed is tracked by benchmarks on a large repository, each with a budget, and
improved from profiles rather than guesses.

## Benchmarks and budgets

```sh
LAZYGIT=<checkout> scripts/bench.sh <repository>    # the repository only the first time
```

`scripts/bench-repo.sh` makes the repository measured, `target/bench-repo`: a `git clone --local`
copy of a large one. The budgets are for [zed](https://github.com/zed-industries/zed) (40k commits), with the source's 1,064 remote-tracking
branches fetched in as a busy repository has, its 1,446 tags, unstaged changes to a hundred text
files, one of them large, untracked files, and local branches: some level with the remote's, others
tracking its main branch and thousands of commits behind it. Delete it to make it again.

`scripts/bench.sh` then runs:

| Benchmark | Crate | What it measures |
| --- | --- | --- |
| `refresh/*` | `poorgit-git` | Each read a refresh makes, and `refresh/snapshot`: all of them, the status beside the rest, as the core's `read_snapshot` does every `refresher.refreshInterval`. The commits are already decoded, as in every refresh but the first |
| `render/large_diff` | `poorgit-renderer` | Rendering the diff of twenty commits through the pty and libghostty to its last row, as reading to the bottom of a diff does |
| `graph/*` | `poorgit-graph` | The pipes of the commit graph of every commit, which a refresh works out, and drawing the rows a frame shows at the bottom of them |
| `stage/line` | `poorgit-ui` | Staging one line of the largest changed file: its diff, the patch, and `git apply --cached` |
| `startup/first_frame` | | From starting until the files panel shows, in tmux (`scripts/first-frame.sh`), timed by hyperfine against the lazygit fork |

and fails if a mean is over its budget in `scripts/bench-budgets.txt`. The budgets are a little
over what each takes on a MacBook with a 15-core M5 Pro; raise one only with the reason in the commit.
criterion compares each run with the last, so run it before and after a change on one machine.

### Results

Means in December 2026, at `0aa2aca` on the same MacBook with nothing else compiling. Two runs in a row
agreed within 5%:

| Benchmark | Mean | Budget |
| --- | --- | --- |
| `refresh/snapshot` | 23 ms | 25 ms |
| `refresh/status`, its slowest read | 14 ms | 20 ms |
| `render/large_diff` | 60 ms | 100 ms |
| `graph/pipes` | 4.8 ms | 8 ms |
| `graph/deep_rows` | 0.002 ms | 0.1 ms |
| `stage/line` | 57 ms | 100 ms |
| `startup/first_frame` | 56 ms | 70 ms |

The lazygit fork, at `fa3f63771`, takes 135 ms to its first files. To measure again, build the
benchmarks first, stop other builds, and run the script twice: a run takes about three minutes.

## gix rather than git2

Measured in December 2026 on the bench repository: gix 0.91, git2 0.21 (libgit2 1.9.7), grit-lib
0.5.33 and git 2.54, each doing the same reads and checked to give the same answers. Medians in
milliseconds, with the repository opened for each read, as poorgit reads:

| | git CLI | gix | git2 | grit | gix, one open repository |
| --- | --- | --- | --- | --- | --- |
| status | 27 | 20 | 29 | 34 | 15 |
| refs | 21 | 4.4 | 11.5 | 16.5 | 1.4 |
| newest 300 commits | 10 | 3.5 | 205 | 15 | 2.2 (0.24 with a 64 MB object cache) |
| 20 merge bases | 156 | 5.7 | 124 | 48 | 3.8 |
| hunks of 200 commits | 283 | 500 | 740 | 547 | 497 |
| stage one hunk | 66 | 12 | 51 | | |

libgit2 walks the worktree on one thread, and sorts the whole history before yielding a commit.
libgit2 2.0's release candidate is no faster, but reads reftable and SHA-256 repositories.

- **Hunks:** with context, gix and git2 both place every hunk where git does, in each of the 23,000
  files compared. At `--unified=0` git itself places some elsewhere, so compare with context.
- **Staging through gix** would have to run the filters git does, such as `core.autocrlf`, or stage
  the wrong content. The CLI stays until that is worth it.
- **Writing the index:** gix drops or cuts down the untracked cache, and drops the fsmonitor and
  resolve-undo data and version 4's compression. With an untracked cache, that made the user's next
  `git status` take 34 ms rather than 17 ms, so poorgit doesn't write such an index. A split one
  it does write whole, since gix doesn't say that it was split; that cost nothing measurable.
- **macOS's `/usr/bin/git`** finds the real git on each call: 7.2 ms for `git --version`, to the
  real git's 3.5 ms. poorgit and its tests run Homebrew's instead, or find the real one once
  (`GitProgram::find`). Apple's also sets `SDKROOT`, `CPATH`, `LIBRARY_PATH` and `MANPATH`, which the
  hooks of commands run from poorgit therefore don't get.

## Profiling

Profile before guessing at a hot spot. Build with symbols and record with samply:

```sh
cargo build --profile profiling
samply record target/profiling/poorgit                     # the app; drive it, then quit
cargo bench --profile profiling --no-run -p poorgit-git --bench refresh   # prints the bench binary
POORGIT_BENCH_REPO=target/bench-repo samply record <bench binary> --bench refresh/tags --profile-time 10
```

samply opens the Firefox Profiler; its timeline shows threads and serial phases that a flame graph
sums away. Measure in the bench repository, never in a real checkout.

## What profiles found

Before these fixes, a whole refresh on the bench repository took 159 ms and startup to the first
files 171 ms. The times below are from when each was fixed; [Results](#results) has the current ones.

- Status took half a refresh, waited on by the reads of refs, commits, branches and tags that
  don't need it. It runs beside them on a repository of its own (36 ms, now 19 ms).
- The commits panel built every commit's line, graph and author colour from the first commit
  down to the bottom of the view, and kept one screenful: 25 ms a frame at the bottom of 40k
  commits. Each frame now builds only the rows shown, and the refresh works out the graph's
  pipes once, off the UI thread. A frame at the bottom costs what one at the top does (0.01 ms).
  What the pipes cost a refresh grows with the branches side by side: 5 ms and 4 MB for zed's 40k
  commits, 28 ms and 18 MB for brew's 53k. A frame is drawn only when something changed, rather
  than for every event, such as each move of the pointer.
- Every update of a log searched all its rows for a diffstat, which only `git show` and `git
  stash show` print: 4.7 ms on the UI thread per update at 20k rows.
- Peeling a lightweight tag with gix's `peel_to_kind(Tag)` fails, and the error names the commit
  by its abbreviated id, which reloads the object store's indices: 1,400 tags took 124 ms. Tags
  are peeled by hand (3 ms).
- Commits, branches and remotes each listed and peeled every ref; a refresh reads them once.
  Peeling decompressed each ref's commit to learn that it is one; its header says (2,500 refs: 7.9
  ms, now 1.1 ms).
- Each branch's commits ahead and behind took a walk each way from its tip and its upstream's.
  Branches now share one graph of the commits walked: nineteen of them tracking a main branch that
  had moved on took 31 ms, now 3 ms, and the refresh 51 ms, now 22 ms. Without a commit-graph,
  which `git gc` and `git maintenance` write, gix has to be let stop at a commit date, as git does,
  or it walks to the first commit. Listing the bench repository's branches without one took 639
  ms with the two walks, now 34 ms.
- The renderer rebuilt every row of the terminal after each read from the pty, which made reading
  a diff quadratic: 6,500 rows took 5.5 s. It builds only the rows new since the last read (68 ms).
- Decoding took 141 ms of the 148 ms that reading all 40k commits did. `Repo` keeps what it has
  decoded when it is reopened. A refresh with every commit loaded took 164 ms, now 35 ms.
- With `git.log.showWholeGraph`, two of the three `git rev-list` runs only told which commits
  `HEAD` and the main branches don't have. gix walks what those have instead (43 ms, now 14 ms;
  without a commit-graph, 555 ms, now 249 ms).
- Each frame read what every row of the focused diff stands for, to name the select toggle, and a
  render read to its end drew a frame per update. The rows read are kept until the rendering
  changes, and the event loop handles every message waiting before it draws.
