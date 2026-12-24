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
mod layout;
mod list;
mod markdown;
mod merge_conflicts;
mod pane;
mod pictures;
mod popup;
mod popups;
mod restore;
mod reviews;
mod run;
mod scrolling;
mod search;
mod status;
mod task;
mod text;
mod text_input;
mod theme;
mod view;
mod widgets;

pub use keybindings::Keybindings;
pub use run::run;

/// poorgit's settings, with the TUI's keys.
pub type Config = poorgit_config::Config<Keybindings>;
pub type Loaded = poorgit_config::Loaded<Keybindings>;

/// The release's version, or the commit that any other build is from, as `build.rs` finds it.
pub const VERSION: &str = env!("POORGIT_VERSION");
