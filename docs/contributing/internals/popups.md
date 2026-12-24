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

`Popups` keeps the popup in use and those that wait. Each has the number of the question it asks, if it answers an `Asked` ([changes](core.md#changes)): the first popup shown or made to wait while the event is handled takes it. Once no popup has the number, `App::answer_questions` answers the question.
