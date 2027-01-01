---
title: Popups
description: Popups that open on their own, and how they wait.
page_type: concept
weight: 140
---

# Popups

A popup that opens on its own, such as an error, a menu that took time to work out or a question about what would be lost, never replaces the one in use. `App::open` opens it at once or, where another or the search prompt is in use, once that is closed:

- A request for credentials comes first, as git waits for the answer; a toast says so meanwhile.
- A menu that depends on the repository (`Waiting::Plan`) is worked out again, so it offers only what still applies.
- What no longer applies isn't opened: a question about a branch or commit that is gone or, where changes would be lost, about another checked-out branch is dropped with a notice, and one about conflicts since resolved without.

A key pressed as a popup opens may have been meant for what was there before, so for half a second such a popup takes no keys (`Effect::GiveTimeToRead`). One the last key asked for, such as the rebase menu after `r`, takes them at once.

A confirmation or prompt that answers a key directly may be shown without `App::open` (`App::confirm`, `App::ask`), as no other can be in use. Menus go through it, and still take keys at once.

`src/widgets/` has the parts that popups are built from. A widget takes a theme, keys and its own state, never `App`, and says what a key did (`Outcome`), which `App` acts on:

- `message_box`: a question, or an error. It scrolls where it is too long for the screen.
- `popup_list`: rows to select from. Headings and the like are rows too, so a page is what is on screen, but they can't be selected.
- `text_field`: a line or box of text to type.
- `frame` and `scrolling_text`: the border, with its title, footer and scrollbar, and text to read. Panels use them too, but `PopupFrame` is the border of every popup.

The side panels have two of their own: `panel_list`, a list with its count, scrollbar and search matches, and `tree_row`, a row of a file tree.

`Popup::options` lists what a popup's keys do, the main one first, for the options bar. The bottom border has only the main one, and `cancel` on a question; a menu's has none (`Popup::border_options`). What confirms a popup says what it does, such as `amend` or `merge`: `verb` of `Confirmed`, `Prompted`, `Written` and `Purpose`.

What a popup says comes from what it holds, in `popup.rs`: `Menu::rows` has a menu's headings and items, and `Confirmed::text` a question with what goes above it. `view.rs` draws them, and keys that move or scroll use them too.

`Popups` keeps the popup in use and those that wait, the search prompt, and what was typed before: commit messages not used, shell commands and searches. Only it changes what a popup holds. `Popups::key` takes the keys of the one in use and gives an `Answer`, such as `Confirmed` or `Chosen`, which `App::answered` acts on.

Each popup has the number of the question it asks, if it answers an `Asked` ([changes](core.md#changes)): the first popup shown or made to wait while the event is handled takes it. Once no popup has the number, `App::answer_questions` answers the question.
