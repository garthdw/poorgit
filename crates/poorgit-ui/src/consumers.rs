//! The popup listing what depends on an entity, as the renderer that drew it reports.

pub use poorgit_renderer::ConsumersRequest;
use poorgit_renderer::{Consumer, Consumers, next_depth};

use crate::keybindings::{Key, KeyCode};
use crate::widgets::popup_list::PopupList;

/// Asks again at the next depth.
pub const DEPTH_KEY: Key = Key::new(KeyCode::Char('d'));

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

/// What picking an item of the popup, or a key that changes it, does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Close,
    Edit { path: String, line: u32 },
    Find(ConsumersRequest),
}

impl ConsumersPopup {
    pub fn new(request: ConsumersRequest, report: Consumers) -> Self {
        Self {
            request,
            report,
            selected: 0,
        }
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

    /// How many rows are above the items, which scroll with them: the prompt and a blank one.
    pub fn prompt_rows(&self) -> usize {
        match self.prompt().len() {
            0 => 0,
            prompt => prompt + 1,
        }
    }

    /// Its rows, of which the items can be selected.
    pub fn list(&self) -> PopupList {
        let prompt = std::iter::repeat_n(false, self.prompt_rows());
        PopupList::new(prompt.chain(self.items().iter().map(Item::selectable)))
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
        let rows: Vec<_> = (0..).map_while(|index| popup.list().row(index)).collect();
        assert_eq!(rows, [0, 2, 3], "all but the heading");
        popup.selected = 3;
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
