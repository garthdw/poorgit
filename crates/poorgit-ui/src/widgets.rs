//! Parts of the screen that take a theme, keys and their own state, never `App`, so that any popup or
//! panel can use them.

pub mod frame;
pub mod message_box;
pub mod panel_list;
pub mod popup_list;
pub mod scrolling_text;
pub mod text_field;
pub mod tree_row;

/// What a key does to a popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    Closed,
    /// It stays open, whether or not the key changed what it shows.
    Stays,
}
