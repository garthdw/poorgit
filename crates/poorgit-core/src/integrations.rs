//! Integrations with hosting services and coding agents.

#[cfg(feature = "agents")]
pub(crate) mod agents;
#[cfg(feature = "reviews")]
pub mod merging;
#[cfg(feature = "pull-requests")]
pub mod pull_requests;
#[cfg(feature = "reviews")]
pub(crate) mod review;
#[cfg(feature = "reviews")]
pub mod reviews;
