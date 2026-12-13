//! The popup listing what depends on an entity, as the renderer that drew it reports.

use poorgit_renderer::{Consumer, Consumers, next_depth};

/// What the consumers were asked of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumersRequest {
    /// The renderer in `git.diffRenderers` whose `consumersCommand` is asked.
    pub renderer: usize,
    pub entity: String,
    /// Relative to the repo root.
    pub path: String,
    /// How many steps of dependents; 0 for all of them.
    pub depth: u32,
}

impl ConsumersRequest {
    /// The same, at the next depth.
    pub fn deeper(&self) -> Self {
        Self {
            depth: next_depth(self.depth),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Consumer(Consumer),
    /// Heads the possible callers of an incomplete report; not selectable.
    Section(String),
    NoneFound,
    /// Asks again at the next depth.
    Depth {
        now: u32,
        next: u32,
    },
}

impl Item {
    fn selectable(&self) -> bool {
        !matches!(self, Item::Section(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumersPopup {
    pub request: ConsumersRequest,
    pub report: Consumers,
    /// The index in `items` of the selected one.
    pub selected: usize,
}

/// What a key does in the popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    Edit { path: String, line: u32 },
    Find(ConsumersRequest),
}

impl ConsumersPopup {
    pub fn new(request: ConsumersRequest, report: Consumers) -> Self {
        let mut popup = Self {
            request,
            report,
            selected: 0,
        };
        popup.selected = popup.selectable().first().copied().unwrap_or_default();
        popup
    }

    pub fn title(&self) -> String {
        format!(
            "Consumers of {} depth ≤ {}",
            self.report.entity_name(),
            depth_label(self.request.depth)
        )
    }

    /// What is said above the items: that the consumers were found by name, and why the
    /// report is incomplete when no possible callers say so.
    pub fn prompt(&self) -> Vec<String> {
        let mut prompt = Vec::new();
        if self.report.is_approximate() {
            prompt.push(format!(
                "Approximate: these were found by name, and still reference {}",
                self.report.entity_short_name()
            ));
        }
        if !self.report.complete && self.report.possible().is_empty() {
            prompt.push(format!("INCOMPLETE ({})", self.report.incomplete_reasons()));
        }
        prompt
    }

    /// The dependents and tests, or that there are none; the possible callers of an incomplete
    /// report under their heading; and the depth to change to.
    pub fn items(&self) -> Vec<Item> {
        let mut items: Vec<Item> = self
            .report
            .confirmed()
            .into_iter()
            .map(Item::Consumer)
            .collect();
        if items.is_empty() {
            items.push(Item::NoneFound);
        }
        let possible = self.report.possible();
        if !self.report.complete && !possible.is_empty() {
            items.push(Item::Section(format!(
                "INCOMPLETE · {} possible callers ({})",
                possible.len(),
                self.report.incomplete_reasons()
            )));
            items.extend(possible.into_iter().map(Item::Consumer));
        }
        items.push(Item::Depth {
            now: self.request.depth,
            next: next_depth(self.request.depth),
        });
        items
    }

    fn selectable(&self) -> Vec<usize> {
        self.items()
            .into_iter()
            .enumerate()
            .filter(|(_, item)| item.selectable())
            .map(|(index, _)| index)
            .collect()
    }

    /// Selects the next selectable item down, or up.
    pub fn step(&mut self, down: bool) {
        let selectable = self.selectable();
        let next = if down {
            selectable.iter().find(|&&index| index > self.selected)
        } else {
            selectable
                .iter()
                .rev()
                .find(|&&index| index < self.selected)
        };
        if let Some(&next) = next {
            self.selected = next;
        }
    }

    /// Selects the item at `index`, or if that is a heading, the one past it.
    pub fn select(&mut self, index: usize) {
        let down = index > self.selected;
        self.selected = index;
        if !self.selectable().contains(&index) {
            self.step(down);
        }
    }

    /// How many rows are above the items, which scroll with them: the prompt and a blank one.
    pub fn prompt_rows(&self) -> usize {
        match self.prompt().len() {
            0 => 0,
            prompt => prompt + 1,
        }
    }

    /// Enter: opens the selected consumer in the editor at its line, or changes the depth.
    pub fn confirm(&self) -> Outcome {
        match self.items().get(self.selected) {
            Some(Item::Consumer(consumer)) => Outcome::Edit {
                path: consumer.file.clone(),
                line: consumer.line,
            },
            Some(Item::Depth { .. }) => Outcome::Find(self.request.deeper()),
            Some(Item::NoneFound | Item::Section(_)) | None => Outcome::Close,
        }
    }
}

pub fn depth_label(depth: u32) -> String {
    match depth {
        0 => "∞".into(),
        depth => depth.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn popup(json: &str) -> ConsumersPopup {
        let request = ConsumersRequest {
            renderer: 0,
            entity: "e".into(),
            path: "f".into(),
            depth: 1,
        };
        ConsumersPopup::new(
            request,
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}")),
        )
    }

    fn kinds(popup: &ConsumersPopup) -> Vec<String> {
        popup
            .items()
            .iter()
            .map(|item| match item {
                Item::Consumer(consumer) => consumer.name.clone(),
                Item::Section(title) => title.clone(),
                Item::NoneFound => "none".into(),
                Item::Depth { now, next } => format!("{now}→{next}"),
            })
            .collect()
    }

    #[test]
    fn lists_the_consumers_then_the_possible_callers_then_the_depth() {
        let mut popup = popup(
            r#"{"entity": {"name": "early"}, "complete": false,
                "incompleteReasons": [{"detail": "1 name used as a value"}],
                "dependents": [{"name": "onAdd", "depth": 1}],
                "possibleCallers": [{"name": "register", "sites": []}]}"#,
        );
        assert_eq!(
            kinds(&popup),
            [
                "onAdd",
                "INCOMPLETE · 1 possible callers (1 name used as a value)",
                "register",
                "1→2"
            ]
        );
        assert_eq!(popup.prompt(), Vec::<String>::new());
        popup.step(true);
        assert_eq!(popup.selected, 2, "past the heading");
        popup.step(true);
        popup.step(true);
        assert_eq!(popup.selected, 3, "the last stays");
        popup.select(1);
        assert_eq!(popup.selected, 0, "past the heading, going up");
        popup.select(1);
        assert_eq!(popup.selected, 2, "past the heading, going down");
        popup.step(true);
        assert_eq!(
            popup.confirm(),
            Outcome::Find(ConsumersRequest {
                depth: 2,
                ..popup.request.clone()
            })
        );
    }

    #[test]
    fn says_when_none_are_found_and_why_it_may_be_incomplete() {
        let popup = popup(
            r#"{"entity": {"name": "early"}, "basis": "textual", "complete": false,
                "incompleteReasons": [{"detail": "matched by name"}]}"#,
        );
        assert_eq!(kinds(&popup), ["none", "1→2"]);
        assert_eq!(
            popup.prompt(),
            [
                "Approximate: these were found by name, and still reference early",
                "INCOMPLETE (matched by name)"
            ]
        );
        assert_eq!(popup.confirm(), Outcome::Close);
    }
}
