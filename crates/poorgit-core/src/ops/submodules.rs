//! Adding submodules, checking them out, and changing where they are cloned from. Those that lose
//! something, removing one and emptying all, are `DiscardOp`s.

use std::sync::Mutex;

use anyhow::Result;
use poorgit_git::{Credential, Repo};

use crate::lock;

/// A change of submodules, each of which is known by its name in `.gitmodules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmoduleOp {
    Add {
        name: String,
        /// Where to check it out, from the root of the working tree.
        path: String,
        url: String,
    },
    /// Has git's config know where this one, or each, is cloned from.
    Init(Option<String>),
    /// Checks out the commit that the index has of this one, cloning it if need be.
    Update(String),
    /// Does so for each that is initialised, or `recursively` for all, those inside others too.
    UpdateAll {
        recursively: bool,
    },
    SetUrl {
        name: String,
        url: String,
    },
}

impl SubmoduleOp {
    /// The action `self` is for, as lazygit's command log words it.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Add { .. } => "Add submodule",
            Self::Init(Some(_)) => "Initialise submodule",
            Self::Init(None) => "Bulk initialise submodules",
            Self::Update(_) => "Update submodule",
            Self::UpdateAll { recursively: false } => "Bulk update submodules",
            Self::UpdateAll { recursively: true } => {
                "Bulk initialise and update submodules recursively"
            }
            Self::SetUrl { .. } => "Update submodule URL",
        }
    }
}

/// Does `op`, asking `ask` for whatever credentials git asks for to clone or fetch.
pub fn change_submodules(
    repo: &Mutex<Repo>,
    op: &SubmoduleOp,
    ask: impl FnMut(Credential) -> Option<String>,
) -> Result<()> {
    // As in `sync`, held only to make the command.
    let command = {
        let repo = lock(repo);
        match op {
            SubmoduleOp::Add { name, path, url } => repo.submodules().add_command(name, path, url),
            SubmoduleOp::Init(name) => return repo.submodules().init(name.as_deref()),
            SubmoduleOp::Update(name) => repo.submodules().update_command(name)?,
            SubmoduleOp::UpdateAll { recursively } => {
                repo.submodules().update_all_command(*recursively)
            }
            SubmoduleOp::SetUrl { name, url } => return repo.submodules().set_url(name, url),
        }
    };
    command.run_with_credentials(ask)?;
    Ok(())
}
