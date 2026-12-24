//! The repository's submodules, as lazygit's panel for them lists them.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use gix::bstr::ByteSlice;

use crate::Repo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submodule {
    pub name: String,
    /// Where it is checked out, in the working tree.
    pub path: PathBuf,
}

impl Repo {
    /// The submodules `.gitmodules` names, by where they are in the working tree.
    pub fn submodules(&self) -> Result<Vec<Submodule>> {
        // With the file in neither the working tree nor the index, gix looks for it in `HEAD`,
        // which it can't read from a reftable.
        if self.uses_reftable()
            && self.repo.open_modules_file()?.is_none()
            && self
                .repo
                .index_or_empty()?
                .entry_by_path(b".gitmodules".as_bstr())
                .is_none()
        {
            return Ok(Vec::new());
        }
        let Some(submodules) = self.repo.submodules()? else {
            return Ok(Vec::new());
        };
        submodules
            .map(|submodule| {
                let path = submodule.path()?;
                Ok(Submodule {
                    name: submodule.name().to_str_lossy().into_owned(),
                    path: self.workdir.join(
                        gix::path::from_bstr(path.as_bstr())
                            .context("a submodule's path isn't a path here")?,
                    ),
                })
            })
            .collect()
    }
}
