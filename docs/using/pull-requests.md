---
title: Pull requests
description: See your branches' GitHub pull requests, open them, create new ones, and read the open ones' diffs.
page_type: guide
weight: 50
---

# Pull requests

## Create a pull request

Press `o` on a pushed branch to open the page that creates its pull request. Press `O` to choose the branch that it goes into, and `<ctrl+y>` to copy the page's URL.

This works with GitHub, GitLab, Bitbucket, Azure DevOps, Gitea and Codeberg. For a host on your own domain, or an SSH alias, add it to `services`:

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

## Read the open pull requests

With the GitHub CLI logged in, the **Pull requests** tab lists the repository's 50 most recently updated open pull requests. Press `3` to focus the branches panel, then `[` to switch to the tab.

Select a pull request to see the diff that GitHub shows for it. poorgit fetches its commits the first time, without checking them out or adding a branch. Press `<enter>` to move into the diff, and `<esc>` to go back.

The marks are those of [your branches' pull requests](#see-your-pull-requests). Press `R` to load the list again, or `/` to filter it by title, author or number.
