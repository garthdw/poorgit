mod app;
mod autoscroll;
mod branches;
mod command_log;
mod commits;
mod consumers;
mod diffstat;
mod emoji;
mod file_icons;
mod icons;
mod images;
mod list;
mod merge_conflicts;
mod pane;
mod popup;
mod pull_requests;
mod restore;
mod reviews;
mod run;
mod search;
mod selection;
mod status;
mod text_input;
mod theme;
mod view;

pub use run::run;

/// The release workflow sets `POORGIT_VERSION` from the tag, so releases needn't bump
/// `Cargo.toml`.
pub const VERSION: &str = match option_env!("POORGIT_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
