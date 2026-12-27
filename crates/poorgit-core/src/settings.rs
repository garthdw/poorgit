//! What a session works by, and which of its optional subsystems that turns on.

#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use poorgit_config as config;
use poorgit_graph::Symbols;
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use poorgit_hosting::forge::Forges;
#[cfg(feature = "pull-requests")]
use poorgit_hosting::pull_request::{Cache, PullRequest};
use serde::de::DeserializeOwned;

#[cfg(feature = "reviews")]
use crate::reviews::Loaded;

/// Which optional subsystems a session has enabled: both compiled in and turned on in settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub pull_requests: bool,
    pub reviews: bool,
    pub agents: bool,
    pub consumers: bool,
}

impl Capabilities {
    /// Combines compile-time cargo features, runtime switches and whether any forge is registered.
    pub fn resolve(features: config::Features, has_forges: bool) -> Self {
        Self {
            pull_requests: cfg!(feature = "pull-requests") && features.pull_requests && has_forges,
            reviews: cfg!(feature = "reviews") && features.reviews && has_forges,
            agents: cfg!(feature = "agents") && features.agents,
            consumers: cfg!(feature = "consumers") && features.consumers,
        }
    }
}

/// The settings a session works by.
#[derive(Debug, Clone)]
pub struct Settings {
    pub git: config::Git,
    pub refresher: config::Refresher,
    /// Whether `git.autoRefresh` also refreshes as soon as something changes.
    pub watches: bool,
    pub features: config::Features,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    pub forges: Forges,
    /// The hosting service of each domain that its name doesn't tell, as lazygit's `services`.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    pub services: BTreeMap<String, String>,
    /// Where pull requests are cached between runs, or `None` to cache nothing.
    #[cfg(feature = "pull-requests")]
    pub pull_request_cache: Option<Cache<Vec<PullRequest>>>,
    /// Where the open pull requests to review are cached, likewise.
    #[cfg(feature = "reviews")]
    pub review_cache: Option<Cache<Loaded>>,
    #[cfg(feature = "agents")]
    pub agents: Vec<config::AgentCommand>,
    pub background: config::Background,
    /// What the graph beside a log is drawn with.
    pub graph_symbols: Symbols,
    pub tab_width: u16,
    pub wrap_diffs: bool,
    /// The program git runs as the sequence editor of a rebase: one that hands what follows
    /// `poorgit_git::EDIT_TODO_ARG` to `poorgit_git::edit_todo_file`. Without it, what needs a
    /// rebase fails.
    pub sequence_editor: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            git: config::Git::default(),
            refresher: config::Refresher::default(),
            watches: true,
            features: config::Features::default(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges: Forges::default(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services: BTreeMap::new(),
            #[cfg(feature = "pull-requests")]
            pull_request_cache: None,
            #[cfg(feature = "reviews")]
            review_cache: None,
            #[cfg(feature = "agents")]
            agents: Vec::new(),
            background: config::Background::Dark,
            graph_symbols: Symbols::default(),
            tab_width: 4,
            wrap_diffs: true,
            sequence_editor: None,
        }
    }
}

impl Settings {
    /// The settings that `config` has, and the defaults of what it doesn't say.
    pub fn from_config<K>(config: &config::Config<K>) -> Self {
        Self {
            git: config.git.clone(),
            refresher: config.refresher.clone(),
            features: config.features,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services: config.services.clone(),
            #[cfg(feature = "agents")]
            agents: config.agents.clone(),
            tab_width: config.gui.tab_width,
            wrap_diffs: config.gui.wrap_lines_in_diff_view,
            ..Self::default()
        }
    }
}

/// Loads `config.yml` from `config_dir`, or without one from where `config::config_path` finds it,
/// and has its `git.path` be the git that is run, so before anything runs git.
pub fn load_config<K: DeserializeOwned + Default>(
    config_dir: Option<&Path>,
) -> anyhow::Result<config::Loaded<K>> {
    let loaded = match config::config_path(config_dir) {
        Some(path) => config::load(&path)?,
        None => config::Loaded::default(),
    };
    let git = &loaded.config.git.path;
    if !git.is_empty() {
        poorgit_git::use_git(git)?;
    }
    Ok(loaded)
}
