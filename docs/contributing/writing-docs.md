---
title: Writing docs
description: Where a page goes, which type it is, and the style every page follows.
page_type: reference
weight: 80
---

# Writing docs

These rules apply to every page under `docs/`. They build on the [Google developer documentation style guide](https://developers.google.com/style), with British spelling. Run `scripts/docs` to check a change against the rules that a linter can check.

When a change to the code makes a page wrong or incomplete, update the page in the same change.

## Readers

Pages outside `contributing/` are for people who use poorgit. Assume that they know git, and not lazygit. Say what differs from lazygit only in [Coming from lazygit](../coming-from-lazygit.md). Pages in `contributing/` are for people who change poorgit, and may assume that they know the code.

## Page types

Each page has one type, which decides what it contains:

| Type | Answers | Contains |
|------|---------|----------|
| `overview` | Where do I go next? | A short description, and links to the pages of the section. |
| `concept` | How does this work, and why? | Behaviour, reasons, limits and short examples. |
| `guide` | How do I do this? | Prerequisites, steps that start with a verb, and how to check the result. |
| `reference` | What exactly does this accept or do? | Tables of settings, flags and fields. |

Don't mix types on a page. Link from one page to another instead. When a page grows past about 200 lines, split it by topic.

## Front matter

Start every page with its title, one sentence on what it tells the reader, its type and its place in the sidebar:

```yaml
---
title: Files
description: Stage, edit, stash and discard the changes in your working tree.
page_type: guide
weight: 10
---
```

The `#` heading repeats the title for readers on GitHub. The site hides it.

## Links and images

- Name files in lowercase with hyphens, such as `undo-and-reset.md`.
- Link to other pages with relative links to the `.md` file, which work on GitHub and on the site.
- Link to files outside `docs/` by their GitHub URL, because the site holds only `docs/`.
- Use the page's title, or words that describe it, as the link text.
- Draw diagrams in `mermaid` code blocks. Use an image only for a screenshot, with alt text that says what it shows.

## Style

- Use the active voice and the present tense.
- Address the reader as "you". Don't write "we" or "I".
- Give each sentence one idea, in fewer than 30 words.
- Start each page and paragraph with what the reader most needs.
- Put a condition before its instruction: "To show more lines, pass `--context`."
- Use one word for one thing: a *panel* is on the left, a *pane* holds a diff, and a *renderer* draws it.
- Explain a term where it first appears, or use a plainer word.
- Describe poorgit as it is now. History belongs in commit messages.
- Leave out words that add nothing, such as "simply", "just" and "note that".

## Formatting

- Write headings in sentence case, and don't go deeper than `###`.
- Put code, file names, flags and values in code font.
- Give each code block a language.
- Write keys as poorgit shows them, in code font: `<space>`, `<ctrl+p>`.
- Use a list for three or more parallel items, and a table for items that share properties.
- Use British spelling: colour, behaviour, recognise.

## Screenshots

`scripts/screenshots` makes the images in `docs/media/` from a made-up shopping cart. Run it again when a change alters what they show. Don't use code from other projects in an example or a screenshot.

## Check a change

1. Run `scripts/docs`. It lints the pages, checks the links and diagrams, and builds the site. The docs have no warnings, so fix any that it prints.
2. Run `scripts/docs serve`, and read the page at `http://localhost:1313/poorgit/`.

`docs-site/` holds the [Hugo](https://gohugo.io) project that builds the site, on the [Hextra](https://imfing.github.io/hextra/) theme. Its layouts, the checks and the Vale rules come from [docs-kit](https://github.com/garthdw/docs-kit), which `docs-site/go.mod` pins. The `docs` workflow runs `scripts/docs` on each pull request that changes the docs, and publishes the site to GitHub Pages when a release is published. The site describes the latest release, so a change on `main` waits for the next one. To fix a page sooner, run the workflow by hand on a branch or tag that has the fix.
