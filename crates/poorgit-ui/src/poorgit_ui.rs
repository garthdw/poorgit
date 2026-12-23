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
mod keybindings;
mod list;
mod merge_conflicts;
mod pane;
mod popup;
mod restore;
mod reviews;
mod run;
mod search;
mod selection;
mod status;
mod text_input;
mod theme;
mod view;

pub use keybindings::Keybindings;
pub use run::run;

/// poorgit's settings, with the TUI's keys.
pub type Config = poorgit_config::Config<Keybindings>;
pub type Loaded = poorgit_config::Loaded<Keybindings>;

/// The release workflow sets `POORGIT_VERSION` from the tag, so releases needn't bump
/// `Cargo.toml`, whose version says nothing about any other build.
pub const VERSION: &str = match option_env!("POORGIT_VERSION") {
    Some(version) => version,
    None => "dev",
};
