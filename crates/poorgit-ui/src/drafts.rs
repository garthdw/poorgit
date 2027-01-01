//! What was typed in text boxes, kept until it has gone where it is for.

use poorgit_agents::Comment as AgentComment;
use poorgit_hosting::pull_request::ReviewRequest;

use crate::popup::{TextBox, Written};
use crate::text_input::TextInput;

#[derive(Debug, Default)]
pub struct Drafts {
    /// What was typed in a box closed without sending it, to go on with. A comment to an agent is
    /// kept until one has it, or it is copied.
    unsent: Option<TextBox>,
    /// The comment that agents are being looked for to send to.
    unaddressed: Option<AgentComment>,
    /// The boxes of reviews being sent, to open again with the error if sending fails.
    sending: Vec<(ReviewRequest, TextBox)>,
}

impl Drafts {
    /// Takes what was typed in the box closed last, if one titled `title` for `then` goes on with
    /// it. A comment to an agent goes on wherever it is on now, as the agent's changes since can
    /// have moved its lines.
    pub fn take(&mut self, title: &str, then: &Written) -> Option<TextInput> {
        let unsent = self.unsent.take_if(|unsent| {
            // Several threads may be on the same lines.
            (unsent.title == title && unsent.then.thread() == then.thread())
                || (unsent.then.is_for_agent() && then.is_for_agent())
        })?;
        Some(unsent.input)
    }

    /// Keeps what was typed in `text_box`, if anything was.
    pub fn keep(&mut self, text_box: TextBox) {
        if !text_box.input.text().trim().is_empty() {
            self.unsent = Some(text_box);
        }
    }

    /// Keeps `text_box` while its text goes to an agent as `text`.
    pub fn keep_for_agent(&mut self, text_box: TextBox, text: String) {
        self.unsent = Some(TextBox {
            for_agent: Some(text),
            ..text_box
        });
    }

    /// The box of the comment for an agent that couldn't be written because of `error`, to open
    /// again with it.
    pub fn take_unwritten(&mut self, error: &str) -> Option<TextBox> {
        let unwritten = self.unsent.take_if(|unsent| unsent.for_agent.is_some())?;
        Some(TextBox {
            failed: Some(error.to_owned()),
            ..unwritten
        })
    }

    /// Forgets the draft if it is `comment`, and not one typed since.
    pub fn forget(&mut self, comment: &AgentComment) {
        self.unsent
            .take_if(|unsent| unsent.for_agent.as_ref() == Some(&comment.text));
    }

    /// Keeps `comment` until the agents it could go to are found.
    pub fn address(&mut self, comment: AgentComment) {
        self.unaddressed = Some(comment);
    }

    pub fn take_unaddressed(&mut self) -> Option<AgentComment> {
        self.unaddressed.take()
    }

    /// Keeps `text_box` until what was sent of it as `request` is answered.
    pub fn sending(&mut self, request: ReviewRequest, text_box: TextBox) {
        self.sending.push((request, text_box));
    }

    /// Takes the box that `request` was sent from, now that it is answered.
    pub fn take_sent(&mut self, request: &ReviewRequest) -> Option<TextBox> {
        let index = self.sending.iter().position(|(sent, _)| sent == request)?;
        Some(self.sending.remove(index).1)
    }
}
