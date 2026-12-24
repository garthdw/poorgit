//! The popup in use.

use crate::popup::Popup;

#[derive(Debug, Default)]
pub struct Popups {
    shown: Option<Popup>,
}

impl Popups {
    pub fn shown(&self) -> Option<&Popup> {
        self.shown.as_ref()
    }

    pub fn shown_mut(&mut self) -> Option<&mut Popup> {
        self.shown.as_mut()
    }

    /// Shows `popup`, in place of any in use.
    pub fn show(&mut self, popup: Popup) {
        self.shown = Some(popup);
    }

    pub fn close(&mut self) -> Option<Popup> {
        self.shown.take()
    }

    /// Closes the popup in use if it is `outdated`.
    pub fn close_if(&mut self, outdated: impl FnOnce(&Popup) -> bool) {
        self.shown.take_if(|popup| outdated(popup));
    }
}
