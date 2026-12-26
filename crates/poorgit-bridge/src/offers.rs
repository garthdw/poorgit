//! Changes to a pull request offered over the bridge, waiting for the user's choice.

pub use poorgit_core::merging::{Offer, Question};
use poorgit_hosting::pull_request::{ReviewChange, Reviewable};

/// What was offered for a pull request, each beside how it is worded.
pub(crate) struct Offered {
    pub pull_request: Reviewable,
    pub changes: Vec<ReviewChange>,
}
